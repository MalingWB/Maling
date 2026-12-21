//! The editable projection is freshly read by the backend. Only the final M0
//! document, not a patch or a second draft model, is stored.

use std::collections::BTreeMap;

use serde::{Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{RevisionChanges, RevisionNote, RevisionReview, StoreError};
use crate::multica_delivery::{
    FieldValue, MAX_DELIVERY_BYTES, NewDefect, OutputSchema, parse_delivery_v1,
};

pub(super) fn apply(
    mut original: RevisionReview,
    mut changes: RevisionChanges,
    schema: &OutputSchema,
    converting_prefix: bool,
) -> Result<Vec<u8>, StoreError> {
    let mut changed = converting_prefix;
    for (key, value) in changes.fields {
        if !schema.allows_scalar_edit(&key)
            || matches!(value, Some(FieldValue::File(_) | FieldValue::Material(_)))
        {
            return Err(StoreError::InvalidRevision);
        }
        changed |= original.fields.get(&key) != value.as_ref();
        if let Some(value) = value {
            original.fields.insert(key, value);
        } else {
            original.fields.remove(&key);
        }
    }
    if let Some(reason) = changes.reason {
        changed |= reason != original.reason;
        original.reason = reason;
    }
    match changes.note {
        RevisionNote::Keep => (),
        RevisionNote::Clear => changed |= original.note.take().is_some(),
        RevisionNote::Set(note) => {
            changed |= original.note.as_ref() != Some(&note);
            original.note = Some(note);
        }
    }
    let mut defects = Vec::with_capacity(original.remaining.len());
    for proposal in original.remaining {
        match changes.proposals.remove(&proposal.ordinal) {
            Some(Some(defect)) => {
                changed |= defect != proposal.defect;
                defects.push(defect);
            }
            Some(None) => changed = true,
            None => defects.push(proposal.defect),
        }
    }
    // Leftover keys address a locked position or a proposal that never existed.
    if !changed || !changes.proposals.is_empty() {
        return Err(StoreError::InvalidRevision);
    }
    let fields = original
        .fields
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                FieldValue::Number(number) => Value::Number(number),
                FieldValue::Text(text) => Value::String(text),
                FieldValue::File(name) => json!({"file": name}),
                FieldValue::Material(id) => json!({"material_id": id}),
            };
            (key, value)
        })
        .collect();
    let document = Fail {
        conclusion: "fail",
        fields,
        reason: original.reason,
        note: original.note,
        defects,
        bug_ids: original.locked_bug_ids,
    };
    // A slice writer rejects overflow, including JSON escaping, without building
    // an unbounded intermediate string from caller-provided edits.
    let mut bytes = vec![0; MAX_DELIVERY_BYTES];
    let mut out = bytes.as_mut_slice();
    serde_json::to_writer(&mut out, &document).map_err(|_| StoreError::InvalidRevision)?;
    let written = MAX_DELIVERY_BYTES - out.len();
    bytes.truncate(written);
    let delivery = parse_delivery_v1(&bytes).map_err(|_| StoreError::InvalidRevision)?;
    schema
        .validate(&delivery)
        .map_err(|_| StoreError::InvalidRevision)?;
    Ok(bytes)
}

#[derive(Serialize)]
struct Fail {
    conclusion: &'static str,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    fields: BTreeMap<String, Value>,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    defects: Vec<NewDefect>,
    #[serde(skip_serializing_if = "Vec::is_empty", serialize_with = "write_ids")]
    bug_ids: Vec<Uuid>,
}

fn write_ids<S: Serializer>(ids: &[Uuid], serializer: S) -> Result<S::Ok, S::Error> {
    let mut seq = serializer.serialize_seq(Some(ids.len()))?;
    let mut buffer = Uuid::encode_buffer();
    for id in ids {
        seq.serialize_element(id.as_simple().encode_lower(&mut buffer))?;
    }
    seq.end()
}

//! The editable projection is freshly read by the backend. Only the final M0
//! document, not a patch or a second draft model, is stored.

use std::collections::BTreeMap;

use serde::{Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{RevisionChanges, RevisionNote, StoreError};
use crate::multica_delivery::{
    BlockCategory, Delivery, DeliveryFields, FieldValue, MAX_DELIVERY_BYTES, NewDefect,
    OutputSchema, parse_delivery_v1,
};

pub(super) fn apply(
    mut original: Delivery,
    mut changes: RevisionChanges,
    schema: &OutputSchema,
    created: &[Uuid],
) -> Result<Vec<u8>, StoreError> {
    let mut changed = !created.is_empty();
    if let Some(new) = changes.reason {
        let reason = match &mut original {
            Delivery::Fail { reason, .. } | Delivery::Blocked { reason, .. } => reason,
            Delivery::Pass { .. } => return Err(StoreError::InvalidRevision),
        };
        changed |= *reason != new;
        *reason = new;
    }
    match &mut original {
        Delivery::Pass { fields, note } | Delivery::Fail { fields, note, .. } => {
            for (key, value) in changes.fields {
                if !schema.allows_scalar_edit(&key)
                    || matches!(value, Some(FieldValue::File(_) | FieldValue::Material(_)))
                {
                    return Err(StoreError::InvalidRevision);
                }
                changed |= fields.get(&key) != value.as_ref();
                if let Some(value) = value {
                    fields.insert(key, value);
                } else {
                    fields.remove(&key);
                }
            }
            match changes.note {
                RevisionNote::Keep => (),
                RevisionNote::Clear => changed |= note.take().is_some(),
                RevisionNote::Set(new) => {
                    changed |= note.as_ref() != Some(&new);
                    *note = Some(new);
                }
            }
        }
        Delivery::Blocked { .. } => {
            if !changes.fields.is_empty() || !matches!(changes.note, RevisionNote::Keep) {
                return Err(StoreError::InvalidRevision);
            }
        }
    }
    if let Delivery::Fail {
        defects, bug_ids, ..
    } = &mut original
    {
        // Only a verified operation can supply a prefix. Ordinals are those
        // of the original document, even when a preceding item is removed.
        bug_ids.extend_from_slice(created);
        let proposals = std::mem::take(defects);
        for (ordinal, proposal) in proposals.into_iter().enumerate().skip(created.len()) {
            match changes.proposals.remove(&ordinal) {
                Some(Some(defect)) => {
                    changed |= defect != proposal;
                    defects.push(defect);
                }
                Some(None) => changed = true,
                None => defects.push(proposal),
            }
        }
    }
    // Leftover keys address a locked position or a proposal that never existed.
    if !changed || !changes.proposals.is_empty() {
        return Err(StoreError::InvalidRevision);
    }
    encode(original, schema)
}

pub(super) fn encode(delivery: Delivery, schema: &OutputSchema) -> Result<Vec<u8>, StoreError> {
    let document = match delivery {
        Delivery::Pass { fields, note } => Document::Pass {
            fields: wire_fields(fields),
            note,
        },
        Delivery::Fail {
            fields,
            reason,
            note,
            defects,
            bug_ids,
        } => Document::Fail {
            fields: wire_fields(fields),
            reason,
            note,
            defects,
            bug_ids,
        },
        Delivery::Blocked { category, reason } => {
            let (category, block_issue_id) = match category {
                BlockCategory::Upstream => ("upstream", None),
                BlockCategory::Other => ("other", None),
                BlockCategory::Issue(id) => ("issue", Some(id.as_simple().to_string())),
            };
            Document::Blocked {
                category,
                block_issue_id,
                reason,
            }
        }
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

fn wire_fields(fields: DeliveryFields) -> BTreeMap<String, Value> {
    fields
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
        .collect()
}

#[derive(Serialize)]
#[serde(tag = "conclusion", rename_all = "lowercase")]
enum Document {
    Pass {
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        fields: BTreeMap<String, Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Fail {
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        fields: BTreeMap<String, Value>,
        reason: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        defects: Vec<NewDefect>,
        #[serde(skip_serializing_if = "Vec::is_empty", serialize_with = "write_ids")]
        bug_ids: Vec<Uuid>,
    },
    Blocked {
        category: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        block_issue_id: Option<String>,
        reason: String,
    },
}

fn write_ids<S: Serializer>(ids: &[Uuid], serializer: S) -> Result<S::Ok, S::Error> {
    let mut seq = serializer.serialize_seq(Some(ids.len()))?;
    let mut buffer = Uuid::encode_buffer();
    for id in ids {
        seq.serialize_element(id.as_simple().encode_lower(&mut buffer))?;
    }
    seq.end()
}

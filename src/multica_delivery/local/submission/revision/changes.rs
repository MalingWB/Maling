//! The editable projection is freshly read by the backend. Only the final M0
//! document, not a patch or a second draft model, is stored.

use std::collections::BTreeMap;

use serde::{Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{defects::Ledger, references};
use super::{
    DeliveryTask, RevisionBasis, RevisionChanges, RevisionConclusion, RevisionNote, StoreError,
};
use crate::multica_delivery::{
    BlockCategory, Delivery, DeliveryFields, FieldValue, MAX_DELIVERY_BYTES, MAX_NEW_DEFECTS,
    NewDefect, OutputSchema, parse_delivery_v1,
};

// Limit caller-owned data before merging fields, extending vectors or building
// the wire map. Frozen file references can only come from the original draft.
pub(super) fn check_input<'a>(
    fields: impl Iterator<Item = (&'a String, Option<&'a FieldValue>)>,
    note: Option<&str>,
    reason: Option<&str>,
    bug_ids: &[Uuid],
    defects: impl Iterator<Item = &'a NewDefect>,
) -> Result<(), StoreError> {
    let mut remaining = MAX_DELIVERY_BYTES;
    let mut charge = |size| -> Result<(), StoreError> {
        remaining = remaining
            .checked_sub(size)
            .ok_or(StoreError::InvalidRevision)?;
        Ok(())
    };
    charge(note.map_or(0, str::len))?;
    charge(reason.map_or(0, str::len))?;
    charge(bug_ids.len().saturating_mul(uuid::fmt::Simple::LENGTH))?;
    for (index, defect) in defects.enumerate() {
        if index >= MAX_NEW_DEFECTS {
            return Err(StoreError::InvalidRevision);
        }
        charge(defect.title.len())?;
    }
    // Removals consume no document bytes. Each distinct valid key plus one
    // operation byte fits within its declaration in the original schema.
    let mut removal_budget = crate::multica_delivery::local::MAX_SCHEMA_BYTES;
    for (key, value) in fields {
        let Some(value) = value else {
            removal_budget = removal_budget
                .checked_sub(key.len().saturating_add(1))
                .ok_or(StoreError::InvalidRevision)?;
            continue;
        };
        charge(key.len())?;
        charge(match value {
            FieldValue::Number(_) => 1,
            FieldValue::Text(text) => text.len().max(1),
            FieldValue::File(_) | FieldValue::Material(_) => {
                return Err(StoreError::InvalidRevision);
            }
        })?;
    }
    Ok(())
}

// Old mutually exclusive values are dropped on a switch, but an explicit
// change that cannot be represented by the target must never be ignored.
fn validate_changes(
    changes: &RevisionChanges,
    target: RevisionConclusion,
    basis: &RevisionBasis,
) -> Result<(), StoreError> {
    let requires_fail = !basis.ledger.history.is_empty()
        || !basis.ledger.current.is_empty()
        || changes.bug_ids.is_some()
        || !changes.proposals.is_empty()
        || !changes.append_proposals.is_empty();
    let incompatible = match target {
        RevisionConclusion::Fail => changes.proposals.len() > MAX_NEW_DEFECTS,
        RevisionConclusion::Pass => requires_fail || changes.reason.is_some(),
        RevisionConclusion::Blocked(_) => {
            requires_fail
                || !basis.entries.is_empty()
                || !changes.fields.is_empty()
                || !matches!(changes.note, RevisionNote::Keep)
        }
    };
    if incompatible {
        return Err(StoreError::InvalidRevision);
    }
    check_input(
        changes
            .fields
            .iter()
            .map(|(key, value)| (key, value.as_ref())),
        match &changes.note {
            RevisionNote::Set(note) => Some(note),
            _ => None,
        },
        changes.reason.as_deref(),
        changes.bug_ids.as_deref().unwrap_or_default(),
        changes
            .proposals
            .values()
            .flatten()
            .chain(&changes.append_proposals),
    )
}

pub(super) fn apply(
    original: Delivery,
    changes: RevisionChanges,
    schema: &OutputSchema,
    basis: &RevisionBasis,
) -> Result<Delivery, StoreError> {
    let current = RevisionConclusion::of(&original);
    let target = changes.conclusion.unwrap_or(current);
    validate_changes(&changes, target, basis)?;
    let ledger = &basis.ledger;
    let mut changed = current != target || !ledger.current.is_empty();
    let (mut fields, mut note, old_reason, mut bug_ids, mut defects) = match original {
        Delivery::Pass { fields, note } => (fields, note, None, Vec::new(), Vec::new()),
        Delivery::Fail {
            fields,
            note,
            reason,
            bug_ids,
            defects,
        } => (fields, note, Some(reason), bug_ids, defects),
        Delivery::Blocked { reason, .. } => (
            DeliveryFields::new(),
            None,
            Some(reason),
            Vec::new(),
            Vec::new(),
        ),
    };
    // The reasons of Fail and Blocked are not interchangeable. Changing just
    // the blocking category is still an edit of the same kind of reason.
    let reason = match changes.reason {
        Some(new) => {
            changed |= old_reason.as_ref() != Some(&new);
            Some(new)
        }
        None => match (current, target) {
            (RevisionConclusion::Fail, RevisionConclusion::Fail)
            | (RevisionConclusion::Blocked(_), RevisionConclusion::Blocked(_)) => old_reason,
            _ => None,
        },
    };
    for (key, value) in changes.fields {
        let previous = fields.get(&key);
        if !schema.defines(&key)
            || matches!(
                previous,
                Some(FieldValue::File(_) | FieldValue::Material(_))
            )
        {
            return Err(StoreError::InvalidRevision);
        }
        changed |= previous != value.as_ref();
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
            note = Some(new);
        }
    }
    let revised = match target {
        RevisionConclusion::Pass => Delivery::Pass { fields, note },
        RevisionConclusion::Blocked(category) => Delivery::Blocked {
            category,
            reason: reason.ok_or(StoreError::InvalidRevision)?,
        },
        RevisionConclusion::Fail => {
            if let Some(mut ordinary) = changes.bug_ids {
                ordinary.extend(ledger.locked_bug_ids());
                changed |= ordinary != bug_ids;
                bug_ids = ordinary;
            } else {
                bug_ids.extend_from_slice(&ledger.current);
            }
            changed |= revise_proposals(
                ledger,
                &mut defects,
                changes.proposals,
                changes.append_proposals,
            )?;
            Delivery::Fail {
                fields,
                note,
                reason: reason.ok_or(StoreError::InvalidRevision)?,
                bug_ids,
                defects,
            }
        }
    };
    if !changed {
        return Err(StoreError::InvalidRevision);
    }
    Ok(revised)
}

fn revise_proposals(
    ledger: &Ledger,
    proposals: &mut Vec<NewDefect>,
    mut edits: BTreeMap<usize, Option<NewDefect>>,
    append: Vec<NewDefect>,
) -> Result<bool, StoreError> {
    let prefix = ledger.current.len();
    if prefix == 0 && edits.is_empty() && append.is_empty() {
        return Ok(false);
    }
    let locked = ledger.history.len() + prefix;
    // Keep the original ordinals through removals. Leftover keys target a
    // locked position or a proposal that never existed.
    let mut revised = Vec::new();
    for (ordinal, proposal) in proposals.iter().enumerate().skip(prefix) {
        match edits.remove(&ordinal) {
            Some(Some(new)) => revised.push(new),
            Some(None) => (),
            None => revised.push(proposal.clone()),
        }
    }
    if !edits.is_empty() || locked + revised.len() + append.len() > MAX_NEW_DEFECTS {
        return Err(StoreError::InvalidRevision);
    }
    revised.extend(append);
    // Removing and appending the same last item is not a change.
    let changed = revised != *proposals;
    *proposals = revised;
    Ok(changed)
}

pub(super) fn encode(
    task: &DeliveryTask,
    delivery: Delivery,
    schema: &OutputSchema,
) -> Result<Vec<u8>, StoreError> {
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
                BlockCategory::Issue(id) => {
                    if references::blocks_self(task, id) {
                        return Err(StoreError::InvalidRevision);
                    }
                    ("issue", Some(id.as_simple().to_string()))
                }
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

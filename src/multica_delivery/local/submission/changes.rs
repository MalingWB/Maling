//! The only draft write model: the backend merges the user's choice with frozen attachments.

use std::collections::BTreeMap;

use serde::{Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{DeliveryRecord, DeliveryTask, StoreError};
use super::references;
use crate::multica_delivery::{
    BlockCategory, Delivery, FieldValue, NewDefect, NodeRules, OutputSchema, parse_manifest_v1,
};

/// What the user chose. Field values are Number or Text only; frozen attachment fields
/// are named by their stored reference and refilled by the store.
#[derive(Debug, Default)]
pub struct DraftInput {
    /// Supplied by the trusted gateway, never by the IPC draft.
    pub node_rules: crate::multica_delivery::NodeRules,
    pub conclusion: DraftConclusion,
    pub fields: BTreeMap<String, FieldValue>,
    /// Required by Fail and Blocked; ignored by Pass.
    pub reason: Option<String>,
    pub note: Option<String>,
    /// Ordinary defect references of a Fail conclusion.
    pub bug_ids: Vec<Uuid>,
    /// Defects a Fail conclusion proposes to create.
    pub defects: Vec<NewDefect>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum DraftConclusion {
    #[default]
    Pass,
    Fail,
    Blocked(BlockCategory),
}

fn stored_fields(record: &DeliveryRecord) -> impl Iterator<Item = (&String, &FieldValue)> {
    record
        .draft
        .as_ref()
        .and_then(Delivery::fields)
        .into_iter()
        .flatten()
}

/// The new draft of one save; its attachments are the ones already frozen.
pub(super) fn merge(
    record: &DeliveryRecord,
    input: DraftInput,
    schema: &OutputSchema,
) -> Result<Delivery, StoreError> {
    let invalid = || StoreError::InvalidRevision;
    let rules = input.node_rules;
    // A turn still running has no draft to edit; its result arrives through publication.
    if record.draft.is_none() && !record.has_missing_result() {
        return Err(invalid());
    }
    let proposed = !input.bug_ids.is_empty() || !input.defects.is_empty();
    let reason = input.reason.filter(|reason| !reason.trim().is_empty());
    // The form's cleared or blank note is no note, as in a parsed result.
    let note = input.note.filter(|note| !note.trim().is_empty());
    let mut fields = input.fields;
    // Input values are Number or Text only; frozen references come from the stored draft.
    if fields
        .values()
        .any(|value| matches!(value, FieldValue::File(_)))
    {
        return Err(invalid());
    }
    // A frozen attachment field cannot be removed or pointed at another file.
    for (key, value) in stored_fields(record) {
        if let FieldValue::File(text) = value {
            if fields.get(key) != Some(&FieldValue::Text(text.clone())) {
                return Err(invalid());
            }
            fields.insert(key.clone(), value.clone());
        }
    }
    let draft = match input.conclusion {
        // A draft whose defects were already created cannot become a plain pass.
        DraftConclusion::Pass => {
            if proposed || record.created.has_defect() {
                return Err(StoreError::InvalidRevision);
            }
            Delivery::Pass { fields, note }
        }
        DraftConclusion::Fail => Delivery::Fail {
            fields,
            note,
            reason: reason.ok_or(StoreError::InvalidRevision)?,
            defects: input
                .defects
                .into_iter()
                .enumerate()
                .map(|(ordinal, mut defect)| {
                    // The edit form submits no description. A proposal kept at its
                    // position under the same title keeps what the report wrote, so
                    // editing another member of the batch drops no reproduction step.
                    if defect.description.is_none()
                        && let Some(Delivery::Fail {
                            defects: stored, ..
                        }) = &record.draft
                        && let Some(stored) = stored.get(ordinal)
                        && stored.title == defect.title
                    {
                        defect.description.clone_from(&stored.description);
                    }
                    defect
                })
                .collect(),
            bug_ids: input.bug_ids,
        },
        // A block has no completion fields, cannot keep a frozen attachment, and
        // cannot conclude a draft whose defects were already created.
        DraftConclusion::Blocked(category) => {
            if proposed || !record.attachments.is_empty() || record.created.has_defect() {
                return Err(invalid());
            }
            Delivery::Blocked {
                category,
                reason: reason.ok_or(StoreError::InvalidRevision)?,
            }
        }
    };
    rules
        .validate_with_schema(schema, &draft)
        .map_err(StoreError::NodeRule)?;
    if record.draft.as_ref() == Some(&draft) {
        return Err(StoreError::InvalidRevision);
    }
    Ok(draft)
}

/// The stored document of a saved draft. Its standalone files are the ones the
/// published manifest froze: a save never selects or drops a file.
pub(super) fn encode(
    task: &DeliveryTask,
    delivery: Delivery,
    schema: &OutputSchema,
    rules: &NodeRules,
    files: &[String],
) -> Result<Vec<u8>, StoreError> {
    let files = wire_files(files);
    let document = match delivery {
        Delivery::Pass { fields, note } => Document::Pass {
            fields: wire_fields(fields),
            note,
            files,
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
            files,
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
    let bytes = serde_json::to_vec(&document).map_err(|_| StoreError::InvalidRevision)?;
    // The stored document is the validated v1 form, never the caller's view of it.
    let manifest = parse_manifest_v1(&bytes).map_err(|_| StoreError::InvalidRevision)?;
    schema
        .validate(&manifest.delivery)
        .map_err(|_| StoreError::InvalidRevision)?;
    rules
        .validate_manifest(schema, &manifest)
        .map_err(|_| StoreError::InvalidRevision)?;
    Ok(bytes)
}

fn wire_files(files: &[String]) -> Vec<FileRef> {
    files
        .iter()
        .map(|file| FileRef { file: file.clone() })
        .collect()
}

#[derive(Serialize)]
struct FileRef {
    file: String,
}

fn wire_fields(fields: BTreeMap<String, FieldValue>) -> BTreeMap<String, Value> {
    fields
        .into_iter()
        .map(|(key, value)| {
            let value = match value {
                FieldValue::Number(number) => Value::Number(number),
                FieldValue::Text(text) => Value::String(text),
                FieldValue::File(name) => json!({"file": name}),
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
        #[serde(skip_serializing_if = "Vec::is_empty")]
        files: Vec<FileRef>,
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
        #[serde(skip_serializing_if = "Vec::is_empty")]
        files: Vec<FileRef>,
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

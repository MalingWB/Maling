//! Multica `result.json` v1 describes a candidate, never a request or an authorization.
//! The claim's output schema must still validate pass/fail fields. IDs and local names
//! are unverified: the runtime must resolve ownership, check the opened files and
//! enforce individual and aggregate byte limits when freezing them.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde::Deserialize;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use uuid::Uuid;

pub mod local;
mod schema;
pub use schema::{OutputSchema, SchemaError};

#[cfg(test)]
mod tests;

pub const MAX_DELIVERY_BYTES: usize = 256 * 1024;
pub const MAX_LOCAL_ATTACHMENTS: usize = 10;
pub const MAX_NEW_DEFECTS: usize = 20;
/// The inputs of one task: at most this many files, each and all together within
/// these byte limits. They are streamed, never held in memory.
pub const MAX_INPUT_FILES: usize = 50;
pub const MAX_INPUT_FILE_BYTES: u64 = 100 * 1024 * 1024;
pub const MAX_INPUT_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// The server accepts at most this many characters in a conclusion's fields and note
/// together. A proposed defect's description keeps the same bound per item.
pub const MAX_OUTPUT_CHARS: usize = 16_000;

pub type DeliveryFields = BTreeMap<String, FieldValue>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Number(Number),
    /// Includes links and existing attachment IDs until the schema identifies their type.
    Text(String),
    File(String),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NewDefect {
    pub title: String,
    pub severity: DefectSeverity,
    pub found_stage: FoundStage,
    /// What the report established about the problem; absent when it wrote none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DefectSeverity {
    Blocker,
    Critical,
    Major,
    Minor,
    Trivial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FoundStage {
    Dev,
    Test,
    Regression,
    Production,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockCategory {
    Upstream,
    Issue(Uuid),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Pass {
        fields: DeliveryFields,
        note: Option<String>,
    },
    Fail {
        fields: DeliveryFields,
        note: Option<String>,
        reason: String,
        defects: Vec<NewDefect>,
        bug_ids: Vec<Uuid>,
    },
    Blocked {
        category: BlockCategory,
        reason: String,
    },
}

impl Delivery {
    /// No completion fields are applicable to a blocked task.
    pub fn fields(&self) -> Option<&DeliveryFields> {
        match self {
            Self::Pass { fields, .. } | Self::Fail { fields, .. } => Some(fields),
            Self::Blocked { .. } => None,
        }
    }
}

/// What the server lets the claimed node conclude, fixed when the task is dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeRules {
    /// A node with a single round cannot conclude "fail"; the server refuses it there.
    pub can_fail: bool,
    /// The node requires a written result: "pass" and "fail" then need a note.
    pub require_output: bool,
    /// A structured node may accept an optional note alongside its fields.
    pub output_note: bool,
    /// The node binds a standalone file list to its conclusion (`files` in the manifest).
    pub attachment_list: bool,
}

impl Default for NodeRules {
    /// Nothing is withheld when the server did not say, and no file list is offered.
    fn default() -> Self {
        Self {
            can_fail: true,
            require_output: false,
            output_note: true,
            attachment_list: false,
        }
    }
}

/// A `result.json` v1: the conclusion and the local files it delivers beside any
/// `file` field. The list is part of the candidate, never of a saved document's
/// authorization to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub delivery: Delivery,
    /// The standalone files in the order the manifest lists them, as written.
    pub files: Vec<String>,
}

/// Structural errors carry no candidate values or parser diagnostics.
#[derive(Debug, PartialEq, Eq)]
pub enum DeliveryError {
    TooLarge,
    InvalidUtf8,
    InvalidJson,
    DuplicateKey { pointer: String },
    ExpectedObject,
    InvalidConclusion,
    UnexpectedField { pointer: String },
    InvalidNote,
    InvalidReason,
    InvalidCategory,
    InvalidBlockIssueId,
    InvalidFields,
    InvalidField { field: String },
    UnsafeFileName { field: String },
    TooManyLocalAttachments,
    InvalidFiles,
    InvalidFile { index: usize },
    InvalidDefects,
    TooManyDefects,
    InvalidDefect { index: usize },
    InvalidBugIds,
    InvalidBugId { index: usize },
    DuplicateBugId { index: usize },
}

/// Parse one bounded UTF-8 object. Optional members may be absent, never `null`.
pub fn parse_delivery_v1(bytes: &[u8]) -> Result<Delivery, DeliveryError> {
    parse_v1(decode_v1(bytes)?, false).map(|manifest| manifest.delivery)
}

/// `parse_delivery_v1` for a manifest: `pass` and `fail` may also carry a top-level
/// `files` array of `{"file":"<name>"}`, counted with the files the fields reference.
pub fn parse_manifest_v1(bytes: &[u8]) -> Result<Manifest, DeliveryError> {
    parse_v1(decode_v1(bytes)?, true)
}

// The managed turn can resolve explicit previous-slot references between strict
// decoding and validation. Stored documents never carry an unresolved reference.
fn decode_v1(bytes: &[u8]) -> Result<Map<String, Value>, DeliveryError> {
    if bytes.len() > MAX_DELIVERY_BYTES {
        return Err(DeliveryError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| DeliveryError::InvalidUtf8)?;
    let mut decoder = serde_json::Deserializer::from_str(text);
    let mut strict = StrictJson::default();
    let value = strict.deserialize(&mut decoder).map_err(|_| {
        if strict.duplicate_rev.is_empty() {
            DeliveryError::InvalidJson
        } else {
            DeliveryError::DuplicateKey {
                pointer: json_pointer(strict.duplicate_rev.iter().rev().map(String::as_str)),
            }
        }
    })?;
    decoder.end().map_err(|_| DeliveryError::InvalidJson)?;
    let Value::Object(root) = value else {
        return Err(DeliveryError::ExpectedObject);
    };
    Ok(root)
}

/// Adapt only an Agent candidate, never a published manifest. Parse anything we remove
/// strictly; the ordinary v1 parser then checks the remaining data and combined file limit.
fn normalize_output(
    root: &mut Map<String, Value>,
    schema: &OutputSchema,
    rules: &NodeRules,
) -> Result<bool, DeliveryError> {
    if !matches!(
        root.get("conclusion").and_then(Value::as_str),
        Some("pass" | "fail")
    ) {
        return Ok(false);
    }
    let structured = schema.accepts_fields(rules);
    let mut changed = false;
    if !schema.accepts_note(rules) && root.contains_key("note") {
        parse_note(root.remove("note"))?;
        changed = true;
    }
    if structured || !root.contains_key("fields") {
        return Ok(changed);
    }
    let fields = parse_fields(root.remove("fields"))?;
    let summarize = rules.require_output
        && root
            .get("note")
            .is_none_or(|v| v.as_str().is_some_and(|s| s.trim().is_empty()));
    let mut summary = Vec::new();
    for (key, value) in fields {
        match value {
            FieldValue::File(name) => root
                .entry("files")
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or(DeliveryError::InvalidFiles)?
                .push(serde_json::json!({"file": name})),
            FieldValue::Number(n) if summarize => summary.push(format!("{key}: {n}")),
            FieldValue::Text(s) if summarize && !s.trim().is_empty() => {
                summary.push(format!("{key}: {s}"));
            }
            _ => {}
        }
    }
    if !summary.is_empty() {
        root.insert("note".into(), summary.join("\n").into());
    }
    Ok(true)
}

fn parse_v1(mut root: Map<String, Value>, manifest: bool) -> Result<Manifest, DeliveryError> {
    let conclusion = root.remove("conclusion");
    let conclusion = conclusion.as_ref().and_then(Value::as_str);
    let delivery = match conclusion {
        Some("pass") => Delivery::Pass {
            fields: parse_fields(root.remove("fields"))?,
            note: parse_note(root.remove("note"))?,
        },
        Some("fail") => Delivery::Fail {
            reason: nonblank(root.remove("reason")).ok_or(DeliveryError::InvalidReason)?,
            fields: parse_fields(root.remove("fields"))?,
            note: parse_note(root.remove("note"))?,
            defects: parse_defects(root.remove("defects"))?,
            bug_ids: parse_bug_ids(root.remove("bug_ids"))?,
        },
        Some("blocked") => {
            let category = match root.remove("category").as_ref().and_then(Value::as_str) {
                Some("upstream") => BlockCategory::Upstream,
                Some("other") => BlockCategory::Other,
                Some("issue") => BlockCategory::Issue(
                    parse_id(root.remove("block_issue_id"))
                        .ok_or(DeliveryError::InvalidBlockIssueId)?,
                ),
                _ => return Err(DeliveryError::InvalidCategory),
            };
            Delivery::Blocked {
                category,
                reason: nonblank(root.remove("reason")).ok_or(DeliveryError::InvalidReason)?,
            }
        }
        _ => return Err(DeliveryError::InvalidConclusion),
    };
    // Only a manifest's pass or fail carries the standalone file list.
    let files = match root.remove("files") {
        None => Vec::new(),
        Some(value) if manifest && matches!(conclusion, Some("pass" | "fail")) => {
            let referenced = delivery
                .fields()
                .into_iter()
                .flatten()
                .filter(|(_, value)| matches!(value, FieldValue::File(_)))
                .count();
            parse_files(value, referenced)?
        }
        // Includes members belonging only to a different conclusion/category, even if empty.
        Some(_) => {
            return Err(DeliveryError::UnexpectedField {
                pointer: json_pointer(["files"]),
            });
        }
    };
    if let Some(key) = root.keys().next() {
        return Err(DeliveryError::UnexpectedField {
            pointer: json_pointer([key.as_str()]),
        });
    }
    Ok(Manifest { delivery, files })
}

/// The standalone files share the count of the field files: one list of attachments.
fn parse_files(value: Value, referenced: usize) -> Result<Vec<String>, DeliveryError> {
    let Value::Array(items) = value else {
        return Err(DeliveryError::InvalidFiles);
    };
    if referenced + items.len() > MAX_LOCAL_ATTACHMENTS {
        return Err(DeliveryError::TooManyLocalAttachments);
    }
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let invalid = || DeliveryError::InvalidFile { index };
            let Value::Object(mut entry) = item else {
                return Err(invalid());
            };
            if let Some(key) = entry.keys().find(|key| key.as_str() != "file") {
                return Err(DeliveryError::UnexpectedField {
                    pointer: json_pointer(["files", &index.to_string(), key]),
                });
            }
            let Some(Value::String(name)) = entry.remove("file") else {
                return Err(invalid());
            };
            // A standalone file is named like a field's: one portable component.
            if !safe_file_name(&name) {
                return Err(invalid());
            }
            Ok(name)
        })
        .collect()
}

fn parse_note(value: Option<Value>) -> Result<Option<String>, DeliveryError> {
    match value {
        None => Ok(None),
        // A blank note is no note: a node that takes no output must never be sent one.
        Some(Value::String(note)) => Ok((!note.trim().is_empty()).then_some(note)),
        _ => Err(DeliveryError::InvalidNote),
    }
}

fn nonblank(value: Option<Value>) -> Option<String> {
    match value? {
        Value::String(text) if !text.trim().is_empty() => Some(text),
        _ => None,
    }
}

fn parse_id(value: Option<Value>) -> Option<Uuid> {
    let value = value?;
    let id = Uuid::try_parse(value.as_str()?).ok()?;
    (!id.is_nil()).then_some(id)
}

fn parse_bug_ids(value: Option<Value>) -> Result<Vec<Uuid>, DeliveryError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err(DeliveryError::InvalidBugIds);
    };
    let mut seen = HashSet::new();
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let id = parse_id(Some(item)).ok_or(DeliveryError::InvalidBugId { index })?;
            if !seen.insert(id) {
                return Err(DeliveryError::DuplicateBugId { index });
            }
            Ok(id)
        })
        .collect()
}

// Serde also accepts {"major": null} for a unit variant. v1 permits only a string.
fn defect_enum<T: de::DeserializeOwned>(value: Option<Value>) -> Option<T> {
    serde_json::from_value(value.filter(Value::is_string)?).ok()
}

fn parse_defects(value: Option<Value>) -> Result<Vec<NewDefect>, DeliveryError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err(DeliveryError::InvalidDefects);
    };
    if items.len() > MAX_NEW_DEFECTS {
        return Err(DeliveryError::TooManyDefects);
    }
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let invalid = || DeliveryError::InvalidDefect { index };
            let Value::Object(mut defect) = item else {
                return Err(invalid());
            };
            let result = NewDefect {
                title: nonblank(defect.remove("title")).ok_or_else(invalid)?,
                severity: defect_enum(defect.remove("severity")).ok_or_else(invalid)?,
                found_stage: defect_enum(defect.remove("found_stage")).ok_or_else(invalid)?,
                description: parse_description(defect.remove("description"), index)?,
            };
            if let Some(key) = defect.keys().next() {
                return Err(DeliveryError::UnexpectedField {
                    pointer: json_pointer(["defects", &index.to_string(), key]),
                });
            }
            Ok(result)
        })
        .collect()
}

/// Absent, or one nonblank string no longer than a written output.
fn parse_description(value: Option<Value>, index: usize) -> Result<Option<String>, DeliveryError> {
    match value {
        None => Ok(None),
        Some(Value::String(text))
            if !text.trim().is_empty() && text.chars().count() <= MAX_OUTPUT_CHARS =>
        {
            Ok(Some(text))
        }
        Some(_) => Err(DeliveryError::InvalidDefect { index }),
    }
}

fn parse_fields(value: Option<Value>) -> Result<DeliveryFields, DeliveryError> {
    let Some(value) = value else {
        return Ok(DeliveryFields::new());
    };
    let Value::Object(items) = value else {
        return Err(DeliveryError::InvalidFields);
    };
    let mut fields = DeliveryFields::new();
    let mut attachments = 0;
    for (field, value) in items {
        if !valid_key(&field) {
            return Err(DeliveryError::InvalidFields);
        }
        let parsed = match value {
            Value::Number(number) => FieldValue::Number(number),
            Value::String(text) => FieldValue::Text(text),
            Value::Object(mut reference) => {
                if let Some(key) = reference.keys().find(|key| key.as_str() != "file") {
                    return Err(DeliveryError::UnexpectedField {
                        pointer: json_pointer(["fields", &field, key]),
                    });
                }
                let Some(Value::String(name)) = reference.remove("file") else {
                    return Err(DeliveryError::InvalidField { field });
                };
                attachments += 1;
                if attachments > MAX_LOCAL_ATTACHMENTS {
                    return Err(DeliveryError::TooManyLocalAttachments);
                }
                if !safe_file_name(&name) {
                    return Err(DeliveryError::UnsafeFileName { field });
                }
                FieldValue::File(name)
            }
            _ => return Err(DeliveryError::InvalidField { field }),
        };
        fields.insert(field, parsed);
    }
    Ok(fields)
}

fn valid_key(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

// Apply Windows component rules on every host, including alternate streams and
// device aliases with extensions, spaces before a dot, or superscript digits.
pub(crate) fn safe_file_name(name: &str) -> bool {
    if !valid_key(name)
        || name.ends_with('.')
        || name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) && !matches!(
        port,
        Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

fn json_pointer<'a>(segments: impl IntoIterator<Item = &'a str>) -> String {
    let mut pointer = String::new();
    for segment in segments {
        pointer.push('/');
        pointer.push_str(&segment.replace('~', "~0").replace('/', "~1"));
    }
    pointer
}

// serde_json::Value normally overwrites duplicate keys. Intercept every map
// before that loss. Record the path only while propagating a duplicate error,
// so no keys or array indices need copying on the successful path.
#[derive(Default)]
struct StrictJson {
    duplicate_rev: Vec<String>,
}

impl StrictJson {
    fn add_parent(&mut self, parent: impl ToString) {
        if !self.duplicate_rev.is_empty() {
            self.duplicate_rev.push(parent.to_string());
        }
    }
}

impl<'de> DeserializeSeed<'de> for &mut StrictJson {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for &mut StrictJson {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("json")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq
            .next_element_seed(&mut *self)
            .inspect_err(|_| self.add_parent(items.len()))?
        {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                self.duplicate_rev.push(key);
                return Err(de::Error::custom("duplicate_key"));
            }
            let value = map
                .next_value_seed(&mut *self)
                .inspect_err(|_| self.add_parent(&key))?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

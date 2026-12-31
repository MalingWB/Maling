//! Field rules from the claimed node, not a JSON Schema document or a business gate.
use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate};
use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer};
use url::Url;
use uuid::Uuid;

use super::{Delivery, FieldValue, Manifest, NodeRules};

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Number,
    Text,
    Long,
    Enum,
    Date,
    Link,
    File,
}

struct Definition {
    key: String,
    rule: FieldRule,
}

#[derive(Debug)]
struct FieldRule {
    kind: Kind,
    required: bool,
    options: Vec<String>,
}

// Unit variants normally also accept {"text": null}; the wire type is a string.
fn field_kind<'de, D: Deserializer<'de>>(d: D) -> Result<Kind, D::Error> {
    use serde::de::IntoDeserializer;
    Kind::deserialize(String::deserialize(d)?.into_deserializer())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireDefinition {
    key: String,
    #[serde(default, rename = "name")]
    _name: String,
    #[serde(rename = "type", deserialize_with = "field_kind")]
    kind: Kind,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    options: Vec<String>,
}

// Derived structs also accept positional arrays; pass only named entries to Serde's checks.
impl<'de> Deserialize<'de> for Definition {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct DefinitionVisitor;
        impl<'de> Visitor<'de> for DefinitionVisitor {
            type Value = Definition;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an output field object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Definition, A::Error> {
                let wire = WireDefinition::deserialize(MapAccessDeserializer::new(map))?;
                Ok(Definition {
                    key: wire.key,
                    rule: FieldRule {
                        kind: wire.kind,
                        required: wire.required,
                        options: wire.options,
                    },
                })
            }
        }
        d.deserialize_map(DefinitionVisitor)
    }
}

/// Containers use `#[serde(default)]`: omission means no fields; null or malformed is an error.
#[derive(Debug, Default, Deserialize)]
#[serde(try_from = "Vec<Definition>")]
pub struct OutputSchema(BTreeMap<String, FieldRule>);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    #[error("invalid_output_definition")]
    InvalidDefinition,
    #[error("unexpected_output_field")]
    UnexpectedField { key: String },
    #[error("missing_output_field")]
    MissingField { key: String },
    #[error("invalid_output_field")]
    InvalidField { key: String },
    #[error("node_cannot_fail")]
    NodeCannotFail,
    #[error("missing_output_note")]
    MissingNote,
    #[error("output_too_long")]
    OutputTooLong,
    /// The conclusion includes fields or a note the claimed node does not accept.
    #[error("output_not_accepted")]
    OutputNotAccepted,
    /// The node binds files only through its `file` fields, so a standalone file
    /// list in the manifest has nowhere to go.
    #[error("files_not_accepted")]
    FilesNotAccepted,
}

/// Checks a draft against what the server lets the claimed node conclude, so that a
/// conclusion the server would refuse is never published.
impl NodeRules {
    pub fn validate(&self, delivery: &Delivery) -> Result<(), SchemaError> {
        let (fields, note) = match delivery {
            Delivery::Pass { fields, note } => (fields, note.as_deref()),
            Delivery::Fail { fields, note, .. } => {
                if !self.can_fail {
                    return Err(SchemaError::NodeCannotFail);
                }
                (fields, note.as_deref())
            }
            // A block carries no completion output.
            Delivery::Blocked { .. } => return Ok(()),
        };
        if self.require_output && note.is_none_or(|text| text.trim().is_empty()) {
            return Err(SchemaError::MissingNote);
        }
        if !self.require_output && !self.output_note && note.is_some() {
            return Err(SchemaError::OutputNotAccepted);
        }
        let characters = |text: &str| text.chars().count();
        let written = note.map_or(0, characters)
            + fields
                .values()
                .map(|value| match value {
                    FieldValue::Number(number) => number.to_string().chars().count(),
                    FieldValue::Text(text) => characters(text),
                    // Submission replaces a local filename with its uploaded attachment ID.
                    FieldValue::File(_) => uuid::fmt::Hyphenated::LENGTH,
                })
                .sum::<usize>();
        if written > super::MAX_OUTPUT_CHARS {
            return Err(SchemaError::OutputTooLong);
        }
        Ok(())
    }

    /// Validate the final projection, not the Agent's unadapted candidate.
    pub fn validate_with_schema(
        &self,
        schema: &OutputSchema,
        delivery: &Delivery,
    ) -> Result<(), SchemaError> {
        self.validate(delivery)?;
        let (Delivery::Pass { fields, note } | Delivery::Fail { fields, note, .. }) = delivery
        else {
            return Ok(());
        };
        if note.is_some() && !schema.accepts_note(self) {
            return Err(SchemaError::OutputNotAccepted);
        }
        if schema.accepts_fields(self) {
            schema.validate(delivery)?;
        } else if !fields.is_empty() {
            return Err(SchemaError::OutputNotAccepted);
        }
        Ok(())
    }

    /// `validate_with_schema`, plus the one rule that needs the whole manifest: a
    /// standalone file list is output only for a node that takes one.
    pub fn validate_manifest(
        &self,
        schema: &OutputSchema,
        manifest: &Manifest,
    ) -> Result<(), SchemaError> {
        if !self.attachment_list && !manifest.files.is_empty() {
            return Err(SchemaError::FilesNotAccepted);
        }
        self.validate_with_schema(schema, &manifest.delivery)
    }
}

impl TryFrom<Vec<Definition>> for OutputSchema {
    type Error = SchemaError;

    fn try_from(definitions: Vec<Definition>) -> Result<Self, Self::Error> {
        let mut fields = BTreeMap::new();
        for Definition { key, rule } in definitions {
            if !super::valid_key(&key)
                || (matches!(rule.kind, Kind::Enum)
                    && (rule.options.is_empty()
                        || rule.options.iter().any(|s| s.trim().is_empty())))
                || fields.insert(key, rule).is_some()
            {
                return Err(SchemaError::InvalidDefinition);
            }
        }
        Ok(Self(fields))
    }
}

/// Only file fields can name attachments. An HTTP(S) link is a value, not a reference.
pub(super) enum AttachmentRef {
    Local,
    Existing(Uuid),
}

impl OutputSchema {
    /// Multica checks free text first, even if the claim also lists fields.
    pub fn accepts_fields(&self, rules: &NodeRules) -> bool {
        !rules.require_output && !self.0.is_empty()
    }

    pub(super) fn accepts_note(&self, rules: &NodeRules) -> bool {
        rules.require_output || (!self.0.is_empty() && rules.output_note)
    }

    /// Checks shape only; the Runtime still resolves filenames and verifies ownership.
    pub fn validate(&self, delivery: &Delivery) -> Result<(), SchemaError> {
        self.validate_with_attachments(delivery, |_| {})
    }

    /// Collect references during validation; act on them only after the whole draft validates.
    pub(super) fn validate_with_attachments(
        &self,
        delivery: &Delivery,
        mut collect: impl FnMut(AttachmentRef),
    ) -> Result<(), SchemaError> {
        let Some(fields) = delivery.fields() else {
            // A block has its own reason/category contract, not completion fields.
            return Ok(());
        };
        for (key, value) in fields {
            let Some(definition) = self.0.get(key) else {
                return Err(SchemaError::UnexpectedField { key: key.clone() });
            };
            if let Some(attachment) = definition.validate(key, value)? {
                collect(attachment);
            }
        }
        for (key, rule) in &self.0 {
            if rule.required && !fields.contains_key(key) {
                return Err(SchemaError::MissingField { key: key.clone() });
            }
        }
        Ok(())
    }
}

impl FieldRule {
    fn validate(
        &self,
        key: &str,
        value: &FieldValue,
    ) -> Result<Option<AttachmentRef>, SchemaError> {
        let valid = match (self.kind, value) {
            (Kind::Number, FieldValue::Number(_)) => true,
            (Kind::Text | Kind::Long, FieldValue::Text(text)) => !text.trim().is_empty(),
            (Kind::Enum, FieldValue::Text(text)) => self.options.contains(text),
            (Kind::Date, FieldValue::Text(text)) => {
                (text.len() == 10 && NaiveDate::parse_from_str(text, "%F").is_ok())
                    || DateTime::parse_from_rfc3339(text).is_ok()
            }
            (Kind::Link, FieldValue::Text(text)) => http_link(text),
            (Kind::File, FieldValue::File(_)) => {
                return Ok(Some(AttachmentRef::Local));
            }
            (Kind::File, FieldValue::Text(text)) => {
                if text.len() == 36
                    && let Ok(id) = Uuid::try_parse(text)
                    && !id.is_nil()
                {
                    return Ok(Some(AttachmentRef::Existing(id)));
                }
                http_link(text)
            }
            _ => false,
        };
        if !valid {
            return Err(SchemaError::InvalidField {
                key: key.to_owned(),
            });
        }
        Ok(None)
    }
}

fn http_link(text: &str) -> bool {
    // URL's browser-style parser alone accepts inputs such as `https:report`.
    let Some((scheme, rest)) = text.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !rest.starts_with('/')
        && !text.contains(['\\', '\r', '\n', '\t', ' '])
        && Url::parse(text).is_ok_and(|url| url.has_host())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::multica_delivery::parse_delivery_v1;
    use serde_json::{Value, json};

    fn check(schema: &OutputSchema, data: Value) -> Result<(), SchemaError> {
        let draft = parse_delivery_v1(&serde_json::to_vec(&data).unwrap()).unwrap();
        schema.validate(&draft)
    }

    #[test]
    fn both_conclusions_use_the_claimed_schema_but_block_does_not() {
        let schema: OutputSchema = serde_json::from_value(json!([
            {"key":"pass_rate","name":"通过率","type":"number","required":true},
            {"key":"report","type":"file","required":true},
            {"key":"total","type":"number","required":false}
        ]))
        .unwrap();
        for mut data in [
            json!({"conclusion":"pass"}),
            json!({"conclusion":"fail","reason":"mismatch"}),
        ] {
            assert!(matches!(
                check(&schema, data.clone()),
                Err(SchemaError::MissingField { .. })
            ));
            // Zero is a valid number. The server, not this contract, applies the gate.
            data["fields"] = json!({"pass_rate":0,"report":{"file":"report.html"}});
            check(&schema, data.clone()).unwrap();
            data["fields"]["pass_rate"] = json!("95");
            assert_eq!(
                check(&schema, data),
                Err(SchemaError::InvalidField {
                    key: "pass_rate".into()
                })
            );
        }
        check(
            &schema,
            json!({"conclusion":"blocked","category":"upstream","reason":"offline"}),
        )
        .unwrap();
    }

    #[test]
    fn omitted_schema_is_not_a_wildcard_and_broken_schemas_do_not_default() {
        #[derive(Deserialize)]
        struct Flow {
            #[serde(default)]
            output_schema: OutputSchema,
        }
        let flow: Flow = serde_json::from_str("{}").unwrap();
        check(&flow.output_schema, json!({"conclusion":"pass"})).unwrap();
        assert!(matches!(
            check(
                &flow.output_schema,
                json!({"conclusion":"pass","fields":{"other":1}})
            ),
            Err(SchemaError::UnexpectedField { .. })
        ));
        for bad in [
            json!(null),
            json!({}),
            json!([{"type":"text"}]),
            json!([{"key":"x","type":"unknown"}]),
            json!([{"key":"x","type":"enum"}]),
            json!([{"key":"x","type":"text"},{"key":"x","type":"long"}]),
        ] {
            assert!(serde_json::from_value::<Flow>(json!({"output_schema":bad})).is_err());
        }
    }

    /// The server refuses any `fields` or `note` from a node that has neither field
    /// definitions nor a required written result (intranet reply F1/F7).
    #[test]
    fn a_node_without_definitions_or_a_written_result_takes_only_a_bare_conclusion() {
        let empty: OutputSchema = serde_json::from_str("[]").unwrap();
        let free = NodeRules::default();
        let conclude = |rules: &NodeRules, schema: &OutputSchema, data: Value| {
            let draft = parse_delivery_v1(&serde_json::to_vec(&data).unwrap()).unwrap();
            rules.validate_with_schema(schema, &draft)
        };
        let output_not_accepted = Err(SchemaError::OutputNotAccepted);
        assert!(!empty.accepts_fields(&free));
        for bare in [
            json!({"conclusion":"pass"}),
            json!({"conclusion":"pass","fields":{}}),
            // A blank note is parsed as no note at all.
            json!({"conclusion":"pass","note":" "}),
            json!({"conclusion":"fail","reason":"missed"}),
            json!({"conclusion":"fail","reason":"missed","fields":{}}),
            // A block carries no completion output on any node.
            json!({"conclusion":"blocked","category":"upstream","reason":"waiting"}),
        ] {
            assert_eq!(conclude(&free, &empty, bare.clone()), Ok(()), "{bare}");
        }
        for refused in [
            json!({"conclusion":"pass","note":"done"}),
            json!({"conclusion":"pass","fields":{"summary":"done"}}),
            json!({"conclusion":"fail","reason":"missed","note":"why"}),
            json!({"conclusion":"fail","reason":"missed","fields":{"summary":"done"}}),
        ] {
            assert_eq!(
                conclude(&free, &empty, refused.clone()),
                output_not_accepted,
                "{refused}"
            );
        }

        // A written result the node requires is output, and then a note is mandatory.
        let written = NodeRules {
            require_output: true,
            ..NodeRules::default()
        };
        assert!(empty.accepts_note(&written));
        let noted = json!({"conclusion":"pass","note":"done"});
        assert_eq!(conclude(&free, &empty, noted.clone()), output_not_accepted);
        conclude(&written, &empty, noted).unwrap();
        assert_eq!(
            conclude(&written, &empty, json!({"conclusion":"pass"})),
            Err(SchemaError::MissingNote)
        );

        // Field definitions are output too, with every other rule unchanged.
        let fields: OutputSchema =
            serde_json::from_str(r#"[{"key":"summary","type":"text"}]"#).unwrap();
        assert!(fields.accepts_fields(&free));
        conclude(&free, &fields, json!({"conclusion":"pass","note":"done"})).unwrap();
        conclude(
            &free,
            &fields,
            json!({"conclusion":"pass","fields":{"summary":"done"}}),
        )
        .unwrap();
        // An undefined field is the schema's own refusal, separate from the node rules.
        let unknown = parse_delivery_v1(br#"{"conclusion":"pass","fields":{"other":1}}"#).unwrap();
        assert_eq!(
            fields.validate(&unknown),
            Err(SchemaError::UnexpectedField {
                key: "other".into()
            })
        );
        let too_long = "字".repeat(crate::multica_delivery::MAX_OUTPUT_CHARS + 1);
        assert_eq!(
            conclude(&free, &fields, json!({"conclusion":"pass","note":too_long})),
            Err(SchemaError::OutputTooLong)
        );
        let single_round = NodeRules {
            can_fail: false,
            ..NodeRules::default()
        };
        assert_eq!(
            conclude(
                &single_round,
                &empty,
                json!({"conclusion":"fail","reason":"missed"})
            ),
            Err(SchemaError::NodeCannotFail)
        );
    }

    #[test]
    fn definitions_require_named_fields_string_types_and_usable_keys() {
        let schema: OutputSchema = serde_json::from_str(r#"[{"key":"x","type":"text"}]"#).unwrap();
        check(&schema, json!({"conclusion":"pass"})).unwrap();

        let accepted = [
            r#"[["x","text",false,[]]]"#,
            r#"[["x","label","text",false,[]]]"#,
            r#"[{"key":"x","type":"text","requried":true}]"#,
            r#"[{"key":"x","type":"text","name":null}]"#,
            r#"[{"key":"x","type":"text","name":1}]"#,
            r#"[{"key":"x","type":"text","name":"a","name":"b"}]"#,
            r#"[{"key":"x","type":"text","required":true,"required":false}]"#,
            r#"[{"key":"x","type":"text","type":"long"}]"#,
            r#"[{"key":"x","type":"text","options":[],"options":[]}]"#,
            r#"[{"key":"x","type":{"text":null}}]"#,
            r#"[{"key":"x","type":1}]"#,
            r#"[{"key":"a\nb","type":"text"}]"#,
            r#"[{"key":"x","key":"y","type":"text"}]"#,
        ]
        .into_iter()
        .filter(|wire| serde_json::from_str::<OutputSchema>(wire).is_ok())
        .collect::<Vec<_>>();
        assert!(
            accepted.is_empty(),
            "accepted malformed schemas: {accepted:?}"
        );
    }

    #[test]
    fn field_types_do_not_coerce_or_infer_local_paths() {
        for (kind, valid, invalid) in [
            ("text", json!("OK"), json!(1)),
            ("long", json!("a\nb"), json!({"file":"report"})),
            ("enum", json!("OK"), json!("ok")),
            ("date", json!("2024-02-29"), json!("2025-02-29")),
            (
                "date",
                json!("2026-12-12T10:30:00+08:00"),
                json!("2026-12-12T10:30:00"),
            ),
            (
                "link",
                json!("https://example.org/pr/42"),
                json!("https:report"),
            ),
            ("file", json!({"file":"report.html"}), json!("report.html")),
            (
                "file",
                json!("153154f9-aa5f-49ea-b808-bb495d4614d7"),
                json!("file:///a"),
            ),
            (
                "file",
                json!("http://example.org/a"),
                json!("javascript:alert(1)"),
            ),
        ] {
            let schema: OutputSchema =
                serde_json::from_value(json!([{"key":"v","type":kind,"options":["OK"]}])).unwrap();
            let pass = |v: Value| json!({"conclusion":"pass","fields":{"v":v}});
            check(&schema, pass(valid)).unwrap();
            assert!(
                matches!(
                    check(&schema, pass(invalid)),
                    Err(SchemaError::InvalidField { .. })
                ),
                "{kind}"
            );
        }
    }
}

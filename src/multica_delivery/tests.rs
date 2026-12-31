use super::*;
use serde_json::json;

const ID: &str = "daa7d324-ab25-4eba-85f6-b7bb3cd41f29";

fn parse(value: Value) -> Result<Delivery, DeliveryError> {
    parse_delivery_v1(&serde_json::to_vec(&value).unwrap())
}

#[test]
fn pass_preserves_values_until_schema_validation() {
    let delivery = parse(json!({
        "conclusion":"pass", "note":"已补充边界用例",
        "fields":{"pr":"https://example.org/pr/42", "count":0, "rate":12.5, "report":ID}
    }))
    .unwrap();
    assert_eq!(
        delivery,
        Delivery::Pass {
            note: Some("已补充边界用例".into()),
            fields: DeliveryFields::from([
                (
                    "pr".into(),
                    FieldValue::Text("https://example.org/pr/42".into())
                ),
                ("count".into(), FieldValue::Number(0.into())),
                (
                    "rate".into(),
                    FieldValue::Number(Number::from_f64(12.5).unwrap())
                ),
                ("report".into(), FieldValue::Text(ID.into())),
            ]),
        }
    );
    assert_eq!(
        parse(json!({"conclusion":"pass"})).unwrap().fields(),
        Some(&DeliveryFields::new())
    );
}

#[test]
fn fail_separates_proposals_existing_ids_and_local_references() {
    let delivery = parse(json!({
        "conclusion":"fail", "reason":"金额不一致", "note":"复现稳定",
        "fields":{"report":{"file":"报告 1.html"}, "logs":{"file":"logs.txt"}},
        "defects":[{"title":"退款差异", "severity":"major", "found_stage":"test"}],
        "bug_ids":[ID]
    }))
    .unwrap();
    assert_eq!(
        delivery,
        Delivery::Fail {
            reason: "金额不一致".into(),
            note: Some("复现稳定".into()),
            fields: DeliveryFields::from([
                ("report".into(), FieldValue::File("报告 1.html".into())),
                ("logs".into(), FieldValue::File("logs.txt".into())),
            ]),
            defects: vec![NewDefect {
                title: "退款差异".into(),
                severity: DefectSeverity::Major,
                found_stage: FoundStage::Test,
                description: None,
            }],
            bug_ids: vec![Uuid::parse_str(ID).unwrap()],
        }
    );
    assert!(parse(json!({"conclusion":"fail","reason":"未通过"})).is_ok());
}

/// A proposal may say what the report established about the problem. The text is
/// kept verbatim; anything but one nonblank, bounded string is not a description.
#[test]
fn defect_description_is_an_optional_nonblank_bounded_string() {
    let with = |description: Option<Value>| {
        let mut input = json!({"conclusion":"fail", "reason":"x", "defects":[{
            "title":"wrong total", "severity":"major", "found_stage":"test"
        }]});
        if let Some(description) = description {
            input["defects"][0]["description"] = description;
        }
        input
    };
    let description = |input: Value| match parse(input).unwrap() {
        Delivery::Fail { defects, .. } => defects.into_iter().next().unwrap().description,
        other => panic!("unexpected {other:?}"),
    };
    let text = "  步骤：打开订单页；预期 100，实际 90。\n";
    assert_eq!(description(with(None)), None);
    assert_eq!(description(with(Some(json!(text)))), Some(text.to_owned()));
    assert_eq!(
        description(with(Some(json!("字".repeat(MAX_OUTPUT_CHARS)))))
            .map(|text| text.chars().count()),
        Some(MAX_OUTPUT_CHARS)
    );
    let valid = json!({"title":"x", "severity":"major", "found_stage":"test"});
    for invalid in [
        Value::Null,
        json!(""),
        json!(" \n\t"),
        json!(17),
        json!(["step"]),
        json!("字".repeat(MAX_OUTPUT_CHARS + 1)),
    ] {
        assert_eq!(
            parse(with(Some(invalid.clone()))),
            Err(DeliveryError::InvalidDefect { index: 0 }),
            "{invalid:?}"
        );
        // The index names the member that carried it.
        let mut bad = valid.clone();
        bad["description"] = invalid.clone();
        let defects = json!([valid.clone(), bad]);
        assert_eq!(
            parse(json!({"conclusion":"fail", "reason":"x", "defects":defects})),
            Err(DeliveryError::InvalidDefect { index: 1 }),
            "{invalid:?}"
        );
    }
    // A description does not open the member to any other key.
    let mut input = with(Some(json!("steps")));
    input["defects"][0]["parent_id"] = json!(ID);
    assert_eq!(
        parse(input),
        Err(DeliveryError::UnexpectedField {
            pointer: "/defects/0/parent_id".into()
        })
    );
}

#[test]
fn blocked_has_no_completion_fields_and_only_issue_takes_an_id() {
    for (name, category) in [
        ("upstream", BlockCategory::Upstream),
        ("other", BlockCategory::Other),
    ] {
        let mut input = json!({"conclusion":"blocked", "category":name, "reason":"等待"});
        let delivery = parse(input.clone()).unwrap();
        assert_eq!(delivery.fields(), None);
        assert_eq!(
            delivery,
            Delivery::Blocked {
                category,
                reason: "等待".into()
            }
        );
        input["block_issue_id"] = json!(ID);
        assert_eq!(
            parse(input),
            Err(DeliveryError::UnexpectedField {
                pointer: "/block_issue_id".into()
            })
        );
    }
    let mut input = json!({"conclusion":"blocked", "category":"issue", "reason":"等待"});
    assert_eq!(
        parse(input.clone()),
        Err(DeliveryError::InvalidBlockIssueId)
    );
    input["block_issue_id"] = json!("not-an-id");
    assert_eq!(
        parse(input.clone()),
        Err(DeliveryError::InvalidBlockIssueId)
    );
    input["block_issue_id"] = json!(ID);
    assert_eq!(
        parse(input),
        Ok(Delivery::Blocked {
            category: BlockCategory::Issue(Uuid::parse_str(ID).unwrap()),
            reason: "等待".into()
        })
    );
}

/// The node rules refuse what the server would refuse, before anything is published.
#[test]
fn node_rules_refuse_fail_missing_note_and_oversized_output() {
    let fail =
        parse(json!({"conclusion":"fail","reason":"missed the goal","bug_ids":[ID]})).unwrap();
    let pass = parse(json!({"conclusion":"pass"})).unwrap();
    let noted = parse(json!({"conclusion":"pass","note":"done"})).unwrap();
    let blocked =
        parse(json!({"conclusion":"blocked","category":"upstream","reason":"waiting"})).unwrap();
    let single_round = NodeRules {
        can_fail: false,
        ..NodeRules::default()
    };
    assert_eq!(
        single_round.validate(&fail),
        Err(SchemaError::NodeCannotFail)
    );
    assert_eq!(single_round.validate(&pass), Ok(()));
    assert_eq!(single_round.validate(&blocked), Ok(()));
    let written = NodeRules {
        require_output: true,
        ..NodeRules::default()
    };
    assert_eq!(written.validate(&fail), Err(SchemaError::MissingNote));
    assert_eq!(written.validate(&pass), Err(SchemaError::MissingNote));
    let blank = parse(json!({"conclusion":"pass","note":"  \n "})).unwrap();
    assert_eq!(written.validate(&blank), Err(SchemaError::MissingNote));
    assert_eq!(written.validate(&noted), Ok(()));
    assert_eq!(written.validate(&blocked), Ok(()));
    let at_limit = "字".repeat(MAX_OUTPUT_CHARS);
    let fits = parse(json!({"conclusion":"pass","note":at_limit})).unwrap();
    let over = parse(json!({"conclusion":"pass","note":format!("{at_limit}字")})).unwrap();
    assert_eq!(NodeRules::default().validate(&fits), Ok(()));
    assert_eq!(
        NodeRules::default().validate(&over),
        Err(SchemaError::OutputTooLong)
    );
    // Submission replaces the one-character filename with the attachment UUID.
    let schema = serde_json::from_value(json!([{"key":"report","type":"file"}])).unwrap();
    let local = parse(json!({
        "conclusion":"pass", "note":"字".repeat(MAX_OUTPUT_CHARS - 1),
        "fields":{"report":{"file":"a"}}
    }))
    .unwrap();
    assert_eq!(
        NodeRules::default().validate_with_schema(&schema, &local),
        Err(SchemaError::OutputTooLong)
    );
}

#[test]
fn rejects_invalid_conclusions_and_blank_reasons() {
    for input in [
        json!({}),
        json!({"conclusion":"PASS"}),
        json!({"conclusion":false}),
    ] {
        assert_eq!(parse(input), Err(DeliveryError::InvalidConclusion));
    }
    for input in [
        json!({"conclusion":"fail"}),
        json!({"conclusion":"fail", "reason":false}),
        json!({"conclusion":"blocked", "category":"other", "reason":" \n\t"}),
    ] {
        assert_eq!(parse(input), Err(DeliveryError::InvalidReason));
    }
    assert_eq!(
        parse(json!({"conclusion":"blocked", "reason":"x", "category":"unknown"})),
        Err(DeliveryError::InvalidCategory)
    );
}

#[test]
fn rejects_unknown_and_mutually_exclusive_members_even_when_empty() {
    for input in [
        json!({"conclusion":"pass", "task_id":ID}),
        json!({"conclusion":"pass", "reason":null}),
        json!({"conclusion":"pass", "defects":[]}),
        json!({"conclusion":"pass", "bug_ids":[]}),
        json!({"conclusion":"fail", "reason":"x", "category":"upstream"}),
        json!({"conclusion":"fail", "reason":"x", "block_issue_id":ID}),
        json!({"conclusion":"blocked", "category":"other", "reason":"x", "fields":{}}),
        json!({"conclusion":"blocked", "category":"other", "reason":"x", "note":""}),
        json!({"conclusion":"blocked", "category":"other", "reason":"x", "defects":[]}),
    ] {
        assert!(matches!(
            parse(input),
            Err(DeliveryError::UnexpectedField { .. })
        ));
    }
}

#[test]
fn rejects_duplicate_keys_before_mapping_including_escaped_keys_and_arrays() {
    for input in [
        r#"{"conclusion":"pass","conclusion":"pass"}"#,
        r#"{"conclusion":"pass","fields":{"a":1,"\u0061":2}}"#,
        r#"{"conclusion":"pass","fields":{"a":{"file":"bad","file":"good"}}}"#,
        r#"{"conclusion":"fail","reason":"x","defects":[{"title":"a","title":"b","severity":"s","found_stage":"t"}]}"#,
        r#"{"conclusion":"pass","extra":[[{"a":1,"a":2}]]}"#,
    ] {
        assert!(matches!(
            parse_delivery_v1(input.as_bytes()),
            Err(DeliveryError::DuplicateKey { .. })
        ));
    }
}

#[test]
fn duplicate_key_errors_distinguish_array_positions() {
    let first = br#"{"defects":[{"title":"x","title":"y"},{}]}"#;
    let second = br#"{"defects":[{},{"title":"x","title":"y"}]}"#;
    assert_ne!(
        parse_delivery_v1(first).unwrap_err(),
        parse_delivery_v1(second).unwrap_err()
    );
}

#[test]
fn unknown_key_errors_distinguish_members() {
    let first = br#"{"conclusion":"pass","unexpected":1}"#;
    let second = br#"{"conclusion":"pass","other":1}"#;
    assert_ne!(
        parse_delivery_v1(first).unwrap_err(),
        parse_delivery_v1(second).unwrap_err()
    );
}

#[test]
fn duplicate_key_pointer_escapes_keys_and_preserves_indices_without_values() {
    for (input, pointer) in [
        (
            r#"{"conclusion":"pass","conclusion":"fail"}"#,
            "/conclusion",
        ),
        (
            r#"{"fields":{"a~/":{"file":"bad","file":"good"}}}"#,
            "/fields/a~0~1/file",
        ),
        (r#"{"extra":[[{}, {"a~1":1,"a~1":2}]]}"#, "/extra/0/1/a~01"),
        (r#"{"":1,"":2}"#, "/"),
    ] {
        assert_eq!(
            parse_delivery_v1(input.as_bytes()),
            Err(DeliveryError::DuplicateKey {
                pointer: pointer.into()
            })
        );
    }
}

#[test]
fn unknown_member_pointer_identifies_nested_keys_without_values() {
    let valid = json!({"title":"x", "severity":"major", "found_stage":"test"});
    for (input, pointer) in [
        (json!({"conclusion":"pass", "task/~id":ID}), "/task~1~0id"),
        (
            json!({"conclusion":"pass", "fields":{"report/~":{"file":"a", "path":"x"}}}),
            "/fields/report~1~0/path",
        ),
        (
            json!({"conclusion":"pass", "fields":{"report":{"url":"https://example.org"}}}),
            "/fields/report/url",
        ),
        (
            json!({"conclusion":"fail", "reason":"x", "defects":[valid, {"title":"x", "severity":"major", "found_stage":"test", "parent_id":ID}]}),
            "/defects/1/parent_id",
        ),
        (
            json!({"conclusion":"fail", "reason":"x", "defects":[{"title":"x", "severity":"major", "found_stage":"test", "id":ID}]}),
            "/defects/0/id",
        ),
    ] {
        assert_eq!(
            parse(input),
            Err(DeliveryError::UnexpectedField {
                pointer: pointer.into()
            })
        );
    }
}

#[test]
fn requires_one_strict_utf8_json_object_with_a_byte_budget() {
    assert_eq!(parse_delivery_v1(&[0xff]), Err(DeliveryError::InvalidUtf8));
    for input in [
        "",
        "{",
        "{} {}",
        "{\"conclusion\":\"pass\",}",
        "//comment\n{}",
        "{\"n\":1e999}",
    ] {
        assert_eq!(
            parse_delivery_v1(input.as_bytes()),
            Err(DeliveryError::InvalidJson)
        );
    }
    for input in [json!(null), json!(["pass"]), json!("pass")] {
        assert_eq!(parse(input), Err(DeliveryError::ExpectedObject));
    }
    let mut bytes = serde_json::to_vec(&json!({"conclusion":"pass", "note":"备注"})).unwrap();
    bytes.resize(MAX_DELIVERY_BYTES, b' ');
    assert!(parse_delivery_v1(&bytes).is_ok());
    bytes.push(b' ');
    assert_eq!(parse_delivery_v1(&bytes), Err(DeliveryError::TooLarge));
}

#[test]
fn explicit_null_is_not_equivalent_to_absence() {
    for (key, error) in [
        ("fields", DeliveryError::InvalidFields),
        ("note", DeliveryError::InvalidNote),
        ("defects", DeliveryError::InvalidDefects),
        ("bug_ids", DeliveryError::InvalidBugIds),
    ] {
        let mut input = json!({"conclusion":"fail", "reason":"x"});
        input[key] = Value::Null;
        assert_eq!(parse(input), Err(error));
    }
}

#[test]
fn rejects_invalid_field_shapes_and_ambiguous_local_references() {
    for value in [
        json!(false),
        json!(null),
        json!(["a"]),
        json!({}),
        json!({"file":1}),
    ] {
        assert_eq!(
            parse(json!({"conclusion":"pass", "fields":{"result":value}})),
            Err(DeliveryError::InvalidField {
                field: "result".into()
            })
        );
    }
    for reference in [
        json!({"material_id":"m1"}),
        json!({"material_id":"m1", "file":"a"}),
    ] {
        assert_eq!(
            parse(json!({"conclusion":"pass", "fields":{"result":reference}})),
            Err(DeliveryError::UnexpectedField {
                pointer: "/fields/result/material_id".into()
            })
        );
    }
    for fields in [json!({" ":1}), json!([])] {
        assert_eq!(
            parse(json!({"conclusion":"pass", "fields":fields})),
            Err(DeliveryError::InvalidFields)
        );
    }
}

#[test]
fn file_is_a_single_portable_name_not_a_path_device_or_stream() {
    for name in [
        "",
        ".",
        "..",
        "../x",
        "..\\x",
        "x/y",
        "C:x",
        "C:\\x",
        "\\\\host\\x",
        "x:stream",
        "x\0y",
        "a?b",
        "x.",
        "x ",
        "CON",
        "con .txt",
        "Lpt1.csv",
        "COM²",
        "nUl.txt",
        "CONOUT$",
        "CLOCK$",
    ] {
        assert_eq!(
            parse(json!({"conclusion":"pass", "fields":{"result":{"file":name}}})),
            Err(DeliveryError::UnsafeFileName {
                field: "result".into()
            }),
            "{name:?}"
        );
    }
}

#[test]
fn local_files_are_bounded_without_counting_links() {
    let mut fields = json!({"link":"https://example.org/report.html"});
    for i in 0..MAX_LOCAL_ATTACHMENTS {
        fields[format!("report{i}")] = json!({"file":format!("{i}.html")});
    }
    assert!(parse(json!({"conclusion":"pass", "fields":fields})).is_ok());
    fields["extra"] = json!({"file":"extra"});
    assert_eq!(
        parse(json!({"conclusion":"pass", "fields":fields})),
        Err(DeliveryError::TooManyLocalAttachments)
    );
}

fn manifest(value: Value) -> Result<Manifest, DeliveryError> {
    parse_manifest_v1(&serde_json::to_vec(&value).unwrap())
}

/// A manifest lists standalone files beside its conclusion. They are plain names,
/// counted with the files the fields reference, and only a manifest carries them.
#[test]
fn manifest_files_are_portable_names_counted_with_field_files() {
    let files = json!([{"file":"report.html"}, {"file":"logs.txt"}]);
    let parsed = manifest(json!({"conclusion":"pass", "files":files})).unwrap();
    assert_eq!(parsed.files, ["report.html", "logs.txt"]);
    assert!(
        matches!(parsed.delivery, Delivery::Pass { fields, note } if fields.is_empty() && note.is_none())
    );
    let parsed = manifest(json!({
        "conclusion":"fail", "reason":"mismatch", "files":files,
        "fields":{"report":{"file":"report.html"}},
    }))
    .unwrap();
    assert_eq!(parsed.files, ["report.html", "logs.txt"]);
    assert_eq!(
        parsed.delivery,
        parse(json!({
            "conclusion":"fail", "reason":"mismatch", "fields":{"report":{"file":"report.html"}},
        }))
        .unwrap()
    );
    assert_eq!(
        manifest(json!({"conclusion":"pass", "files":[]}))
            .unwrap()
            .files,
        Vec::<String>::new()
    );
    // Outside a manifest the same member is unknown, whatever it holds.
    for value in [
        json!({"conclusion":"pass", "files":[]}),
        json!({"conclusion":"pass", "files":[{"file":"a"}]}),
        json!({"conclusion":"pass", "files":null}),
    ] {
        assert_eq!(
            parse(value.clone()),
            Err(DeliveryError::UnexpectedField {
                pointer: "/files".into()
            }),
            "{value}"
        );
    }
    // A block carries no completion output, a standalone list included.
    assert_eq!(
        manifest(json!({"conclusion":"blocked","category":"other","reason":"x","files":[]})),
        Err(DeliveryError::UnexpectedField {
            pointer: "/files".into()
        })
    );
    for (value, error) in [
        (
            json!({"conclusion":"pass", "files":{}}),
            DeliveryError::InvalidFiles,
        ),
        (
            json!({"conclusion":"pass", "files":"a"}),
            DeliveryError::InvalidFiles,
        ),
        (
            json!({"conclusion":"pass", "files":["a"]}),
            DeliveryError::InvalidFile { index: 0 },
        ),
        (
            json!({"conclusion":"pass", "files":[{}]}),
            DeliveryError::InvalidFile { index: 0 },
        ),
        (
            json!({"conclusion":"pass", "files":[{"file":1}]}),
            DeliveryError::InvalidFile { index: 0 },
        ),
        (
            json!({"conclusion":"pass", "files":[{"file":"ok"},{"file":"../x"}]}),
            DeliveryError::InvalidFile { index: 1 },
        ),
    ] {
        assert_eq!(manifest(value.clone()), Err(error), "{value}");
    }
    assert_eq!(
        manifest(json!({"conclusion":"pass", "files":[{"file":"a","path":"x"}]})),
        Err(DeliveryError::UnexpectedField {
            pointer: "/files/0/path".into()
        })
    );
    // One budget for both kinds of local file.
    let mut fields = json!({});
    for i in 0..MAX_LOCAL_ATTACHMENTS - 1 {
        fields[format!("report{i}")] = json!({"file":format!("{i}.html")});
    }
    let list = json!([{"file":"a"}, {"file":"b"}]);
    assert_eq!(
        manifest(json!({"conclusion":"pass", "fields":fields, "files":list})),
        Err(DeliveryError::TooManyLocalAttachments)
    );
    fields["last"] = json!({"file":"last.html"});
    assert_eq!(
        manifest(json!({"conclusion":"pass", "fields":fields, "files":[{"file":"a"}]})),
        Err(DeliveryError::TooManyLocalAttachments)
    );
    assert!(manifest(json!({"conclusion":"pass", "fields":fields})).is_ok());
    assert_eq!(
        parse_delivery_v1(br#"{"conclusion":"pass","files":[{"file":"a"},{"file":"a"}]}"#),
        Err(DeliveryError::UnexpectedField {
            pointer: "/files".into()
        })
    );
}

/// Only a node that takes a standalone file list may publish one; a manifest
/// without it is judged exactly like its conclusion alone.
#[test]
fn node_rules_refuse_a_file_list_on_a_node_without_one() {
    let empty: OutputSchema = serde_json::from_str("[]").unwrap();
    let with_list = parse_manifest_v1(br#"{"conclusion":"pass","files":[{"file":"a"}]}"#).unwrap();
    assert_eq!(
        NodeRules::default().validate_manifest(&empty, &with_list),
        Err(SchemaError::FilesNotAccepted)
    );
    let takes_files = NodeRules {
        attachment_list: true,
        ..NodeRules::default()
    };
    assert_eq!(takes_files.validate_manifest(&empty, &with_list), Ok(()));
    // Every other rule still applies to the conclusion of a manifest with files.
    assert_eq!(
        NodeRules::default().validate_manifest(
            &empty,
            &Manifest {
                files: Vec::new(),
                ..with_list.clone()
            }
        ),
        Ok(())
    );
    let bare = parse_manifest_v1(br#"{"conclusion":"pass"}"#).unwrap();
    assert_eq!(
        NodeRules {
            require_output: true,
            ..NodeRules::default()
        }
        .validate_manifest(&empty, &bare),
        Err(SchemaError::MissingNote)
    );
    let noted = parse_manifest_v1(br#"{"conclusion":"pass","note":"done"}"#).unwrap();
    assert_eq!(
        NodeRules::default().validate_manifest(&empty, &noted),
        Err(SchemaError::OutputNotAccepted)
    );
}

#[test]
fn defects_are_bounded_and_cannot_target_a_parent_or_existing_issue() {
    let defect = json!({"title":"x", "severity":"major", "found_stage":"test"});
    let mut defects = vec![defect.clone(); MAX_NEW_DEFECTS];
    assert!(parse(json!({"conclusion":"fail", "reason":"x", "defects":defects})).is_ok());
    defects.push(defect);
    assert_eq!(
        parse(json!({"conclusion":"fail", "reason":"x", "defects":defects})),
        Err(DeliveryError::TooManyDefects)
    );
    for invalid in [
        json!(["x", "major", "test"]),
        json!({"title":"x"}),
        json!({"title":" ", "severity":"major", "found_stage":"test"}),
        json!({"title":"x", "severity":"high", "found_stage":"test"}),
        json!({"title":"x", "severity":"major", "found_stage":"staging"}),
        json!({"title":"x", "severity":{"major":null}, "found_stage":"test"}),
        json!({"title":"x", "severity":"major", "found_stage":{"test":null}}),
    ] {
        assert_eq!(
            parse(json!({"conclusion":"fail", "reason":"x", "defects":[invalid]})),
            Err(DeliveryError::InvalidDefect { index: 0 })
        );
    }
}

#[test]
fn accepts_the_confirmed_defect_severities_and_stages() {
    let mut defects = Vec::new();
    for severity in ["blocker", "critical", "major", "minor", "trivial"] {
        for stage in ["dev", "test", "regression", "production"] {
            defects.push(json!({"title":"x", "severity":severity, "found_stage":stage}));
        }
    }
    assert!(parse(json!({"conclusion":"fail", "reason":"x", "defects":defects})).is_ok());
}

#[test]
fn existing_bug_references_require_distinct_non_nil_uuids() {
    for id in [json!(17), json!("name"), json!(Uuid::nil().to_string())] {
        assert_eq!(
            parse(json!({"conclusion":"fail", "reason":"x", "bug_ids":[ID, id]})),
            Err(DeliveryError::InvalidBugId { index: 1 })
        );
    }
    assert_eq!(
        parse(json!({"conclusion":"fail", "reason":"x", "bug_ids":[ID, ID.to_uppercase()]})),
        Err(DeliveryError::DuplicateBugId { index: 1 })
    );
}

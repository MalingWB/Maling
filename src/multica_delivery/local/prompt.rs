use std::path::Path;

use super::{
    DeliveryTurn, ReviewAttachment, StoreError, WorkflowFiles, files::MAX_ATTACHMENT_BYTES,
};
use crate::config::DesktopLanguage;
use crate::multica_delivery::{
    MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, MAX_NEW_DEFECTS, MAX_OUTPUT_CHARS, NodeRules,
};
use crate::prompts::{self, RUNTIME_REMOTE_TASK_DELIVERY, RUNTIME_REMOTE_TASK_SHARED_FILES};
use crate::provider::PromptHiddenSection;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeliveryPromptError {
    #[error("invalid_delivery_directory_encoding")]
    InvalidDirectory,
    #[error("invalid_delivery_schema_encoding")]
    InvalidSchemaEncoding,
    #[error("delivery_prompt_render_failed")]
    Render,
}

impl WorkflowFiles {
    pub(crate) fn system_section(
        &self,
        language: DesktopLanguage,
        inputs_dir: Option<&Path>,
    ) -> Result<PromptHiddenSection, StoreError> {
        self.check()?;
        let directory = self.output.files_path();
        let content = prompts::render(
            RUNTIME_REMOTE_TASK_SHARED_FILES.resolve(language),
            serde_json::json!({
                "shared_files": directory.to_str().ok_or(StoreError::Unavailable)?,
                "inputs_dir": inputs_dir
                    .map(|path| path.to_str().ok_or(StoreError::Unavailable))
                    .transpose()?,
                "max_attachments": MAX_LOCAL_ATTACHMENTS,
                "attachment_mib": MAX_ATTACHMENT_BYTES / (1024 * 1024),
            }),
        )
        .map_err(|_| StoreError::Unavailable)?;
        Ok(PromptHiddenSection {
            title: "Gold Band remote task shared files".into(),
            content,
        })
    }
}

impl DeliveryTurn {
    pub fn system_section(
        &self,
        language: DesktopLanguage,
        inputs_dir: Option<&Path>,
    ) -> Result<PromptHiddenSection, DeliveryPromptError> {
        render_section(
            RUNTIME_REMOTE_TASK_DELIVERY.resolve(language),
            self.path(),
            self.schema_json(),
            self.previous_attachments(),
            self.shared_files
                .as_ref()
                .map(|shared| shared.output.files_path())
                .as_deref(),
            &self.rules,
            self.schema.accepts_fields(&self.rules),
            inputs_dir,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn render_section(
    template: &str,
    directory: &Path,
    schema_json: &[u8],
    previous: &[ReviewAttachment],
    shared_files: Option<&Path>,
    rules: &NodeRules,
    accepts_fields: bool,
    inputs_dir: Option<&Path>,
) -> Result<PromptHiddenSection, DeliveryPromptError> {
    let shared_files = shared_files.map(text).transpose()?;
    let inputs_dir = inputs_dir.map(text).transpose()?;
    let delivery_dir = text(directory)?;
    // Only the last draft's bounded metadata, never paths or file contents.
    let previous_attachments = (!previous.is_empty()).then(|| {
        serde_json::Value::Array(
            previous
                .iter()
                .map(|file| {
                    serde_json::json!({
                        "field": file.field, "name": file.name, "bytes": file.bytes,
                    })
                })
                .collect(),
        )
        .to_string()
    });
    // The turn owns the validated JSON. Interpolate it once as data, never as template source.
    let schema_json =
        std::str::from_utf8(schema_json).map_err(|_| DeliveryPromptError::InvalidSchemaEncoding)?;
    let content = prompts::render(
        template,
        serde_json::json!({
            "delivery_dir": delivery_dir,
            "schema_json": schema_json,
            "previous_attachments": previous_attachments,
            "shared_files": shared_files,
            "result_kib": MAX_DELIVERY_BYTES / 1024,
            "max_defects": MAX_NEW_DEFECTS,
            "max_attachments": MAX_LOCAL_ATTACHMENTS,
            "attachment_mib": MAX_ATTACHMENT_BYTES / (1024 * 1024),
            "can_fail": rules.can_fail,
            "require_output": rules.require_output,
            "output_note": rules.output_note,
            "accepts_fields": accepts_fields,
            "accepts_files": rules.attachment_list,
            "inputs_dir": inputs_dir,
            "output_chars": MAX_OUTPUT_CHARS,
        }),
    )
    .map_err(|_| DeliveryPromptError::Render)?;
    Ok(PromptHiddenSection {
        title: "Gold Band remote task delivery".into(),
        content,
    })
}

/// A prompt shows a path as the platform wrote it, or not at all.
fn text(path: &Path) -> Result<&str, DeliveryPromptError> {
    path.to_str().ok_or(DeliveryPromptError::InvalidDirectory)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_templates_preserve_literal_claim_data_and_v1_limits() {
        let dir = r"C:\本轮交付\turn & 1";
        let schema =
            r#"[{"key":"report","name":"{{ delivery_dir }} <&>","type":"file","required":true}]"#;
        for template in [
            RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
            RUNTIME_REMOTE_TASK_DELIVERY.en,
        ] {
            let section = render_section(
                template,
                Path::new(dir),
                schema.as_bytes(),
                &[],
                None,
                &NodeRules::default(),
                true,
                None,
            )
            .unwrap();
            assert_eq!(section.content.matches(dir).count(), 1);
            assert_eq!(section.content.matches(schema).count(), 1);
            for marker in [
                "result.json",
                "changes-pending",
                "Git",
                "files/",
                "256 KiB",
                "100 MiB",
                " 20 ",
                " 10 ",
                "`pass`",
                "`fail`",
                "`blocked`",
                "`block_issue_id`",
                "`bug_ids`",
                "`defects`",
                "`description`",
                "blocker|critical|major|minor|trivial",
                "dev|test|regression|production",
            ] {
                assert!(section.content.contains(marker), "missing {marker}");
            }
            for excluded in ["material_id", "completion-output", "auth_token", "task_id"] {
                assert!(!section.content.contains(excluded), "unexpected {excluded}");
            }
        }
    }

    #[test]
    fn previous_slots_are_literal_data_and_offered_only_for_allowed_files() {
        let previous = [ReviewAttachment {
            field: "{{ delivery_dir }}".into(),
            name: "summary.md".into(),
            bytes: 42,
        }];
        for template in [
            RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
            RUNTIME_REMOTE_TASK_DELIVERY.en,
        ] {
            for (fields, files) in [(true, false), (false, true), (true, true), (false, false)] {
                let rules = NodeRules {
                    attachment_list: files,
                    ..Default::default()
                };
                let render = |attachments: &[ReviewAttachment]| {
                    render_section(
                        template,
                        Path::new("turn"),
                        b"[]",
                        attachments,
                        None,
                        &rules,
                        fields,
                        None,
                    )
                    .unwrap()
                    .content
                };
                let result = render(&previous);
                for token in [
                    r#"{"previous":""#,
                    r#""field":"{{ delivery_dir }}""#,
                    "summary.md",
                ] {
                    assert_eq!(result.contains(token), fields || files, "{result}");
                }
                assert!(!render(&[]).contains(r#"{"previous":""#));
            }
        }
    }

    #[test]
    fn workflow_templates_distinguish_the_turn_manifest_from_the_shared_files() {
        let turn = r"C:\private\turn-1";
        let shared = r"C:\private\turn-2\files";
        for template in [
            RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
            RUNTIME_REMOTE_TASK_DELIVERY.en,
        ] {
            let section = render_section(
                template,
                Path::new(turn),
                b"[]",
                &[],
                Some(Path::new(shared)),
                &NodeRules {
                    require_output: true,
                    attachment_list: true,
                    ..NodeRules::default()
                },
                false,
                None,
            )
            .unwrap();
            assert_eq!(section.content.matches(turn).count(), 1);
            assert_eq!(section.content.matches(shared).count(), 1);
            assert!(section.content.contains("`files`"));
            assert!(section.content.contains(r#"{"file":""#));
            assert!(!section.content.contains("[]"));
            assert!(!section.content.contains("files/"));
            assert!(!section.content.contains("material_id"));
        }
    }

    /// A node with a single round does not offer `fail`; a node that requires output says so.
    #[test]
    fn delivery_template_follows_the_node_rules() {
        let single = NodeRules {
            can_fail: false,
            require_output: true,
            ..NodeRules::default()
        };
        for (template, refusal, written, no_fields) in [
            (
                RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
                "不能提交 `fail`",
                "必须写非空 `note`",
                "不写 `fields`",
            ),
            (
                RUNTIME_REMOTE_TASK_DELIVERY.en,
                "does not accept `fail`",
                "must include a nonblank `note`",
                "omit `fields`",
            ),
        ] {
            let section = render_section(
                template,
                Path::new("turn"),
                b"[]",
                &[],
                None,
                &single,
                false,
                None,
            )
            .unwrap();
            assert!(!section.content.contains("- `fail`"), "{}", section.content);
            // A single-round prompt may mention fail only in the explicit prohibition.
            assert_eq!(section.content.matches("`fail`").count(), 1);
            for marker in [refusal, written, no_fields, "16000"] {
                assert!(section.content.contains(marker), "missing {marker}");
            }
            for excluded in ["[]", "`required`", "files/"] {
                assert!(!section.content.contains(excluded), "unexpected {excluded}");
            }
            for output_note in [true, false] {
                let section = render_section(
                    template,
                    Path::new("turn"),
                    br#"[{"key":"report","type":"file"}]"#,
                    &[],
                    None,
                    &NodeRules {
                        output_note,
                        ..Default::default()
                    },
                    true,
                    None,
                )
                .unwrap();
                let text = section.content;
                assert!(
                    text.contains("- `fail`") && !text.contains(refusal),
                    "{text}"
                );
                assert!(
                    !text.contains(written) && text.contains("`required`"),
                    "{text}"
                );
                assert_eq!(
                    text.contains("不写 `note`") || text.contains("omit `note`"),
                    !output_note
                );
                assert_eq!(
                    text.contains("补充说明") || text.contains("`note` is optional"),
                    output_note
                );
            }
        }
    }

    /// A node with neither field definitions nor a required written result takes a bare
    /// conclusion: the prompt withholds `note`, `fields` and every field rule with them.
    #[test]
    fn delivery_template_offers_no_output_to_a_node_that_takes_none() {
        for (template, bare, field_rules, definitions) in [
            (
                RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
                "只写 `conclusion`，本节点不接受产出，不写 `note` 和 `fields`。",
                "的 `fields` 是按下方",
                "领取时的字段定义",
            ),
            (
                RUNTIME_REMOTE_TASK_DELIVERY.en,
                "write `conclusion` alone: this node accepts no output, so write no `note` and no `fields`.",
                "`fields` is an object keyed by",
                "The field definitions from the claim",
            ),
        ] {
            let rules = NodeRules::default();
            for shared in [None, Some(Path::new("shared"))] {
                let section = render_section(
                    template,
                    Path::new("turn"),
                    b"[]",
                    &[],
                    shared,
                    &rules,
                    false,
                    None,
                )
                .unwrap();
                assert!(section.content.contains(bare), "{}", section.content);
                for withheld in [field_rules, definitions, "[]"] {
                    assert!(
                        !section.content.contains(withheld),
                        "unexpected {withheld:?}: {}",
                        section.content
                    );
                }
                // The general limits and the other conclusions are still stated.
                for kept in ["result.json", "`blocked`", "`block_issue_id`", "256 KiB"] {
                    assert!(section.content.contains(kept), "missing {kept}");
                }
                assert!(!section.content.contains("{{"), "{}", section.content);
            }
            // With output to take, the same template states the field rules and does
            // not mention withholding anything.
            let section = render_section(
                template,
                Path::new("turn"),
                b"[]",
                &[],
                None,
                &rules,
                true,
                None,
            )
            .unwrap();
            assert!(!section.content.contains(bare), "{}", section.content);
            for stated in [field_rules, definitions] {
                assert!(section.content.contains(stated), "missing {stated}");
            }
        }
    }

    /// The turn derives the flag from its own validated schema and rules.
    #[test]
    fn accepts_fields_follows_the_schema_and_the_written_result_requirement() {
        let empty = crate::multica_delivery::local::checked_schema(None).unwrap();
        let fields = crate::multica_delivery::local::checked_schema(Some(
            b"[{\"key\":\"x\",\"type\":\"text\"}]",
        ))
        .unwrap();
        let written = NodeRules {
            require_output: true,
            ..NodeRules::default()
        };
        assert!(!empty.accepts_fields(&NodeRules::default()));
        assert!(!empty.accepts_fields(&written));
        assert!(!fields.accepts_fields(&written));
        assert!(fields.accepts_fields(&NodeRules::default()));
    }

    #[test]
    fn delivery_template_falls_back_to_english_except_for_simplified_chinese() {
        let prompt = RUNTIME_REMOTE_TASK_DELIVERY;
        assert_eq!(prompt.resolve(DesktopLanguage::ZhCn), prompt.zh_cn);
        assert_ne!(prompt.zh_cn, prompt.en);
        for language in [
            DesktopLanguage::En,
            DesktopLanguage::ZhTw,
            DesktopLanguage::JaJp,
            DesktopLanguage::KoKr,
            DesktopLanguage::PtBr,
            DesktopLanguage::Es,
        ] {
            assert_eq!(prompt.resolve(language), prompt.en);
        }
    }

    #[test]
    fn delivery_prompt_rejects_missing_variables_and_invalid_encoding() {
        let dir = Path::new("turn");
        assert_eq!(
            render_section(
                "{{ unknown }}",
                dir,
                b"[]",
                &[],
                None,
                &NodeRules::default(),
                true,
                None,
            )
            .unwrap_err(),
            DeliveryPromptError::Render
        );
        // A context without the node's output flag is not a render of the template.
        let incomplete = serde_json::json!({
            "delivery_dir": "turn", "schema_json": "[]", "shared_files": null,
            "result_kib": 256, "max_defects": 20, "max_attachments": 10, "attachment_mib": 100,
            "can_fail": true, "require_output": false, "output_chars": 16000,
        });
        assert!(prompts::render(RUNTIME_REMOTE_TASK_DELIVERY.en, incomplete).is_err());
        assert_eq!(
            render_section(
                RUNTIME_REMOTE_TASK_DELIVERY.en,
                dir,
                &[0xff],
                &[],
                None,
                &NodeRules::default(),
                true,
                None,
            )
            .unwrap_err(),
            DeliveryPromptError::InvalidSchemaEncoding
        );
    }

    /// A node that takes a standalone file list is told how to write it, under the
    /// limits of its field files; any other node never hears of `files`. A node with
    /// neither fields nor a written result still delivers files: the list is offered
    /// alone and says where the local files go.
    #[test]
    fn delivery_template_offers_the_file_list_only_to_a_node_that_takes_one() {
        let takes_files = NodeRules {
            attachment_list: true,
            ..NodeRules::default()
        };
        for (template, offered, entry, plain, bare) in [
            (
                RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
                "可另写顶层 `files`，列出不经 `fields` 引用的本地文件",
                r#"每项 `{"file":"文件名"}`；`fields` 已引用的文件不必重复。"#,
                "本地附件放在交付目录的 `files/` 下。",
                "可附 `files`，不写 `note` 和 `fields`。",
            ),
            (
                RUNTIME_REMOTE_TASK_DELIVERY.en,
                "may also carry a top-level `files` array listing the local files no `fields` entry references",
                r#"each `{"file":"filename"}`; a file `fields` already references need not be listed again."#,
                "Place local attachments under `files/` in the delivery directory.",
                "you may include `files`, but omit `note` and `fields`.",
            ),
        ] {
            let selected = "仅 `fields` 明确引用和 `files` 列出的文件进入交付稿。";
            let selected_en =
                "Only files explicitly referenced by `fields` or listed in `files` are included.";
            for shared in [None, Some(Path::new("shared"))] {
                let section = render_section(
                    template,
                    Path::new("turn"),
                    b"[]",
                    &[],
                    shared,
                    &takes_files,
                    true,
                    None,
                )
                .unwrap();
                for marker in [
                    offered,
                    entry,
                    if template == RUNTIME_REMOTE_TASK_DELIVERY.zh_cn {
                        selected
                    } else {
                        selected_en
                    },
                    " 10 ",
                    "100 MiB",
                ] {
                    assert!(
                        section.content.contains(marker),
                        "missing {marker}: {}",
                        section.content
                    );
                }
                assert_eq!(section.content.contains(plain), shared.is_none());
                // Without the list every rule of the file fields is stated as before.
                let plain_rules = render_section(
                    template,
                    Path::new("turn"),
                    b"[]",
                    &[],
                    shared,
                    &NodeRules::default(),
                    true,
                    None,
                )
                .unwrap();
                assert!(
                    !plain_rules.content.contains("`files`"),
                    "{}",
                    plain_rules.content
                );
                assert_eq!(plain_rules.content.contains(plain), shared.is_none());
                for kept in [" 10 ", "100 MiB"] {
                    assert!(plain_rules.content.contains(kept), "missing {kept}");
                }
            }
            let alone = render_section(
                template,
                Path::new("turn"),
                b"[]",
                &[],
                None,
                &takes_files,
                false,
                None,
            )
            .unwrap();
            assert!(!alone.content.contains(offered) && !alone.content.contains(entry));
            for marker in [bare, plain, r#"{"file":""#, " 10 "] {
                assert!(
                    alone.content.contains(marker),
                    "missing {marker}: {}",
                    alone.content
                );
            }
            assert!(!alone.content.contains("{{"), "{}", alone.content);
        }
    }

    /// Both templates name the task's input directory when the execution has one,
    /// as read-only input from the upstream deliveries and the Issue; without one
    /// the directory is not mentioned at all.
    #[test]
    fn templates_name_the_input_directory_only_when_there_is_one() {
        let dir = r"C:\inputs & 1";
        for (template, mentioned, origin, untouched) in [
            (
                RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
                "本任务的输入文件目录（只读）",
                "上游交付与需求附件",
                "不要修改，也不要在其中写文件",
            ),
            (
                RUNTIME_REMOTE_TASK_DELIVERY.en,
                "Input files of this task (read-only)",
                "upstream deliveries",
                "do not modify them or write into this directory",
            ),
        ] {
            let render = |inputs_dir: Option<&Path>| {
                render_section(
                    template,
                    Path::new("turn"),
                    b"[]",
                    &[],
                    None,
                    &NodeRules::default(),
                    true,
                    inputs_dir,
                )
                .unwrap()
                .content
            };
            let with = render(Some(Path::new(dir)));
            assert_eq!(with.matches(dir).count(), 1, "{with}");
            for marker in [mentioned, origin, untouched] {
                assert!(with.contains(marker), "missing {marker}: {with}");
            }
            let without = render(None);
            for absent in [mentioned, origin, "inputs"] {
                assert!(!without.contains(absent), "unexpected {absent}: {without}");
            }
        }
        for (template, mentioned) in [
            (
                RUNTIME_REMOTE_TASK_SHARED_FILES.zh_cn,
                "本任务的输入文件目录（只读）",
            ),
            (
                RUNTIME_REMOTE_TASK_SHARED_FILES.en,
                "Input files of this task (read-only)",
            ),
        ] {
            let render = |inputs_dir: Option<&str>| {
                prompts::render(
                    template,
                    serde_json::json!({
                        "shared_files": "shared", "inputs_dir": inputs_dir,
                        "max_attachments": 10, "attachment_mib": 100,
                    }),
                )
                .unwrap()
            };
            let with = render(Some(dir));
            assert_eq!(with.matches(dir).count(), 1, "{with}");
            assert!(with.contains(mentioned), "{with}");
            assert!(with.contains("shared"));
            let without = render(None);
            assert!(!without.contains(mentioned), "{without}");
        }
    }
}

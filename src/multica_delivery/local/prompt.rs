use std::path::Path;

use super::{DeliveryTurn, StoreError, WorkflowFiles, files::MAX_ATTACHMENT_BYTES};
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
    ) -> Result<PromptHiddenSection, StoreError> {
        self.check()?;
        let directory = self.output.files_path();
        let content = prompts::render(
            RUNTIME_REMOTE_TASK_SHARED_FILES.resolve(language),
            serde_json::json!({
                "shared_files": directory.to_str().ok_or(StoreError::Unavailable)?,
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
    ) -> Result<PromptHiddenSection, DeliveryPromptError> {
        render_section(
            RUNTIME_REMOTE_TASK_DELIVERY.resolve(language),
            self.path(),
            self.schema_json(),
            self.shared_files
                .as_ref()
                .map(|shared| shared.output.files_path())
                .as_deref(),
            &self.rules,
        )
    }
}

fn render_section(
    template: &str,
    directory: &Path,
    schema_json: &[u8],
    shared_files: Option<&Path>,
    rules: &NodeRules,
) -> Result<PromptHiddenSection, DeliveryPromptError> {
    let shared_files = shared_files
        .map(|path| path.to_str().ok_or(DeliveryPromptError::InvalidDirectory))
        .transpose()?;
    let delivery_dir = directory
        .to_str()
        .ok_or(DeliveryPromptError::InvalidDirectory)?;
    // The turn owns the validated JSON. Interpolate it once as data, never as template source.
    let schema_json =
        std::str::from_utf8(schema_json).map_err(|_| DeliveryPromptError::InvalidSchemaEncoding)?;
    let content = prompts::render(
        template,
        serde_json::json!({
            "delivery_dir": delivery_dir,
            "schema_json": schema_json,
            "shared_files": shared_files,
            "result_kib": MAX_DELIVERY_BYTES / 1024,
            "max_defects": MAX_NEW_DEFECTS,
            "max_attachments": MAX_LOCAL_ATTACHMENTS,
            "attachment_mib": MAX_ATTACHMENT_BYTES / (1024 * 1024),
            "can_fail": rules.can_fail,
            "require_output": rules.require_output,
            "output_chars": MAX_OUTPUT_CHARS,
        }),
    )
    .map_err(|_| DeliveryPromptError::Render)?;
    Ok(PromptHiddenSection {
        title: "Gold Band remote task delivery".into(),
        content,
    })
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
                None,
                &NodeRules::default(),
            )
            .unwrap();
            assert_eq!(section.content.matches(dir).count(), 1);
            assert_eq!(section.content.matches(schema).count(), 1);
            for marker in [
                "result.json",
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
    fn workflow_templates_distinguish_the_turn_manifest_from_the_shared_files() {
        let turn = r"C:private	urn-1";
        let shared = r"C:private	urn-2iles";
        for template in [
            RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
            RUNTIME_REMOTE_TASK_DELIVERY.en,
        ] {
            let section = render_section(
                template,
                Path::new(turn),
                b"[]",
                Some(Path::new(shared)),
                &NodeRules::default(),
            )
            .unwrap();
            assert_eq!(section.content.matches(turn).count(), 1);
            assert_eq!(section.content.matches(shared).count(), 1);
            assert!(section.content.contains(r#"{"file":"report.html"}"#));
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
        };
        for (template, refusal, written) in [
            (
                RUNTIME_REMOTE_TASK_DELIVERY.zh_cn,
                "不能提交 `fail`",
                "必须写非空 `note`",
            ),
            (
                RUNTIME_REMOTE_TASK_DELIVERY.en,
                "does not accept `fail`",
                "must include a nonblank `note`",
            ),
        ] {
            let section =
                render_section(template, Path::new("turn"), b"[]", None, &single).unwrap();
            assert!(!section.content.contains("- `fail`"), "{}", section.content);
            // A single-round prompt may mention fail only in the explicit prohibition.
            assert_eq!(section.content.matches("`fail`").count(), 1);
            for marker in [refusal, written, "16000"] {
                assert!(section.content.contains(marker), "missing {marker}");
            }
            let open = NodeRules::default();
            let section = render_section(template, Path::new("turn"), b"[]", None, &open).unwrap();
            assert!(section.content.contains("- `fail`"), "{}", section.content);
            assert!(!section.content.contains(refusal), "{}", section.content);
            assert!(!section.content.contains(written), "{}", section.content);
        }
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
            render_section("{{ unknown }}", dir, b"[]", None, &NodeRules::default()).unwrap_err(),
            DeliveryPromptError::Render
        );
        assert_eq!(
            render_section(
                RUNTIME_REMOTE_TASK_DELIVERY.en,
                dir,
                &[0xff],
                None,
                &NodeRules::default(),
            )
            .unwrap_err(),
            DeliveryPromptError::InvalidSchemaEncoding
        );
    }
}

use std::path::Path;

use super::{DeliveryTurn, files::MAX_ATTACHMENT_BYTES};
use crate::config::DesktopLanguage;
use crate::multica_delivery::{MAX_DELIVERY_BYTES, MAX_LOCAL_ATTACHMENTS, MAX_NEW_DEFECTS};
use crate::prompts::{self, RUNTIME_REMOTE_TASK_DELIVERY};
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

impl DeliveryTurn {
    pub fn system_section(
        &self,
        language: DesktopLanguage,
    ) -> Result<PromptHiddenSection, DeliveryPromptError> {
        render_section(
            RUNTIME_REMOTE_TASK_DELIVERY.resolve(language),
            self.path(),
            self.schema_json(),
        )
    }
}

fn render_section(
    template: &str,
    directory: &Path,
    schema_json: &[u8],
) -> Result<PromptHiddenSection, DeliveryPromptError> {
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
            "result_kib": MAX_DELIVERY_BYTES / 1024,
            "max_defects": MAX_NEW_DEFECTS,
            "max_attachments": MAX_LOCAL_ATTACHMENTS,
            "attachment_mib": MAX_ATTACHMENT_BYTES / (1024 * 1024),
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
            let section = render_section(template, Path::new(dir), schema.as_bytes()).unwrap();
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
            render_section("{{ unknown }}", dir, b"[]").unwrap_err(),
            DeliveryPromptError::Render
        );
        assert_eq!(
            render_section(RUNTIME_REMOTE_TASK_DELIVERY.en, dir, &[0xff]).unwrap_err(),
            DeliveryPromptError::InvalidSchemaEncoding
        );
    }
}

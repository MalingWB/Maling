//! multica 工作流共享交换（daemon 通道 B 工单；格式转换单一真源，见
//! `.claude/design/multica-workflow-management/码灵对接说明(1).md` §5）。
//!
//! 与角色共享（`profiles::MulticaRoleExchange`）同通道不同资产：multica 只中转**编排模板**，
//! 执行留在码灵。wire envelope：`{id, name, isBuiltIn, workflow, roles}`——模板字段与本地
//! `WorkflowTemplate` camelCase 序列化天然对齐，`workflow` 即 `WorkflowDsl` 原生 wire 形态
//! （节点 `type` tag、边 `$end`/`$new-round` 伪节点、`on` kebab 值两端一致）。
//!
//! **modelBindings 永不共享**（ADR-0008 D3：per-device 计算配置属设备私有）：envelope 结构上
//! 没有该字段——剥离由构造保证，序列化不可能带出（multica 发布校验 `MODEL_BINDINGS_PRESENT`
//! 双保险的另一侧）。下载侧同理：payload 恒不带绑定，落库为空绑定，首次打开由客户端提示重绑。

use std::collections::BTreeSet;
use std::io;

use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Serialize};

use super::profiles::{MulticaRoleExchange, profile_to_multica_exchange, visit_bundle_roles};
use super::{App, WorkflowDsl, WorkflowTemplate};
use crate::dsl::NodeDsl;

/// multica 工作流共享的交换文档载荷（export 工单回传 body 的 `payload`；push-install 详情
/// payload 同形）。wire 字段名即字段名：`isBuiltIn` camelCase（§4.2 示例），与角色交换的
/// snake `is_builtin` 不同——两类 envelope 各自跟随 multica 侧定稿形状，不强求统一。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MulticaWorkflowExchange {
    /// 模板 id（asset key：list 摘要 key = export asset_key = 安装去重锚点，单一 key 空间）。
    pub id: String,
    /// 显示名（安装落库名；builtin 副本规则触发改名时以实际落库名回报）。
    pub name: String,
    /// 内置标记（multica 目录徽标，非门槛；安装侧 builtin id 构成「物化用户副本」语义的一部分）。
    #[serde(default)]
    pub is_built_in: bool,
    /// 编排正文（节点/边/控制；不含任何设备私有配置——见模块注释 modelBindings 规则）。
    pub workflow: WorkflowDsl,
    /// Referenced custom role definitions, keyed by their original profile IDs.
    #[serde(default)]
    pub roles: Vec<MulticaRoleExchange>,
}

impl MulticaWorkflowExchange {
    /// UTF-8 JSON payload (excluding the surrounding runtime-assets work order).
    pub const MAX_WIRE_BYTES: usize = 8 * 1024 * 1024;
    const MAX_ROLES: usize = 128;
    const MAX_ROLE_CONTENT_BYTES: usize = 1024 * 1024;

    fn new(template: WorkflowTemplate, roles: Vec<MulticaRoleExchange>) -> Self {
        Self {
            id: template.id,
            name: template.name,
            is_built_in: template.is_built_in,
            workflow: template.workflow,
            roles,
        }
    }

    pub(super) fn validate_bundle_limits(&self) -> Result<()> {
        // The current exchange cannot carry immutable resources or negotiate dependency support.
        ensure!(
            !self
                .workflow
                .nodes
                .iter()
                .any(|node| matches!(node, NodeDsl::Worker(w) if !w.dependencies.is_empty())),
            crate::workflow_dependency::DependencyError::ShareUnsupported
        );
        ensure!(
            self.roles.len() <= Self::MAX_ROLES,
            "workflow role count exceeds limit"
        );
        ensure!(
            self.roles
                .iter()
                .all(|role| role.content.len() <= Self::MAX_ROLE_CONTENT_BYTES),
            "workflow role content exceeds limit"
        );
        // Count escaped JSON bytes without buffering a second copy. Stop on overflow.
        struct Budget(usize);
        impl io::Write for Budget {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0 = self
                    .0
                    .checked_sub(bytes.len())
                    .ok_or_else(|| io::Error::other("workflow payload exceeds wire limit"))?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        serde_json::to_writer(Budget(Self::MAX_WIRE_BYTES), self)?;
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
#[error("multica.workflow.role-missing: node={node_id}, role={role_id}")]
pub(super) struct MissingWorkflowRole {
    pub(super) node_id: String,
    pub(super) role_id: String,
}

pub(super) fn workflow_role_refs(workflow: &WorkflowDsl) -> impl Iterator<Item = (&str, &str)> {
    workflow.nodes.iter().flat_map(|node| {
        let ids: &[String] = match node {
            NodeDsl::Worker(worker) => worker.profile.as_slice(),
            NodeDsl::AiDynamic(dynamic) => &dynamic.allowed_profiles,
            NodeDsl::ParallelGroup(_) => &[],
        };
        ids.iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(move |id| (node.id(), id))
    })
}

pub(super) fn workflow_role_ids(workflow: &WorkflowDsl) -> BTreeSet<String> {
    workflow_role_refs(workflow)
        .map(|(_, id)| id.to_owned())
        .collect()
}

impl App {
    pub fn export_workflow_template_for_multica(
        &self,
        key: &str,
    ) -> Result<MulticaWorkflowExchange> {
        // Use the authoring projection, never the executable snapshot with machine bindings.
        let template = self
            .prepared_workflow_templates()?
            .templates
            .into_iter()
            .find(|template| template.id == key)
            .ok_or_else(|| anyhow!("workflow template `{key}` not found"))?;
        let ids = workflow_role_refs(&template.workflow)
            .map(|(_, id)| id)
            .collect();
        let mut resolved = BTreeSet::new();
        let mut roles = Vec::new();
        let mut content_bytes = 0;
        visit_bundle_roles(&self.paths, &ids, self.config.desktop_language, |profile| {
            resolved.insert(profile.id.clone());
            if profile.is_built_in {
                return Ok(());
            }
            ensure!(
                roles.len() < MulticaWorkflowExchange::MAX_ROLES,
                "workflow role count exceeds limit"
            );
            ensure!(
                profile.content.len() <= MulticaWorkflowExchange::MAX_ROLE_CONTENT_BYTES,
                "workflow role content exceeds limit"
            );
            let role = profile_to_multica_exchange(&profile);
            content_bytes += role.content.len();
            ensure!(
                content_bytes <= MulticaWorkflowExchange::MAX_WIRE_BYTES,
                "workflow payload exceeds wire limit"
            );
            roles.push(role);
            Ok(())
        })?;
        if let Some((node, id)) =
            workflow_role_refs(&template.workflow).find(|(_, id)| !resolved.contains(*id))
        {
            return Err(MissingWorkflowRole {
                node_id: node.into(),
                role_id: id.into(),
            }
            .into());
        }
        roles.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        let exchange = MulticaWorkflowExchange::new(template, roles);
        exchange.validate_bundle_limits()?;
        Ok(exchange)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{END_NODE, EdgeDsl, EdgeOutcome, NodeDsl, PromptEnvelopeMode, WorkerNode};
    use serde_json::json;

    fn sample_workflow() -> WorkflowDsl {
        WorkflowDsl {
            version: "0.1".to_string(),
            id: "workflow-abc".to_string(),
            entry: "dev".to_string(),
            control: Default::default(),
            nodes: vec![NodeDsl::Worker(WorkerNode {
                dependencies: Vec::new(),
                id: "dev".to_string(),
                execution_slot_id: None,
                provider: Some("claude-acp".to_string()),
                model: None,
                profile: Some("pf-builtin-dev".to_string()),
                goal: Some("实现需求".to_string()),
                output: None,
                success_condition: None,
                permission_mode: None,
                auto_accept: false,
                config_options: Default::default(),
                manual_check: None,
                prompt_envelope: PromptEnvelopeMode::default(),
            })],
            edges: vec![EdgeDsl {
                from: "dev".to_string(),
                to: END_NODE.to_string(),
                on: EdgeOutcome::Success,
                session: None,
                new_round_entry: None,
            }],
        }
    }

    fn sample_template() -> WorkflowTemplate {
        WorkflowTemplate {
            id: "my-pipeline".to_string(),
            name: "我的流水线".to_string(),
            is_built_in: false,
            source: None,
            optional_entry_stage: None,
            workflow: sample_workflow(),
            model_bindings: Default::default(),
            created_at: "1790000000Z".to_string(),
            updated_at: "1790000000Z".to_string(),
        }
    }

    #[test]
    fn exchange_serializes_canonical_envelope_without_model_bindings() {
        // wire 形态：isBuiltIn camelCase、workflow 原生 DSL 形态、roles 恒为数组；
        // 永不携带 modelBindings / optionalEntryStage / 时间戳（§4.5/§5.2 剥离规则）。
        let exchange = MulticaWorkflowExchange::new(sample_template(), vec![]);
        let json = serde_json::to_value(&exchange).unwrap();
        assert_eq!(json["id"], "my-pipeline");
        assert_eq!(json["name"], "我的流水线");
        assert_eq!(json["isBuiltIn"], false);
        assert_eq!(json["roles"], json!([]));
        assert_eq!(json["workflow"]["entry"], "dev");
        assert_eq!(json["workflow"]["nodes"][0]["type"], "worker");
        assert_eq!(json["workflow"]["nodes"][0]["profile"], "pf-builtin-dev");
        assert_eq!(json["workflow"]["edges"][0]["to"], "$end");
        assert_eq!(json["workflow"]["edges"][0]["on"], "success");
        assert!(json.get("modelBindings").is_none());
        assert!(json.get("optionalEntryStage").is_none());
        assert!(json.get("createdAt").is_none());
        assert!(json.get("updatedAt").is_none());
    }

    #[test]
    fn exchange_round_trips_through_wire_bytes() {
        // 外来 envelope（multica 推送安装 payload）→ 本地 exchange 反序列化（未知键如
        // optionalEntryStage 宽容忽略）；旧包缺少 roles 时解码为空。
        let wire = json!({
            "id": "shared-pipeline",
            "name": "共享流水线",
            "isBuiltIn": true,
            "optionalEntryStage": { "nodeId": "dev", "labelKey": "k", "defaultEnabled": true },
            "workflow": {
                "version": "0.1",
                "id": "task-workflow",
                "entry": "dev",
                "control": { "max_attempts": 10, "max_rounds": 3 },
                "nodes": [
                    { "type": "worker", "id": "dev", "executionSlotId": "slot-1",
                      "provider": null, "profile": "pf-builtin-dev", "goal": "实现",
                      "output": null, "success_condition": null, "manual_check": null,
                      "prompt_envelope": "runtime-managed" }
                ],
                "edges": [ { "from": "dev", "to": "$end", "on": "success" } ]
            }
        });
        let exchange: MulticaWorkflowExchange = serde_json::from_value(wire).unwrap();
        assert_eq!(exchange.id, "shared-pipeline");
        assert!(exchange.roles.is_empty());
        assert!(exchange.is_built_in);
        assert_eq!(exchange.workflow.nodes.len(), 1);
        assert_eq!(exchange.workflow.control.max_attempts, Some(10));
        let back = serde_json::to_value(&exchange).unwrap();
        assert_eq!(back["id"], "shared-pipeline");
        assert_eq!(back["isBuiltIn"], true);
        assert_eq!(back["workflow"]["control"]["max_attempts"], 10);
        // wire 键名锁定（本地 WorkflowDsl 序列化漂移时此处先红）：envelope camelCase、
        // DSL 正文混合命名（executionSlotId 显式 camel，其余 Rust 原名）与 multica §5.1 一致。
        assert!(
            back["workflow"]["nodes"][0]
                .get("success_condition")
                .is_some()
        );
        assert!(
            back["workflow"]["nodes"][0]
                .get("prompt_envelope")
                .is_some()
        );
        assert!(
            back["workflow"]["nodes"][0]
                .get("executionSlotId")
                .is_some()
        );
    }

    #[test]
    fn bundled_role_survives_workflow_wire_roundtrip() {
        let mut wire =
            serde_json::to_value(MulticaWorkflowExchange::new(sample_template(), vec![])).unwrap();
        wire["roles"] = json!([{ "name": "pf-owned", "description": "review", "content": "role body", "is_builtin": false }]);
        let exchange: MulticaWorkflowExchange = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(exchange).unwrap()["roles"],
            wire["roles"]
        );
    }

    #[test]
    fn export_collects_only_referenced_custom_profiles_and_reports_missing_node() {
        use crate::app::ProfileInput;
        let root = tempfile::tempdir().unwrap();
        let app = App::new(camino::Utf8PathBuf::from_path_buf(root.path().to_owned()).unwrap());
        let create = |name: &str| {
            app.create_profile(ProfileInput {
                name: name.into(),
                summary: name.into(),
                content: format!("body of {name}"),
                dynamic_template: false,
            })
            .unwrap()
        };
        let worker = create("worker");
        let planner = create("planner");
        let _unused = create("not bundled");
        let mut template = sample_template();
        let NodeDsl::Worker(node) = &mut template.workflow.nodes[0] else {
            unreachable!()
        };
        node.profile = Some(worker.id.clone());
        template.workflow.nodes.push(serde_json::from_value(json!({"type": "ai-dynamic", "id": "plan", "provider": "agent", "allowedProfiles": [worker.id, planner.id, planner.id, "pf-builtin-dev"]})).unwrap());
        let mut store = app.workflow_templates().unwrap();
        store.templates.push(template);
        app.save_workflow_template_store(&mut store).unwrap();
        let exchange = app
            .export_workflow_template_for_multica("my-pipeline")
            .unwrap();
        let expected = BTreeSet::from([worker.id.clone(), planner.id.clone()]);
        assert_eq!(
            exchange.roles.iter().map(|r| &r.name).collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
        assert!(
            exchange
                .roles
                .contains(&profile_to_multica_exchange(&planner))
        );
        let wire = serde_json::to_value(exchange).unwrap();
        assert!(wire.get("modelBindings").is_none());
        assert!(wire["workflow"]["nodes"][0]["provider"].is_null());
        std::fs::remove_file(&planner.path).unwrap();
        let error = app
            .export_workflow_template_for_multica("my-pipeline")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("node=plan") && error.contains(&planner.id),
            "{error}"
        );
    }

    #[test]
    fn multica_review_null_slug_survives_three_hosts() {
        let roots = [(); 3].map(|_| tempfile::tempdir().unwrap());
        let hosts = roots
            .each_ref()
            .map(|root| App::new(camino::Utf8PathBuf::from_path_buf(root.path().into()).unwrap()));
        let mut template = sample_template();
        let NodeDsl::Worker(worker) = &mut template.workflow.nodes[0] else {
            unreachable!()
        };
        worker.profile = Some("null".into());
        let mut exchange = MulticaWorkflowExchange::new(
            template,
            vec![MulticaRoleExchange {
                name: "null".into(),
                description: "s".into(),
                content: "---\nname: 'null'\nid: 'null'\ntitle: Role\n---\nbody".into(),
                is_builtin: false,
            }],
        );
        for host in &hosts {
            host.install_workflow_bundle_from_multica(&exchange)
                .unwrap();
            assert_eq!(host.profile_show("null").unwrap().content, "body");
            exchange = host
                .export_workflow_template_for_multica("my-pipeline")
                .unwrap();
        }
    }

    #[test]
    fn bundle_limits_count_wire_escaping_and_accept_exact_limits() {
        let role = MulticaRoleExchange {
            name: "role".into(),
            description: String::new(),
            content: String::new(),
            is_builtin: false,
        };
        let mut exchange = MulticaWorkflowExchange::new(
            sample_template(),
            vec![role.clone(); MulticaWorkflowExchange::MAX_ROLES],
        );
        exchange.validate_bundle_limits().unwrap();
        exchange.roles.push(role);
        assert!(exchange.validate_bundle_limits().is_err());
        exchange.roles.truncate(1);
        exchange.roles[0].content = "x".repeat(MulticaWorkflowExchange::MAX_ROLE_CONTENT_BYTES);
        exchange.validate_bundle_limits().unwrap();
        exchange.roles[0].content.push('x');
        assert!(exchange.validate_bundle_limits().is_err());
        exchange.roles[0].content = "\n引号\"".into();
        let padding =
            MulticaWorkflowExchange::MAX_WIRE_BYTES - serde_json::to_vec(&exchange).unwrap().len();
        exchange.name.push_str(&"x".repeat(padding));
        exchange.validate_bundle_limits().unwrap();
        exchange.name.push('x');
        assert!(exchange.validate_bundle_limits().is_err());
    }

    #[test]
    fn exchange_rejects_payload_missing_workflow_body() {
        // 结构非法（缺 workflow 正文）：反序列化失败 → 工单按 failed 上报，不落半成品。
        let result: Result<MulticaWorkflowExchange, _> =
            serde_json::from_value(json!({ "id": "x", "name": "n", "isBuiltIn": false }));
        assert!(result.is_err());
    }
}

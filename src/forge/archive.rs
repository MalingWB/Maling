//! task 级 Spec 存档：`<task_dir>/forge/spec.json`（方案 §6 D2）。
//!
//! Spec 是 Forge 会话的唯一对话事实源（§3.1），每轮 Spec 变更后原子写
//! 入 task 目录；会话重开时从此处恢复中断前的图状态。存档是 task 的
//! authoring 辅助事实，task 删除时随目录一起清理，无独立生命周期。

use crate::forge::spec::{ForgeError, ForgeSpec};
use crate::forge::{FORGE_DIR_NAME, SPEC_ARCHIVE_FILE};
use camino::Utf8Path;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum TemplateBinding {
    Bound {
        /// Server-only receipts for the role fields Forge can edit. An old archive
        /// without a receipt cannot acquire one from a submitted or current role.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        editable_roles: BTreeMap<String, RoleBaseline>,
        template_id: String,
        instance_id: String,
        /// Worker identities of the bound definition, not the editable draft. A later
        /// turn cannot resurrect a removed worker by spelling its old ID explicitly.
        #[serde(default)]
        bound_stage_ids: Option<BTreeSet<String>>,
        /// Missing in older instance-only checkpoints: readable, but copy-only.
        #[serde(default)]
        authoring_etag: Option<String>,
    },
    /// A pre-checkpoint archive has no proof of the original installed instance.
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct RoleBaseline {
    pub name: String,
    pub charter_digest: String,
}

impl RoleBaseline {
    pub fn new(name: &str, charter: &str) -> Self {
        Self {
            name: name.into(),
            charter_digest: blake3::hash(charter.as_bytes()).to_hex().to_string(),
        }
    }
}

impl TemplateBinding {
    pub fn with_editable_roles(mut self, roles: BTreeMap<String, RoleBaseline>) -> Self {
        if let Self::Bound { editable_roles, .. } = &mut self {
            *editable_roles = roles;
        }
        self
    }

    pub fn editable_role(&self, id: &str) -> Option<&RoleBaseline> {
        match self {
            Self::Bound { editable_roles, .. } => editable_roles.get(id),
            Self::Unverified => None,
        }
    }
}

impl From<&crate::app::WorkflowTemplate> for TemplateBinding {
    fn from(template: &crate::app::WorkflowTemplate) -> Self {
        Self::Bound {
            editable_roles: BTreeMap::new(),
            template_id: template.id.clone(),
            instance_id: template.workflow.id.clone(),
            bound_stage_ids: Some(template_worker_ids(template)),
            authoring_etag: Some(authoring_etag(template)),
        }
    }
}

pub(crate) fn template_worker_ids(template: &crate::app::WorkflowTemplate) -> BTreeSet<String> {
    template
        .workflow
        .nodes
        .iter()
        .filter_map(|node| match node {
            crate::dsl::NodeDsl::Worker(worker) => Some(worker.id.clone()),
            _ => None,
        })
        .collect()
}

/// Template fields that `project::write_back` can replace. Bind to the actual source or
/// committed template, never to a submitted spec. Retained workers inherit live execution
/// settings; deliberately deleting a stage also deletes its slot. Registry metadata and
/// workflow-wide execution limits are not Forge authoring fields.
pub(crate) fn authoring_etag(template: &crate::app::WorkflowTemplate) -> String {
    use crate::domain::SessionMode;
    use crate::dsl::{EdgeOutcome, NodeDsl};
    use serde_json::json;

    let workflow = &template.workflow;
    let nodes: BTreeMap<_, _> = workflow
        .nodes
        .iter()
        .map(|node| {
            let owned = match node {
                NodeDsl::Worker(w) => json!([
                    "worker",
                    w.profile,
                    w.goal,
                    w.output,
                    w.success_condition,
                    w.manual_check.unwrap_or(false)
                ]),
                // Group membership, branch order and maxParallel are all authoring-owned.
                other => json!(other),
            };
            (node.id(), owned)
        })
        .collect();
    let mut edges: Vec<_> = workflow
        .edges
        .iter()
        .map(|edge| {
            let failure = edge.on == EdgeOutcome::Failure;
            // A surviving success edge inherits the editor's session policy; the Spec controls
            // failure jumps. An implicit new session and an explicit new session are equivalent.
            (
                &edge.from,
                failure,
                &edge.to,
                failure && edge.session == Some(SessionMode::Continue),
                &edge.new_round_entry,
            )
        })
        .collect();
    edges.sort_unstable();
    let mut owned = json!([template.name, workflow.entry, nodes, edges]);
    owned.sort_all_objects(); // Including arbitrary JSON schemas inside output contracts.
    let bytes = serde_json::to_vec(&owned).expect("JSON value is serializable");
    blake3::hash(&bytes).to_hex().to_string()
}

/// A checkpoint is one atomic replacement: spec, revision, role backfill and targets agree.
/// Targets are private authoring authority, never accepted from an IPC spec.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct ForgeDraft {
    #[serde(flatten)]
    pub spec: ForgeSpec,
    pub targets: BTreeMap<String, TemplateBinding>,
    /// Locators of turns whose delta was successfully applied (see
    /// [`crate::app::forge_service`]). A redelivered terminal hits this set and
    /// replays the recorded outcome instead of merging the same delta twice.
    /// Only applied turns are recorded; no-fence and failed turns change no
    /// state and store nothing. One fixed-size locator key per turn, scoped to
    /// this task's archive; never reply bodies or callbacks.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub settled_turns: BTreeSet<String>,
}

pub fn spec_archive_path(task_dir: &Utf8Path) -> camino::Utf8PathBuf {
    task_dir.join(FORGE_DIR_NAME).join(SPEC_ARCHIVE_FILE)
}

pub(crate) fn load_draft(task_dir: &Utf8Path) -> Result<Option<ForgeDraft>, ForgeError> {
    let path = spec_archive_path(task_dir);
    match std::fs::read(path.as_std_path()) {
        Ok(data) => {
            #[derive(serde::Deserialize)]
            struct StoredDraft {
                #[serde(flatten)]
                spec: ForgeSpec,
                targets: Option<BTreeMap<String, TemplateBinding>>,
                #[serde(default)]
                settled_turns: BTreeSet<String>,
            }
            let StoredDraft {
                mut spec,
                targets,
                settled_turns,
            } = serde_json::from_slice(&data)?;
            let targets = match targets {
                Some(targets) => targets,
                None => {
                    // A legacy workflow has no canonical ID. Its full-record fingerprint is
                    // used only to select that exact recovery source, never a library object.
                    // Refuse ambiguous duplicate records rather than assigning by position.
                    let mut targets = BTreeMap::new();
                    for workflow in &mut spec.workflows {
                        let digest = blake3::hash(&serde_json::to_vec(workflow)?);
                        let key = format!("recovered-{digest}");
                        if targets.contains_key(&key) {
                            return Err(ForgeError::InvalidSpec {
                                detail: "ambiguous legacy workflow records".into(),
                            });
                        }
                        workflow.id = key.clone();
                        for stage in &mut workflow.stages {
                            stage.profile_id = None;
                        }
                        targets.insert(key, TemplateBinding::Unverified);
                    }
                    targets
                }
            };
            Ok(Some(ForgeDraft {
                spec,
                targets,
                settled_turns,
            }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(ForgeError::InvalidSpec {
            detail: e.to_string(),
        }),
    }
}

pub(crate) fn checkpoint(task_dir: &Utf8Path, draft: &mut ForgeDraft) -> Result<(), ForgeError> {
    checkpoint_checked(task_dir, draft, |_| Ok(()))
}

pub(crate) fn checkpoint_checked(
    task_dir: &Utf8Path,
    draft: &mut ForgeDraft,
    validate: impl FnOnce(&ForgeSpec) -> Result<(), ForgeError>,
) -> Result<(), ForgeError> {
    for workflow in &draft.spec.workflows {
        workflow.validate_groups()?;
    }
    draft.spec.revision =
        draft
            .spec
            .revision
            .checked_add(1)
            .ok_or_else(|| ForgeError::InvalidSpec {
                detail: "draft revision exhausted".into(),
            })?;
    validate(&draft.spec)?;
    crate::storage::write_json(&spec_archive_path(task_dir), draft).map_err(|e| {
        ForgeError::InvalidSpec {
            detail: e.to_string(),
        }
    })
}

pub fn load_spec_archive(task_dir: &Utf8Path) -> Result<Option<ForgeSpec>, ForgeError> {
    Ok(load_draft(task_dir)?.map(|d| d.spec))
}

#[cfg(test)]
fn save_spec_archive(task_dir: &Utf8Path, spec: &ForgeSpec) -> Result<(), ForgeError> {
    checkpoint(
        task_dir,
        &mut ForgeDraft {
            spec: spec.clone(),
            targets: Default::default(),
            settled_turns: Default::default(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::spec::{ForgeStage, ForgeWorkflow, OnFailure, StageOutputKind, StageRole};

    fn sample_spec() -> ForgeSpec {
        ForgeSpec {
            revision: 0,
            spec_version: crate::forge::SPEC_VERSION.to_string(),
            name: Some("样本".to_string()),
            intent: "意图".to_string(),
            source_skills: vec![],
            workflows: vec![ForgeWorkflow {
                id: String::new(),
                parallel_groups: vec![],
                name: "样本".to_string(),
                stages: vec![ForgeStage {
                    id: Some("s1".to_string()),
                    role: StageRole::Dev,

                    role_definition: None,

                    profile_id: None,
                    goal: "<输入>a\n<产出>b\n<边界>c\n<验收>d".into(),
                    artifact: None,
                    output_kind: StageOutputKind::None,
                    schema_hint: None,
                    success_condition: None,
                    on_failure: OnFailure::Retry,
                    manual_check: false,
                }],
            }],
            open_questions: vec![],
        }
    }

    #[test]
    fn archive_round_trip_in_task_dir() {
        let temp = tempfile::tempdir().unwrap();
        let task_dir = camino::Utf8Path::from_path(temp.path()).unwrap();
        // 未写入时读为 None。
        assert!(load_spec_archive(task_dir).unwrap().is_none());
        let spec = sample_spec();
        save_spec_archive(task_dir, &spec).unwrap();
        let loaded = load_spec_archive(task_dir).unwrap().expect("archived");
        assert_eq!(loaded.intent, spec.intent);
        assert_eq!(loaded.workflows[0].stages[0].id.as_deref(), Some("s1"));
        // 覆写后读新值（每轮变更原子替换）。
        let mut revised = spec.clone();
        revised.intent = "新意图".to_string();
        save_spec_archive(task_dir, &revised).unwrap();
        let loaded = load_spec_archive(task_dir).unwrap().unwrap();
        assert_eq!(loaded.intent, "新意图");
    }

    #[test]
    fn corrupt_archive_reports_invalid_spec() {
        let temp = tempfile::tempdir().unwrap();
        let task_dir = camino::Utf8Path::from_path(temp.path()).unwrap();
        save_spec_archive(task_dir, &sample_spec()).unwrap();
        std::fs::write(spec_archive_path(task_dir).as_std_path(), "{ broken").unwrap();
        let error = load_spec_archive(task_dir).unwrap_err();
        assert_eq!(error.code(), "forge/invalid-spec");
    }
}

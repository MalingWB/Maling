//! Multica 本地执行、历史与 Skill 展示 VM。

use gold_band::config::RemoteCompletedTask;
use serde::Serialize;

use crate::multica::markdown_source::markdown_source_to_plain_text;
use crate::multica::state::ActiveRemoteRun;

/// 本地执行或历史的会话链接，不携带执行参数。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTaskVm {
    pub id: String,
    /// 来源侧工作项引用（翻译自 wire `issue_id`，中立词汇 `issue_ref`，不暴露 issue 语义）。
    pub issue_ref: Option<String>,
    pub status: String,
    pub workspace_id: String,
    pub title: String,
    pub last_activity_at: Option<String>,
    pub local_task_id: Option<String>,
    pub run_id: Option<String>,
    pub project_id: Option<String>,
    pub kind: Option<String>,
}

/// sync_complete 只描述当前请求的本地执行或历史来源。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteExecutionSummaryVm {
    pub binding_generation: u64,
    pub workspace_id: String,
    pub tasks: Vec<RemoteTaskVm>,
    pub sync_complete: bool,
}

pub(crate) fn normalized_issue_ref(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|id| !id.is_empty())
}

impl RemoteTaskVm {
    pub fn from_completed(c: &RemoteCompletedTask) -> Self {
        Self {
            id: c.remote_task_id.clone(),
            issue_ref: normalized_issue_ref(c.issue_ref.as_deref()).map(str::to_owned),
            // 本地历史 status 已是归一值（"completed" | "failed"），原样透传。
            status: c.status.clone(),
            workspace_id: c.workspace_id.clone(),
            title: display_title(Some(c.title.as_str()), &c.remote_task_id),
            last_activity_at: Some(c.completed_at.clone()),
            local_task_id: Some(c.local_task_id.clone()),
            run_id: Some(c.local_run_id.clone()),
            project_id: Some(c.local_project_id.clone()),
            kind: c.kind.clone(),
        }
    }

    pub fn from_active_run(remote_task_id: &str, run: &ActiveRemoteRun) -> Self {
        Self {
            id: remote_task_id.to_string(),
            issue_ref: normalized_issue_ref(run.issue_id.as_deref()).map(str::to_owned),
            status: "running".to_string(),
            workspace_id: run.workspace_id.clone(),
            title: display_title(run.title.as_deref(), remote_task_id),
            last_activity_at: Some(run.started_at.clone()),
            local_task_id: Some(run.local_task_id.clone()),
            run_id: Some(run.local_run_id.clone()),
            project_id: Some(run.local_project_id.clone()),
            kind: run.issue_kind.clone(),
        }
    }
}

fn display_title(raw: Option<&str>, fallback: &str) -> String {
    raw.map(markdown_source_to_plain_text)
        .map(|decoded| decoded.trim().to_string())
        .filter(|decoded| !decoded.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

// ── 「从 Multica 同步」SKILL 拉取 VM（设计 §6；camelCase 对齐 web/src/types.ts）──────

/// 同步列表行。`local_state`："new"（本地无，默认勾选）/ "exists"（全局自有库已有清洗后同名
/// 目录，同步将覆盖，默认不勾选）。列表阶段不预取详情/文件（无 N+1），文件数判空在拉取时逐项做。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MulticaSkillListItemVm {
    pub id: String,
    pub name: String,
    pub description: String,
    pub local_state: &'static str,
    /// 远端最后更新时间（server 原样透传，前端格式化展示；老 server 无该列时为 null）。
    pub updated_at: Option<String>,
}

/// 「从 Multica 同步」卡片预览详情（`get_remote_skill_detail` 返回）。
///
/// `content` 为 SKILL.md **正文**（frontmatter 已在命令层判别剥离）——名称/描述由卡片与
/// 元信息区展示，正文只承载用户要读的内容。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MulticaSkillDetailVm {
    pub id: String,
    pub name: String,
    pub description: String,
    pub content: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::json;

    fn fixture_active_run() -> ActiveRemoteRun {
        ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            local_task_id: "task-1".into(),
            local_run_id: "run-1".into(),
            issue_id: None,
            title: None,
            started_at: "2026-08-07T03:00:00Z".into(),
            issue_kind: None,
        }
    }

    /// 测试夹具：最小可用 `RemoteCompletedTask`（终态快照字段缺省）。
    fn fixture_completed(remote_task_id: &str) -> RemoteCompletedTask {
        RemoteCompletedTask {
            remote_task_id: remote_task_id.into(),
            local_task_id: "task-1".into(),
            local_run_id: "run-1".into(),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            issue_ref: None,
            kind: None,
            status: "completed".into(),
            title: String::new(),
            completed_at: "2026-08-06T01:23:45Z".into(),
        }
    }

    #[test]
    fn all_execution_sources_normalize_issue_references() {
        for (raw, expected) in [("  ", None), (" i-1 ", Some("i-1"))] {
            let mut active = fixture_active_run();
            active.issue_id = Some(raw.into());
            let mut terminal = fixture_completed("t");
            terminal.issue_ref = Some(raw.into());
            for row in [
                RemoteTaskVm::from_active_run("t", &active),
                RemoteTaskVm::from_completed(&terminal),
            ] {
                assert_eq!(row.issue_ref.as_deref(), expected);
            }
        }
    }

    #[test]
    fn execution_links_only_serialize_local_navigation_and_display_fields() {
        let mut active = fixture_active_run();
        active.title = Some(r"Dev\_task".into());
        active.issue_id = Some("i".into());
        active.issue_kind = Some("dev".into());
        let mut terminal = fixture_completed("t");
        terminal.title = active.title.clone().unwrap();
        terminal.issue_ref = active.issue_id.clone();
        terminal.kind = active.issue_kind.clone();
        for (row, status, at) in [
            (
                RemoteTaskVm::from_active_run("t", &active),
                "running",
                &active.started_at,
            ),
            (
                RemoteTaskVm::from_completed(&terminal),
                "completed",
                &terminal.completed_at,
            ),
        ] {
            assert_eq!(
                serde_json::to_value(row).unwrap(),
                json!({
                    "id": "t", "issueRef": "i", "status": status, "workspaceId": "ws-1",
                    "title": "Dev_task", "lastActivityAt": at, "kind": "dev",
                    "localTaskId": "task-1", "runId": "run-1", "projectId": "proj-1"
                })
            );
        }
    }

    #[test]
    fn execution_summary_has_its_own_workspace_and_completeness() {
        let summary = RemoteExecutionSummaryVm {
            binding_generation: 7,
            workspace_id: "ws-1".into(),
            tasks: Vec::new(),
            sync_complete: false,
        };
        assert_eq!(
            serde_json::to_value(summary).unwrap(),
            json!({
                "bindingGeneration": 7, "workspaceId": "ws-1", "tasks": [], "syncComplete": false
            })
        );
    }
}

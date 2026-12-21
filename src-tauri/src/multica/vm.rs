//! Multica 看板与执行摘要的展示 VM：issue 来自远端 workspace board；task 来自执行侧。

use std::collections::BTreeMap;

use gold_band::config::{RemoteCompletedTask, RemoteWorkspaceRef};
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

/// 远程看板身份及本轮成功读取的 workspace。读板不依赖本机是否认识任何 task。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteIssueBoardVm {
    pub binding_generation: u64,
    /// 当前任务来源，供来源选择器展示。
    pub source: String,
    pub workspaces: Vec<RemoteWorkspaceRef>,
    pub boards_by_workspace: BTreeMap<String, RemoteWorkspaceBoardVm>,
    pub last_active_workspace_id: Option<String>,
    pub connected: bool,
    /// PAT 失效（重登录态判据）：loop/看板任一路径观察到 401 即置位（`auth_invalidated`
    /// 运行期标志）；`connect_multica` 清除。true 时本 VM 只含身份字段，无看板数据。
    pub auth_invalidated: bool,
    /// 本轮因 404 而无法确认访问权的空间；不得继续显示其旧快照，不代表全局 PAT 失效。
    pub inaccessible_workspace_id: Option<String>,
}

/// 只发布已读完所有页的 issue 快照；执行摘要读取失败不影响看板完整性。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWorkspaceBoardVm {
    pub sync_complete: bool,
    pub issues: Vec<RemoteIssueVm>,
}

/// 卡的身份、列、位置与指派完全来自远端 issue，独立于本机 task。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteIssueVm {
    pub issue_id: String,
    pub issue_key: Option<String>,
    pub title: String,
    pub status: String,
    pub status_category: String,
    pub status_name: Option<String>,
    pub position: f64,
    pub updated_at: String,
    pub kind: Option<String>,
    pub assignee_type: Option<String>,
    pub assignee_name: Option<String>,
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
    fn issue_board_vm_serializes_board_keys() {
        let board = RemoteIssueBoardVm {
            binding_generation: 7,
            source: "multica".to_string(),
            workspaces: Vec::new(),
            boards_by_workspace: BTreeMap::new(),
            last_active_workspace_id: Some("ws-1".into()),
            connected: true,
            auth_invalidated: false,
            inaccessible_workspace_id: Some("ws-1".into()),
        };
        let json = serde_json::to_value(&board).unwrap();
        assert!(json["workspaces"].is_array());
        assert!(json["boardsByWorkspace"].is_object());
        assert_eq!(json["source"], "multica");
        assert_eq!(json["bindingGeneration"], 7);
        assert_eq!(json["lastActiveWorkspaceId"], "ws-1");
        assert_eq!(json["connected"], true);
        // M5-dg：PAT 失效标志 camelCase 键（前端重登录态判据）。
        assert_eq!(json["authInvalidated"], false);
        assert_eq!(json["inaccessibleWorkspaceId"], "ws-1");
        // 旧 sidebar 键已删（看板 issue 化）：tasksByWorkspace 不得再出现。
        assert!(json.get("tasksByWorkspace").is_none());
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

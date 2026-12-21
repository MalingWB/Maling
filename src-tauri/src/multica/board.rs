//! 单个远端 workspace 的完整 issue 快照与访问权限。执行摘要不参与卡片发现。

use std::collections::HashMap;

use crate::multica::client::BoardIssue;
use crate::multica::vm::{RemoteIssueVm, RemoteWorkspaceBoardVm};

/// 调用方在读完末页后发布。保留服务端的列和位置，展示侧再按列排序、隐藏 backlog。
pub(crate) fn build_issue_board(rows: Vec<BoardIssue>) -> RemoteWorkspaceBoardVm {
    let mut warned_unknown_category = false;
    let issues = rows
        .into_iter()
        .inspect(|row| {
            if !warned_unknown_category
                && !matches!(
                    row.status_category.as_str(),
                    "backlog"
                        | "todo"
                        | "in_progress"
                        | "in_review"
                        | "done"
                        | "blocked"
                        | "cancelled"
                )
            {
                tracing::warn!(issue = %row.issue_id, category = %row.status_category,
                    "multica board contains an unrecognized status category");
                warned_unknown_category = true;
            }
        })
        .map(|row| RemoteIssueVm {
            issue_id: row.issue_id,
            issue_key: row.issue_key,
            title: row.title,
            status: row.status,
            status_category: row.status_category,
            status_name: row.status_name,
            position: row.position,
            updated_at: row.updated_at,
            kind: row.issue_kind,
            assignee_type: row.assignee_type,
            assignee_name: row.assignee_name,
        })
        .collect();
    RemoteWorkspaceBoardVm {
        sync_complete: true,
        issues,
    }
}

/// 每个 workspace 只记录读票据与最近一次确定的访问决定，不缓存 issue 快照。
#[derive(Default)]
pub(crate) struct BoardAccess {
    generation: u64,
    sequence: u64,
    permissions: HashMap<String, PermissionObservation>,
    latest_board: HashMap<String, u64>,
}
/// Last conclusive permission decision, ordered by read start, not response arrival.
struct PermissionObservation {
    read: u64,
    denied: bool,
}
impl BoardAccess {
    fn bind(&mut self, generation: u64) {
        if self.generation != generation {
            *self = Self {
                generation,
                ..Self::default()
            };
        }
    }

    /// Called under the binding lock, before a possibly failing settings projection.
    /// A GET started before authoritative membership removal cannot restore permission.
    pub(crate) fn revoke_workspace(&mut self, generation: u64, workspace: &str) {
        self.bind(generation);
        self.permissions.insert(
            workspace.to_owned(),
            PermissionObservation {
                read: self.sequence,
                denied: true,
            },
        );
        self.latest_board.remove(workspace);
    }

    pub(crate) fn begin(&mut self, generation: u64, workspace: &str) -> u64 {
        self.bind(generation);
        self.sequence += 1;
        self.latest_board
            .insert(workspace.to_owned(), self.sequence);
        self.sequence
    }

    pub(crate) fn is_inaccessible(&self, generation: u64, workspace: &str) -> bool {
        self.generation == generation && self.permissions.get(workspace).is_some_and(|p| p.denied)
    }
    /// Revocation removes this ticket. A fresh authorized probe gets its own
    /// ticket even if the last response denied access to this workspace.
    pub(crate) fn board_read_current(&self, workspace: &str, read: u64) -> bool {
        self.latest_board.get(workspace) == Some(&read)
    }
    pub(crate) fn observe_board(
        &mut self,
        workspace: &str,
        read: u64,
        denied: bool,
        complete: bool,
    ) -> bool {
        let current = self.board_read_current(workspace, read);
        // A replacement GET, a transient failure and cancellation prove nothing about
        // permission. Only a newer conclusive observation can supersede an HTTP refusal.
        if (denied || (current && complete))
            && self
                .permissions
                .get(workspace)
                .is_none_or(|p| p.read < read)
        {
            self.permissions
                .insert(workspace.to_owned(), PermissionObservation { read, denied });
        }
        if current {
            self.latest_board.remove(workspace);
        }
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn late_denial_cannot_override_a_newer_success() {
        let mut access = BoardAccess::default();
        let old = access.begin(3, "a");
        let new = access.begin(3, "a");
        assert!(access.observe_board("a", new, false, true));
        assert!(!access.observe_board("a", old, true, false));
        assert!(!access.is_inaccessible(3, "a"));
    }

    #[test]
    fn membership_removal_wins_over_preexisting_board_request() {
        let mut access = BoardAccess::default();
        let old = access.begin(3, "a");
        access.revoke_workspace(3, "a");
        assert!(!access.observe_board("a", old, false, true));
        assert!(access.is_inaccessible(3, "a"));
        let fresh = access.begin(3, "a");
        access.observe_board("a", fresh, false, true);
        assert!(!access.is_inaccessible(3, "a"));
    }

    #[test]
    fn mirrors_board_rows_without_any_local_task() {
        let row: BoardIssue = serde_json::from_value(json!({
            "issue_id": "i-1", "issue_key": "DEV-17", "title": "Server title",
            "status": "review_custom", "status_category": "in_review",
            "status_name": "Peer review", "position": 7.25, "issue_kind": "test",
            "assignee_type": "member", "assignee_name": "Casey",
            "updated_at": "2026-12-08T12:30:00Z"
        }))
        .unwrap();
        let backlog = BoardIssue {
            issue_id: "i-2".into(),
            status_category: "backlog".into(),
            assignee_type: None,
            assignee_name: None,
            ..row.clone()
        };
        let unknown = BoardIssue {
            issue_id: "i-3".into(),
            status_category: "future_category".into(),
            ..backlog.clone()
        };
        let board = build_issue_board(vec![row, backlog, unknown]);
        assert_eq!(board.issues.len(), 3);
        assert_eq!(board.issues[1].status_category, "backlog");
        assert_eq!(board.issues[1].assignee_type, None);
        assert_eq!(board.issues[2].status_category, "future_category");
        assert_eq!(
            serde_json::to_value(&board.issues[0]).unwrap(),
            json!({
                "issueId":"i-1","issueKey":"DEV-17","title":"Server title",
                "status":"review_custom","statusCategory":"in_review","statusName":"Peer review",
                "position":7.25,"updatedAt":"2026-12-08T12:30:00Z","kind":"test",
                "assigneeType":"member","assigneeName":"Casey"
            })
        );
    }

    #[test]
    fn completed_empty_snapshot_has_no_execution_bucket() {
        assert_eq!(
            serde_json::to_value(build_issue_board(vec![])).unwrap(),
            json!({"syncComplete": true, "issues": []})
        );
    }
}

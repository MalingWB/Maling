//! 单个远端 workspace 的完整 issue 快照。task 的可执行性与本机历史由执行摘要独立提供。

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

/// Only action eligibility is retained, not a second copy of titles or tasks. Read tickets
/// protect overlapping IPC calls; POST fences survive page unmount and workspace switches.
#[derive(Default)]
pub(crate) struct BoardAccess {
    generation: u64,
    sequence: u64,
    selected: String,
    board_read: u64,
    execution_read: u64,
    board: Option<Evidence>,
    execution: Option<Evidence>,
    permissions: std::collections::HashMap<String, PermissionObservation>,
    latest_board: std::collections::HashMap<String, u64>,
    posts: std::collections::HashMap<(String, String), Option<u64>>,
}
/// Last conclusive permission decision, ordered by read start, not response arrival.
struct PermissionObservation {
    read: u64,
    denied: bool,
}
struct Evidence {
    read: u64,
    observed: std::time::Instant,
    ids: std::collections::HashSet<String>,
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
    pub(crate) fn select(&mut self, generation: u64, workspace: &str) {
        self.bind(generation);
        if self.selected != workspace {
            self.selected = workspace.to_owned();
            self.board = None;
            self.execution = None;
            self.board_read = 0;
            self.execution_read = 0;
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
        if self.selected == workspace {
            self.board = None;
            self.board_read = 0;
            self.invalidate_runtime(Some(workspace));
        }
    }

    pub(crate) fn invalidate_runtime(&mut self, workspace: Option<&str>) {
        if workspace.is_none_or(|id| id == self.selected) {
            self.execution = None;
            self.execution_read = 0;
        }
    }

    pub(crate) fn begin(&mut self, generation: u64, workspace: &str, board: bool) -> u64 {
        self.select(generation, workspace);
        self.sequence += 1;
        if board {
            self.board_read = self.sequence;
            self.latest_board
                .insert(workspace.to_owned(), self.sequence);
        } else {
            self.execution_read = self.sequence;
        }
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
        eligible: Option<std::collections::HashSet<String>>,
    ) -> bool {
        let current = self.board_read_current(workspace, read);
        // A replacement GET, a transient failure and cancellation prove nothing about
        // permission. Only a newer conclusive observation can supersede an HTTP refusal.
        if (denied || (current && eligible.is_some()))
            && self
                .permissions
                .get(workspace)
                .is_none_or(|p| p.read < read)
        {
            self.permissions
                .insert(workspace.to_owned(), PermissionObservation { read, denied });
            if denied && self.selected == workspace {
                self.board = None;
                self.invalidate_runtime(Some(workspace));
            }
        }
        if !current {
            return false;
        }
        self.latest_board.remove(workspace);
        if self.selected != workspace || self.board_read != read {
            return false;
        }
        self.board = eligible.map(|ids| Evidence {
            read,
            ids,
            observed: std::time::Instant::now(),
        });
        self.prune_confirmed();
        true
    }
    pub(crate) fn observe_execution(
        &mut self,
        workspace: &str,
        read: u64,
        occupied: Option<std::collections::HashSet<String>>,
    ) -> bool {
        if self.selected != workspace
            || self.execution_read != read
            || self.is_inaccessible(self.generation, workspace)
        {
            return false;
        }
        self.execution = occupied.map(|ids| Evidence {
            read,
            ids,
            observed: std::time::Instant::now(),
        });
        self.prune_confirmed();
        true
    }
    fn prune_confirmed(&mut self) {
        if let (Some(board), Some(execution)) = (&self.board, &self.execution) {
            let fresh = board.read.min(execution.read);
            self.posts.retain(|(space, _), post| {
                space != &self.selected || !post.is_some_and(|finished| finished < fresh)
            });
        }
    }
    pub(crate) fn reserve(&mut self, generation: u64, workspace: &str, issue: &str) -> bool {
        let recent = |e: &Evidence| e.observed.elapsed() <= std::time::Duration::from_secs(30);
        if self.generation != generation
            || self.selected != workspace
            || self.is_inaccessible(self.generation, workspace)
            || !self
                .board
                .as_ref()
                .is_some_and(|e| recent(e) && e.ids.contains(issue))
            || !self
                .execution
                .as_ref()
                .is_some_and(|e| recent(e) && !e.ids.contains(issue))
        {
            return false;
        }
        if let std::collections::hash_map::Entry::Vacant(slot) =
            self.posts.entry((workspace.to_owned(), issue.to_owned()))
        {
            slot.insert(None);
            true
        } else {
            false
        }
    }
    pub(crate) fn finished(&mut self, generation: u64, workspace: &str, issue: &str) {
        if generation == self.generation
            && let Some(fence) = self
                .posts
                .get_mut(&(workspace.to_owned(), issue.to_owned()))
        {
            *fence = Some(self.sequence);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rerun_fence_survives_navigation_and_requires_both_post_send_reads() {
        let mut access = BoardAccess::default();
        let eligible = || Some(["i".to_owned()].into_iter().collect());
        let vacant = || Some(Default::default());
        let b = access.begin(1, "a", true);
        let e = access.begin(1, "a", false);
        access.observe_board("a", b, false, eligible());
        access.observe_execution("a", e, vacant());
        assert!(access.reserve(1, "a", "i"));
        let old = access.begin(1, "a", true);
        access.finished(1, "a", "i");
        access.observe_board("a", old, false, eligible());
        assert!(!access.reserve(1, "a", "i"));
        access.select(1, "b");
        access.select(1, "a");
        assert!(!access.observe_board("a", old, false, eligible()));
        let b = access.begin(1, "a", true);
        access.observe_board("a", b, false, eligible());
        assert!(!access.reserve(1, "a", "i"));
        let e = access.begin(1, "a", false);
        access.observe_execution("a", e, None);
        assert!(!access.reserve(1, "a", "i"));
        let e = access.begin(1, "a", false);
        access.observe_execution("a", e, vacant());
        assert!(access.reserve(1, "a", "i"));
    }

    #[test]
    fn membership_removal_wins_over_preexisting_board_request() {
        let mut access = BoardAccess::default();
        let old = access.begin(3, "a", true);
        access.revoke_workspace(3, "a");
        assert!(!access.observe_board("a", old, false, Some(Default::default())));
        assert!(access.is_inaccessible(3, "a"));
        let fresh = access.begin(3, "a", true);
        access.observe_board("a", fresh, false, Some(Default::default()));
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

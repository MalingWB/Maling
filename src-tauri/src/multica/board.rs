//! 单个远端 workspace 的完整 issue 快照。task 的可执行性与本机历史由执行摘要独立提供。

use std::collections::{HashMap, HashSet};

use crate::multica::client::BoardIssue;
use crate::multica::error::MulticaError;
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
    board: Option<Evidence<Occupancy>>,
    execution: Option<Evidence<PendingActivity>>,
    permissions: std::collections::HashMap<String, PermissionObservation>,
    latest_board: std::collections::HashMap<String, u64>,
    posts: HashMap<(String, String), RerunFence>,
}
/// Last conclusive permission decision, ordered by read start, not response arrival.
struct PermissionObservation {
    read: u64,
    denied: bool,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Occupancy {
    #[default]
    Vacant,
    QueuedOnly,
    QueuedWithNode,
    InFlightOrUnknown,
}

// Board evidence sets the maximum permitted occupancy; pending evidence records the
// maximum actually observed. A queued row can never hide a dispatched/running sibling.
type IssueOccupancy = std::collections::HashMap<String, Occupancy>;

pub(crate) fn rerun_limits(board: &RemoteWorkspaceBoardVm) -> IssueOccupancy {
    board
        .issues
        .iter()
        .filter_map(|issue| {
            if issue.assignee_type.as_deref() != Some("agent") {
                return None;
            }
            let limit = match issue.status_category.as_str() {
                "done" => Occupancy::QueuedOnly,
                "todo" | "backlog" | "blocked" | "cancelled" => Occupancy::Vacant,
                _ => return None,
            };
            Some((issue.issue_id.clone(), limit))
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct PendingActivity {
    queued: HashSet<String>,
    occupancy: Occupancy,
}

pub(crate) fn pending_occupancy(
    tasks: &[crate::multica::client::RemoteTask],
) -> HashMap<String, PendingActivity> {
    let mut occupied = HashMap::<String, PendingActivity>::new();
    for task in tasks {
        let Some(issue) = crate::multica::vm::normalized_issue_ref(task.issue_id.as_deref()) else {
            continue;
        };
        if matches!(task.status.as_str(), "completed" | "failed" | "cancelled") {
            continue;
        }
        let entry = occupied.entry(issue.to_owned()).or_default();
        let observed = if task.status == "queued" {
            // Keep all queued IDs for reconciliation, even when replacement is blocked.
            entry.queued.insert(task.id.clone());
            if task.has_node_evidence() {
                Occupancy::QueuedWithNode
            } else {
                Occupancy::QueuedOnly
            }
        } else {
            Occupancy::InFlightOrUnknown
        };
        entry.occupancy = entry.occupancy.max(observed);
    }
    occupied
}

#[derive(Default)]
struct RerunFence {
    finished: Option<u64>,
    // Monotone for this POST, including when its permission or runtime is later restored.
    receipt_revoked: bool,
    // Capture only the selected issue's actual queued IDs on a replacement POST.
    candidates: HashSet<String>,
    // Known/possibly replaced IDs. Distinct from POST eligibility after fresh reads.
    replaced: HashSet<String>,
}
struct Evidence<T> {
    read: u64,
    observed: std::time::Instant,
    issues: HashMap<String, T>,
}
impl<T> Evidence<T> {
    fn recent(&self) -> bool {
        self.observed.elapsed() <= std::time::Duration::from_secs(30)
    }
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
    /// Only a committed active workspace switch cancels delivery. Reading a different
    /// board changes the evidence cache, not the user's selected workspace.
    pub(crate) fn active_workspace_selected(
        &mut self,
        generation: u64,
        previous: Option<&str>,
        workspace: &str,
    ) {
        if let Some(departed) = previous.filter(|id| *id != workspace) {
            self.invalidate_runtime(Some(departed));
        }
        self.select(generation, workspace);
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
        }
        self.invalidate_runtime(Some(workspace));
    }

    pub(crate) fn invalidate_runtime(&mut self, workspace: Option<&str>) {
        for ((space, _), post) in &mut self.posts {
            if post.finished.is_none() && workspace.is_none_or(|id| id == space) {
                post.receipt_revoked = true;
            }
        }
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
        eligible: Option<IssueOccupancy>,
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
            if denied {
                if self.selected == workspace {
                    self.board = None;
                }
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
        self.board = eligible.map(|issues| Evidence {
            read,
            issues,
            observed: std::time::Instant::now(),
        });
        self.prune_confirmed();
        true
    }
    pub(crate) fn observe_execution(
        &mut self,
        workspace: &str,
        read: u64,
        occupied: Option<HashMap<String, PendingActivity>>,
    ) -> bool {
        if self.selected != workspace
            || self.execution_read != read
            || self.is_inaccessible(self.generation, workspace)
        {
            return false;
        }
        self.execution = occupied.map(|issues| Evidence {
            read,
            issues,
            observed: std::time::Instant::now(),
        });
        self.prune_confirmed();
        true
    }
    fn prune_confirmed(&mut self) {
        if let (Some(board), Some(execution)) = (&self.board, &self.execution) {
            let fresh = board.read.min(execution.read);
            self.posts.retain(|(space, issue), post| {
                if space == &self.selected && post.finished.is_some_and(|finished| finished < fresh)
                {
                    post.replaced.retain(|id| {
                        execution
                            .issues
                            .get(issue)
                            .is_some_and(|seen| seen.queued.contains(id))
                    });
                    !post.replaced.is_empty()
                } else {
                    true
                }
            });
        }
    }
    pub(crate) fn reserve(
        &mut self,
        generation: u64,
        workspace: &str,
        issue: &str,
    ) -> Result<(), MulticaError> {
        if self.generation != generation
            || self.selected != workspace
            || self.is_inaccessible(generation, workspace)
        {
            return Err(MulticaError::ClaimConflict);
        }
        let Some((board, execution)) = self.board.as_ref().zip(self.execution.as_ref()) else {
            return Err(MulticaError::ClaimConflict);
        };
        let limit = board.issues.get(issue).ok_or(MulticaError::ClaimConflict)?;
        if !board.recent() || !execution.recent() {
            return Err(MulticaError::ClaimConflict);
        }
        let key = (workspace.to_owned(), issue.to_owned());
        let fresh = board.read.min(execution.read);
        if self
            .posts
            .get(&key)
            .is_some_and(|post| !post.finished.is_some_and(|done| done < fresh))
        {
            return Err(MulticaError::ClaimConflict);
        }
        let activity = execution.issues.get(issue);
        let observed = activity.map_or(Occupancy::Vacant, |a| a.occupancy);
        if observed > *limit {
            return Err(match (*limit, observed) {
                (Occupancy::QueuedOnly, Occupancy::QueuedWithNode) => {
                    MulticaError::NodeDeliveryUnavailable
                }
                _ => MulticaError::ClaimConflict,
            });
        }
        let post = self.posts.entry(key).or_default();
        post.finished = None;
        post.receipt_revoked = false;
        post.candidates = activity.map(|a| a.queued.clone()).unwrap_or_default();
        Ok(())
    }
    pub(crate) fn blocks_claim(
        &self,
        generation: u64,
        workspace: &str,
        issue: &str,
        task: &str,
    ) -> bool {
        self.generation == generation
            && self
                .posts
                .get(&(workspace.to_owned(), issue.to_owned()))
                .is_some_and(|post| post.finished.is_none() || post.replaced.contains(task))
    }
    pub(crate) fn finish_rerun(
        &mut self,
        generation: u64,
        workspace: &str,
        issue: &str,
        receipt: Result<String, MulticaError>,
    ) -> Result<String, MulticaError> {
        let fence = self
            .posts
            .get_mut(&(workspace.to_owned(), issue.to_owned()));
        let Some(fence) = fence.filter(|f| generation == self.generation && f.finished.is_none())
        else {
            // The original reservation is gone. Never export a late success into a new binding.
            return receipt.and(Err(MulticaError::RerunAcceptedUnlinked));
        };
        fence.finished = Some(self.sequence);
        if matches!(
            receipt,
            Ok(_) | Err(MulticaError::RerunUnconfirmed | MulticaError::RerunAcceptedUnlinked)
        ) {
            fence.replaced.extend(fence.candidates.drain());
        } else {
            fence.candidates.clear();
        }
        if receipt
            .as_ref()
            .is_ok_and(|id| fence.receipt_revoked || fence.replaced.contains(id))
        {
            return Err(MulticaError::RerunAcceptedUnlinked);
        }
        receipt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rerun_fence_survives_navigation_and_requires_both_post_send_reads() {
        let mut access = BoardAccess::default();
        let eligible = || Some([("i".to_owned(), Occupancy::Vacant)].into_iter().collect());
        let vacant = || Some(Default::default());
        let b = access.begin(1, "a", true);
        let e = access.begin(1, "a", false);
        access.observe_board("a", b, false, eligible());
        access.observe_execution("a", e, vacant());
        access.reserve(1, "a", "i").unwrap();
        let old = access.begin(1, "a", true);
        access.finish_rerun(1, "a", "i", Ok("new".into())).unwrap();
        access.observe_board("a", old, false, eligible());
        assert!(matches!(
            access.reserve(1, "a", "i"),
            Err(MulticaError::ClaimConflict)
        ));
        access.select(1, "b");
        access.select(1, "a");
        assert!(!access.observe_board("a", old, false, eligible()));
        let b = access.begin(1, "a", true);
        access.observe_board("a", b, false, eligible());
        assert!(matches!(
            access.reserve(1, "a", "i"),
            Err(MulticaError::ClaimConflict)
        ));
        let e = access.begin(1, "a", false);
        access.observe_execution("a", e, None);
        assert!(matches!(
            access.reserve(1, "a", "i"),
            Err(MulticaError::ClaimConflict)
        ));
        let e = access.begin(1, "a", false);
        access.observe_execution("a", e, vacant());
        access.reserve(1, "a", "i").unwrap();
    }

    fn queued_tasks(tasks: &[&str]) -> Option<HashMap<String, PendingActivity>> {
        Some(
            [(
                "i".into(),
                PendingActivity {
                    queued: tasks.iter().map(|id| (*id).into()).collect(),
                    occupancy: Occupancy::QueuedOnly,
                },
            )]
            .into(),
        )
    }

    #[test]
    fn restored_access_only_authorizes_a_new_rerun_intent() {
        let mut access = BoardAccess::default();
        let eligible = || Some([("i".into(), Occupancy::QueuedOnly)].into());
        let refresh = |access: &mut BoardAccess| {
            let b = access.begin(1, "a", true);
            access.observe_board("a", b, false, eligible());
            let e = access.begin(1, "a", false);
            access.observe_execution("a", e, queued_tasks(&["T1"]));
        };
        refresh(&mut access);
        access.reserve(1, "a", "i").unwrap();
        access.revoke_workspace(1, "a");
        refresh(&mut access);
        assert!(matches!(
            access.reserve(1, "a", "i"),
            Err(MulticaError::ClaimConflict)
        ));
        assert!(matches!(
            access.finish_rerun(1, "a", "i", Ok("T2".into())),
            Err(MulticaError::RerunAcceptedUnlinked)
        ));
        assert!(access.blocks_claim(1, "a", "i", "T1"));
        refresh(&mut access);
        access.reserve(1, "a", "i").unwrap();
        access.invalidate_runtime(Some("other-workspace"));
        assert_eq!(
            access.finish_rerun(1, "a", "i", Ok("T3".into())).unwrap(),
            "T3"
        );
        assert!(access.blocks_claim(1, "a", "i", "T1"));
    }

    #[test]
    fn uncertain_replacement_still_blocks_a_draft_after_navigation() {
        let mut access = BoardAccess::default();
        let b = access.begin(1, "a", true);
        access.observe_board(
            "a",
            b,
            false,
            Some([("i".into(), Occupancy::QueuedOnly)].into()),
        );
        let e = access.begin(1, "a", false);
        access.observe_execution("a", e, queued_tasks(&["T1"]));
        access.reserve(1, "a", "i").unwrap();
        access
            .finish_rerun(1, "a", "i", Err(MulticaError::RerunUnconfirmed))
            .unwrap_err();
        access.select(1, "b");
        assert!(
            access.blocks_claim(1, "a", "i", "T1"),
            "an unconfirmed replacement must still fence the old draft"
        );
        assert!(!access.blocks_claim(1, "a", "i", "T2"));
        let refresh = |access: &mut BoardAccess, ids: &[&str]| {
            let b = access.begin(1, "a", true);
            access.observe_board(
                "a",
                b,
                false,
                Some([("i".into(), Occupancy::QueuedOnly)].into()),
            );
            let e = access.begin(1, "a", false);
            access.observe_execution("a", e, queued_tasks(ids));
        };
        refresh(&mut access, &["T1", "T2"]);
        assert!(access.blocks_claim(1, "a", "i", "T1"));
        assert!(
            access.reserve(1, "a", "i").is_ok(),
            "allow an explicit rerun after reconciliation"
        );
        assert!(
            access.blocks_claim(1, "a", "i", "T2"),
            "POST is still on the wire"
        );
        access
            .finish_rerun(1, "a", "i", Err(MulticaError::RerunRejected))
            .unwrap_err();
        assert!(access.blocks_claim(1, "a", "i", "T1"));
        assert!(
            !access.blocks_claim(1, "a", "i", "T2"),
            "an explicit rejection cannot retire a task"
        );
        access.revoke_workspace(1, "a");
        assert!(matches!(
            access.reserve(1, "a", "i"),
            Err(MulticaError::ClaimConflict)
        ));
        assert!(access.blocks_claim(1, "a", "i", "T1"));
        refresh(&mut access, &["T2"]);
        assert!(access.posts.is_empty(), "fresh evidence retired the old ID");
        access.reserve(1, "a", "i").unwrap();
        access.select(2, "a");
        assert!(matches!(
            access.finish_rerun(1, "a", "i", Ok("late".into())),
            Err(MulticaError::RerunAcceptedUnlinked)
        ));
        assert!(!access.blocks_claim(2, "a", "i", "T2"));
    }

    #[test]
    fn queued_only_exception_is_limited_to_direct_agent_done_with_fresh_evidence() {
        for assignee in [Some("agent"), Some("squad"), Some("member"), None] {
            for category in [
                "done",
                "todo",
                "backlog",
                "blocked",
                "cancelled",
                "in_progress",
                "in_review",
                "unknown",
            ] {
                let row = serde_json::from_value(json!({
                    "issue_id":"i", "title":"test", "status":"custom", "status_category":category,
                    "position":1, "updated_at":"now", "assignee_type":assignee
                }))
                .unwrap();
                let board = build_issue_board(vec![row]);
                let mut access = BoardAccess::default();
                let b = access.begin(1, "a", true);
                access.observe_board("a", b, false, Some(rerun_limits(&board)));
                let e = access.begin(1, "a", false);
                access.observe_execution("a", e, queued_tasks(&["T1"]));
                assert_eq!(
                    access.reserve(1, "a", "i").is_ok(),
                    assignee == Some("agent") && category == "done"
                );
            }
        }
        for stale_board in [true, false] {
            let mut access = BoardAccess::default();
            let b = access.begin(1, "a", true);
            access.observe_board(
                "a",
                b,
                false,
                Some([("i".into(), Occupancy::QueuedOnly)].into()),
            );
            let e = access.begin(1, "a", false);
            access.observe_execution("a", e, queued_tasks(&["T1"]));
            let observed = if stale_board {
                &mut access.board.as_mut().unwrap().observed
            } else {
                &mut access.execution.as_mut().unwrap().observed
            };
            *observed -= std::time::Duration::from_secs(31);
            assert!(matches!(
                access.reserve(1, "a", "i"),
                Err(MulticaError::ClaimConflict)
            ));
        }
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

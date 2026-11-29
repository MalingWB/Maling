//! 看板 issue 投影（看板 issue 化设计 §3.4-§3.6）：task 行 → issue 卡的纯函数聚合。
//!
//! 一张卡 = 一个 Multica issue；列 = 6 类 issue category（闭集）；task 降为卡内执行徽标。
//! 本模块是**读侧投影**：不落任何状态、不新增持久字段——issue 状态每次读取时从
//! `batch-status` 现取（`TaskIssueStatus` 行），本地多存一份必然与 Multica 漂移。

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use tracing::warn;

use crate::multica::client::TaskIssueStatus;
use crate::multica::vm::{RemoteIssueVm, RemoteTaskVm, RemoteWorkspaceBoardVm};

/// issue category 闭集（6 列，双 L `cancelled`）。列必须严格等于这 6 类——闭集外/缺失
/// 按接口契约未对齐的缺陷处理（该卡不渲染 + warn 留痕），不出第 7 列/分区/计数。
pub(crate) const ISSUE_CATEGORY_BACKLOG: &str = "backlog";
pub(crate) const ISSUE_CATEGORY_TODO: &str = "todo";
pub(crate) const ISSUE_CATEGORY_IN_PROGRESS: &str = "in_progress";
pub(crate) const ISSUE_CATEGORY_BLOCKED: &str = "blocked";
pub(crate) const ISSUE_CATEGORY_DONE: &str = "done";
pub(crate) const ISSUE_CATEGORY_CANCELLED: &str = "cancelled";

fn is_known_category(category: &str) -> bool {
    matches!(
        category,
        ISSUE_CATEGORY_BACKLOG
            | ISSUE_CATEGORY_TODO
            | ISSUE_CATEGORY_IN_PROGRESS
            | ISSUE_CATEGORY_BLOCKED
            | ISSUE_CATEGORY_DONE
            | ISSUE_CATEGORY_CANCELLED
    )
}

/// task 行在卡内的展示序：running → queued → 终态（终态内部保持传入序——`from_completed`
/// 按历史最新在前构造，即 `completed_at` 倒序）。
fn task_order_rank(status: &str) -> u8 {
    match status {
        "running" => 0,
        "queued" => 1,
        _ => 2,
    }
}

/// 时间戳统一解析成 `DateTime<Utc>` 再比较：server 行是 Go RFC3339（`Z` 后缀），本地终态行
/// 是 chrono `to_rfc3339()`（`+00:00` 带小数秒），裸字符串字典序在同秒混源时会排错。
fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// 卡片排序键：`issue_updated_at` 优先，缺失回退卡内最新 task 活动时间（设计 §3.4）。
fn card_sort_key(issue: &RemoteIssueVm) -> Option<DateTime<Utc>> {
    issue
        .updated_at
        .as_deref()
        .and_then(parse_timestamp)
        .or_else(|| {
            issue
                .tasks
                .iter()
                .filter_map(|t| t.last_activity_at.as_deref().and_then(parse_timestamp))
                .max()
        })
}

/// 构建单 workspace 的看板投影（纯函数，可单测——设计 §9.1 的 8 个用例固化于此）。
///
/// 输入：该 workspace 三源合并后的 task 行（running > pending > terminal 去重 + rerun 血缘
/// 退场过滤已由调用方完成）+ 本轮 `batch-status` 全量回执行 + 本轮同步是否完整。
/// 输出：`Some(board)` = 可渲染的新板；`None` = 本轮同步不完整（pending 失败 / batch 失败 /
/// 旧服务端 404）——**不构建半成品板**，调用方沿用上一轮成功快照并提示「状态同步暂不可用」。
///
/// 省略语义（设计 §3.5-3）：`sync_complete` 时 issue-bound task id 缺席 batch 回执 = 任务已被
/// 删除/不存在 → 每次投影都过滤该行（本地终态历史保留、会话可直达，但不参与看板）；
/// 全部缺席则卡片消失。direct 任务不发送 batch（缺席语义不适用），沿用 task 行为。
pub(crate) fn build_issue_board(
    tasks: &[RemoteTaskVm],
    rows: &[TaskIssueStatus],
    sync_complete: bool,
) -> Option<RemoteWorkspaceBoardVm> {
    if !sync_complete {
        return None;
    }
    // batch 回执按 task_id 索引（同 issue 的多行 issue 字段一致，取任一行即可——
    // 用任务序靠前的行，与「主 task」对齐）。
    let rows_by_task: BTreeMap<&str, &TaskIssueStatus> =
        rows.iter().map(|row| (row.task_id.as_str(), row)).collect();

    let mut direct_tasks: Vec<RemoteTaskVm> = Vec::new();
    // issue_ref → 卡内任务（保持任务传入序，排序在卡构造时做）。
    let mut by_issue: BTreeMap<&str, Vec<&RemoteTaskVm>> = BTreeMap::new();
    for task in tasks {
        match task.issue_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(issue_id) => by_issue.entry(issue_id).or_default().push(task),
            None => direct_tasks.push(task.clone()),
        }
    }

    let mut issues: Vec<RemoteIssueVm> = Vec::new();
    for (issue_id, issue_tasks) in by_issue {
        // 省略过滤：缺席回执的 issue-bound task 行已删除 → 不进卡。
        let surviving: Vec<&&RemoteTaskVm> = issue_tasks
            .iter()
            .filter(|t| rows_by_task.contains_key(t.id.as_str()))
            .collect();
        if surviving.is_empty() {
            continue;
        }
        // 卡内排序：running → queued → 终态（稳定排序保持终态传入序 = completed_at 倒序）。
        let mut ordered: Vec<&RemoteTaskVm> = surviving.into_iter().copied().collect();
        ordered.sort_by_key(|t| task_order_rank(&t.status));

        // issue 状态字段取「主 task」（卡内首行）的回执行；闭集外/缺失 = 接口缺陷 → 丢卡留痕。
        let primary_row = rows_by_task.get(ordered[0].id.as_str()).copied();
        let category = primary_row
            .and_then(|row| row.issue_status_category.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let category = match category {
            Some(c) if is_known_category(c) => c.to_string(),
            Some(c) => {
                warn!(
                    issue = issue_id,
                    task = %ordered[0].id,
                    category = c,
                    "multica board: issue status category outside closed set (interface misalignment? card dropped)"
                );
                continue;
            }
            None => {
                warn!(
                    issue = issue_id,
                    task = %ordered[0].id,
                    "multica board: issue status category missing (interface misalignment? card dropped)"
                );
                continue;
            }
        };

        let status_name = primary_row
            .and_then(|row| row.issue_status_name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let issue_key = primary_row
            .and_then(|row| row.issue_key.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let issue_title = primary_row
            .and_then(|row| row.issue_title.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let updated_at = primary_row
            .and_then(|row| row.issue_updated_at.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // 标题回退链（设计 §3.4）：issue_title → 卡内最新 task title → issue_key → issue_id。
        // 最新 task 按 `parse_timestamp` 归一比较；无法解析的时间戳不参与「最新」判定。
        let latest_task_title = ordered
            .iter()
            .filter_map(|t| {
                let at = parse_timestamp(t.last_activity_at.as_deref()?)?;
                Some((at, t.title.as_str()))
            })
            .max_by_key(|(at, _)| *at)
            .map(|(_, title)| title);
        let title = issue_title
            .or(latest_task_title.map(str::to_string))
            .or_else(|| issue_key.clone())
            .unwrap_or_else(|| issue_id.to_string());

        // 类型：优先 active/queued task 的 kind，卡内全终态 → 终态快照。
        let kind = ordered
            .iter()
            .find(|t| task_order_rank(&t.status) < 2)
            .and_then(|t| t.kind.clone())
            .or_else(|| ordered.iter().find_map(|t| t.kind.clone()));

        let dpms_link_pending = ordered.iter().any(|t| t.dpms_link_pending);

        issues.push(RemoteIssueVm {
            issue_id: issue_id.to_string(),
            issue_key,
            title,
            status_category: Some(category),
            status_name,
            updated_at,
            kind,
            tasks: ordered.into_iter().cloned().collect(),
            dpms_link_pending,
        });
    }

    // 卡片排序：updated_at 倒序（缺失回退 task 活动时间，仍缺失排末尾）。
    issues.sort_by_key(|issue| std::cmp::Reverse(card_sort_key(issue)));

    Some(RemoteWorkspaceBoardVm {
        sync_complete: true,
        issues,
        direct_tasks,
    })
}

#[cfg(test)]
mod tests {
    use super::build_issue_board;
    use crate::multica::client::TaskIssueStatus;

    fn task(id: &str, issue_ref: Option<&str>, status: &str) -> crate::multica::vm::RemoteTaskVm {
        crate::multica::vm::RemoteTaskVm {
            id: id.into(),
            issue_ref: issue_ref.map(str::to_string),
            status: status.into(),
            workspace_id: "ws-1".into(),
            title: format!("title-{id}"),
            last_activity_at: Some(format!("2026-11-2{}T00:00:00Z", id.len())),
            requirement: None,
            local_task_id: None,
            run_id: None,
            project_id: None,
            kind: Some("dev".into()),
            readiness: None,
            attachments: Vec::new(),
            rerun_of_task_id: None,
            dpms_link_pending: false,
        }
    }

    fn row(task_id: &str, issue_id: &str, category: &str) -> TaskIssueStatus {
        TaskIssueStatus {
            task_id: task_id.into(),
            task_status: "queued".into(),
            issue_id: Some(issue_id.into()),
            issue_status: None,
            issue_status_category: Some(category.into()),
            issue_status_name: None,
            issue_key: None,
            issue_title: None,
            issue_updated_at: None,
        }
    }

    #[test]
    fn aggregates_same_issue_tasks_into_one_card_with_fixed_order() {
        // 同 issue 多 task 聚合成一张卡；卡内顺序 running → queued → 终态（completed_at 倒序
        // = 终态传入序）。跨 issue 各一张卡。
        let tasks = vec![
            task("t-done-older", Some("iss-1"), "completed"),
            task("t-queued", Some("iss-1"), "queued"),
            task("t-running", Some("iss-1"), "running"),
            task("t-done-newer", Some("iss-1"), "completed"),
            task("t-other", Some("iss-2"), "queued"),
        ];
        let rows = vec![
            row("t-done-older", "iss-1", "in_progress"),
            row("t-queued", "iss-1", "in_progress"),
            row("t-running", "iss-1", "in_progress"),
            row("t-done-newer", "iss-1", "in_progress"),
            row("t-other", "iss-2", "todo"),
        ];
        let board = build_issue_board(&tasks, &rows, true).unwrap();
        assert_eq!(board.issues.len(), 2);
        let card = board.issues.iter().find(|c| c.issue_id == "iss-1").unwrap();
        let ids: Vec<&str> = card.tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["t-running", "t-queued", "t-done-older", "t-done-newer"]);
        assert_eq!(card.status_category.as_deref(), Some("in_progress"));
    }

    #[test]
    fn tasks_without_issue_ref_go_to_direct_bucket() {
        let tasks = vec![
            task("t-1", None, "queued"),
            task("t-2", Some("iss-1"), "queued"),
            // 纯空白 issue_ref 与 None 同义（脏数据防御）。
            task("t-3", Some("  "), "completed"),
        ];
        let rows = vec![row("t-2", "iss-1", "todo")];
        let board = build_issue_board(&tasks, &rows, true).unwrap();
        assert_eq!(board.issues.len(), 1);
        let direct_ids: Vec<&str> = board.direct_tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(direct_ids, vec!["t-1", "t-3"]);
    }

    #[test]
    fn absent_task_rows_are_filtered_when_sync_complete() {
        // sync_complete 时缺席回执 = 任务已删除 → 行过滤；全部缺席 → 卡片消失；
        // direct 任务不受缺席语义影响（不发送 batch）。
        let tasks = vec![
            task("t-gone", Some("iss-1"), "completed"),
            task("t-alive", Some("iss-1"), "queued"),
            task("t-direct", None, "completed"),
        ];
        let rows = vec![row("t-alive", "iss-1", "todo")];
        let board = build_issue_board(&tasks, &rows, true).unwrap();
        let card = &board.issues[0];
        assert_eq!(card.tasks.len(), 1);
        assert_eq!(card.tasks[0].id, "t-alive");
        assert_eq!(board.direct_tasks.len(), 1);

        // 全部缺席 → 卡消失，本地历史行不进看板（保留与否是状态层的事，投影只管不渲染）。
        let rows_empty: Vec<TaskIssueStatus> = Vec::new();
        let board = build_issue_board(&tasks, &rows_empty, true).unwrap();
        assert!(board.issues.is_empty());
        assert_eq!(board.direct_tasks.len(), 1, "direct 任务不因缺席被过滤");
    }

    #[test]
    fn sync_incomplete_builds_no_board() {
        // sync_complete=false → 不构建新板（None），调用方沿用上一轮；任务保留、不淘汰。
        let tasks = vec![task("t-1", Some("iss-1"), "queued")];
        let rows = vec![row("t-1", "iss-1", "todo")];
        assert!(build_issue_board(&tasks, &rows, false).is_none());
    }

    #[test]
    fn title_falls_back_task_title_then_key_then_id() {
        // issue_title 缺失 → 卡内最新 task title；再缺失 → issue_key → issue_id。
        let mut tasks = vec![
            task("t-old", Some("iss-1"), "completed"), // last_activity 较旧
            task("t-new", Some("iss-1"), "queued"),   // 较新 → 取这行的 title
        ];
        tasks[0].last_activity_at = Some("2026-11-01T00:00:00Z".into());
        tasks[1].last_activity_at = Some("2026-11-20T00:00:00Z".into());
        let rows = vec![row("t-old", "iss-1", "todo"), row("t-new", "iss-1", "todo")];
        let board = build_issue_board(&tasks, &rows, true).unwrap();
        assert_eq!(board.issues[0].title, "title-t-new");

        // issue_title 有值 → 优先（主 task = 卡内首行 queued，其回执行携带 issue_title）。
        let mut rows2 = rows.clone();
        rows2[1].issue_title = Some("服务端标题".into());
        let board = build_issue_board(&tasks, &rows2, true).unwrap();
        assert_eq!(board.issues[0].title, "服务端标题");

        // 全部 task 无活动时间 + 无 issue_title → issue_key → issue_id。
        let mut tasks3 = vec![task("t-x", Some("iss-9"), "queued")];
        tasks3[0].last_activity_at = None;
        let mut rows3 = vec![row("t-x", "iss-9", "done")];
        rows3[0].issue_key = Some("PROJ-7".into());
        let board = build_issue_board(&tasks3, &rows3, true).unwrap();
        assert_eq!(board.issues[0].title, "PROJ-7");
        let mut rows4 = vec![row("t-x", "iss-9", "done")];
        rows4[0].issue_key = None;
        let board = build_issue_board(&tasks3, &rows4, true).unwrap();
        assert_eq!(board.issues[0].title, "iss-9");
    }

    #[test]
    fn same_issue_id_in_different_calls_never_mixes() {
        // 跨 workspace 不串卡由调用方按 workspace 分桶调用保证；本测试固化：board 构造只
        // 消费传入行，相同 issue_id 的另一批任务不进本板（隔离的纯函数边界）。
        let tasks_a = vec![task("t-a", Some("iss-shared"), "queued")];
        let rows_a = vec![row("t-a", "iss-shared", "todo")];
        let board = build_issue_board(&tasks_a, &rows_a, true).unwrap();
        assert_eq!(board.issues.len(), 1);
        assert_eq!(board.issues[0].tasks[0].id, "t-a");
    }

    #[test]
    fn timestamp_comparison_normalizes_server_and_local_formats() {
        // 同秒混源：server 行是 Go RFC3339（`Z` 后缀），本地终态行是 chrono to_rfc3339()
        // （`+00:00` + 小数秒）——字符串序里 `.`/`+` < `Z`，会把更晚的本地行排「更早」。
        // 比较前必须解析为时刻：0.5s 后的本地行才是「最新」。
        let mut t_server = task("t-server", Some("iss-1"), "completed");
        t_server.last_activity_at = Some("2026-11-20T12:00:00Z".into());
        let mut t_local = task("t-local", Some("iss-1"), "completed");
        t_local.last_activity_at = Some("2026-11-20T12:00:00.500+00:00".into());
        let rows = vec![row("t-server", "iss-1", "todo"), row("t-local", "iss-1", "todo")];
        let board = build_issue_board(&[t_server.clone(), t_local.clone()], &rows, true).unwrap();
        // 标题回退取「最新活动」的 task：本地行晚 0.5s → title-t-local。
        assert_eq!(board.issues[0].title, "title-t-local");

        // 卡片排序同理（issue_updated_at 缺失回退 task 活动时间）：晚 0.5s 的卡排前。
        let mut a = task("t-a", Some("iss-a"), "queued");
        a.last_activity_at = Some("2026-11-20T12:00:00Z".into());
        let mut b = task("t-b", Some("iss-b"), "queued");
        b.last_activity_at = Some("2026-11-20T12:00:00.500+00:00".into());
        let rows2 = vec![row("t-a", "iss-a", "todo"), row("t-b", "iss-b", "todo")];
        let board2 = build_issue_board(&[a, b], &rows2, true).unwrap();
        let ids: Vec<&str> = board2.issues.iter().map(|c| c.issue_id.as_str()).collect();
        assert_eq!(ids, vec!["iss-b", "iss-a"]);

        // 脏数据（不可解析）不参与时刻比较：回退链继续用可解析的行。
        let mut t_dirty = task("t-dirty", Some("iss-2"), "completed");
        t_dirty.last_activity_at = Some("not-a-timestamp".into());
        let mut t_ok = task("t-ok", Some("iss-2"), "completed");
        t_ok.last_activity_at = Some("2026-11-20T12:00:00Z".into());
        let rows3 = vec![row("t-dirty", "iss-2", "todo"), row("t-ok", "iss-2", "todo")];
        let board3 = build_issue_board(&[t_dirty, t_ok], &rows3, true).unwrap();
        assert_eq!(board3.issues[0].title, "title-t-ok");
    }

    #[test]
    fn cards_sort_by_updated_at_desc_with_activity_fallback() {
        let mut t1 = task("t-1", Some("iss-1"), "queued");
        t1.last_activity_at = Some("2026-11-01T00:00:00Z".into());
        let mut t2 = task("t-2", Some("iss-2"), "queued");
        t2.last_activity_at = None;
        let mut t3 = task("t-3", Some("iss-3"), "queued");
        t3.last_activity_at = Some("2026-11-10T00:00:00Z".into());
        let tasks = vec![t1, t2, t3];
        let mut r1 = row("t-1", "iss-1", "todo");
        r1.issue_updated_at = Some("2026-11-15T00:00:00Z".into());
        let r2 = row("t-2", "iss-2", "todo"); // updated_at 缺失 → 回退 task 活动（也缺失 → 末尾）
        let mut r3 = row("t-3", "iss-3", "todo");
        r3.issue_updated_at = Some("2026-11-05T00:00:00Z".into());
        let rows = vec![r1, r2, r3];
        let board = build_issue_board(&tasks, &rows, true).unwrap();
        let ids: Vec<&str> = board.issues.iter().map(|c| c.issue_id.as_str()).collect();
        // iss-1（updated 11-15）→ iss-3（updated 11-05）→ iss-2（全缺失，末尾）。
        assert_eq!(ids, vec!["iss-1", "iss-3", "iss-2"]);
    }

    #[test]
    fn unknown_or_missing_category_drops_card_without_ui_outlet() {
        // 闭集外（含旧拼写 canceled）/ 缺失 category：卡不进 issues，也不落 direct 区。
        let tasks = vec![
            task("t-1", Some("iss-1"), "queued"),
            task("t-2", Some("iss-2"), "queued"),
            task("t-3", Some("iss-3"), "queued"),
        ];
        let rows = vec![
            row("t-1", "iss-1", "canceled"),
            row("t-2", "iss-2", "weird_state"),
        ];
        let board = build_issue_board(&tasks, &rows, true).unwrap();
        assert!(board.issues.is_empty());
        assert!(board.direct_tasks.is_empty(), "闭集外不落直接任务区");
    }

    #[test]
    fn kind_prefers_active_or_queued_task() {
        let mut terminal = task("t-done", Some("iss-1"), "completed");
        terminal.kind = Some("test".into());
        let mut active = task("t-run", Some("iss-1"), "running");
        active.kind = Some("dev".into());
        let rows = vec![
            row("t-done", "iss-1", "in_progress"),
            row("t-run", "iss-1", "in_progress"),
        ];
        let board = build_issue_board(&[terminal.clone(), active], &rows, true).unwrap();
        assert_eq!(board.issues[0].kind.as_deref(), Some("dev"));

        // 卡内全终态 → 终态快照。
        let rows2 = vec![row("t-done", "iss-1", "done")];
        let board = build_issue_board(&[terminal], &rows2, true).unwrap();
        assert_eq!(board.issues[0].kind.as_deref(), Some("test"));
    }
}

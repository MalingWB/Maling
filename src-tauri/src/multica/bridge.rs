//! multica lifecycle 桥接（开发设计 2.5 / 4.3）。
//!
//! 订阅 `RuntimeLifecycleBus`，把本地会话 lifecycle 事件转译为 multica 终态上报：
//! - `NodeCompleted`：读 `worker-ref.json` 采 ACP session_id → `pin_task_session` + 落
//!   `remote_task_conversations`（断点续跑依据）；session 变更才写（避免每节点重复 pin）。
//!   **M5-cf/M5-cg：节点成功边界兼作阶段性交付上送触发**（`push_workflow_completion_snapshot`，
//!   **仅 workflow 模式**）——工作流图的节点回合只产生本事件（`AcpTurnFinished` 是会话 prompt
//!   层事件，图节点不经过），中段上送必须挂这里。产出资格已在装配侧按节点身份门禁
//!   （sink / 标记节点才收到产出协议），上送侧再按装配时同源记录的指定节点集会籍门禁
//!   （M5-cj `designated_output_nodes`，fail-closed）；快照与 Success 终态的 completion_output
//!   写入均经写序队列（M5-cj：事件回调入队、单消费者顺序执行）；auto 的最终交付
//!   由 `/complete` 终态路径携带（无中段推送）。
//! - `RunCompleted`：按 `RunOutcome` 穷举上报（Success→complete（complete 送达后再用 PAT 把关联
//!   issue 流转到 done，接入方案 D2）+ completed 历史记 `completed` / Failure→fail + 历史记 `failed`
//!   / Killed→fail(timeout)，agent 真死；cancel 路径皆经 run_pause→Paused 从不产生 Killed，故无需
//!   cancel-detection 上下文消歧）。**M5-bp（开发设计 §12.55）：direct 模式 + issue 关联的 Success
//!   改为 completion-output 块门控**——最终回复提不出块 → 扣留完成（不上报终态、保留
//!   active_runs/task_conversations，远端保持 running 供对话继续）；非 direct / 非 issue 维持原
//!   fail-open 路径。无在飞映射的 Success 事件仅在 project/task/run 唯一命中已完成的 issue 任务时，
//!   才补写追问的 `completion-output`，不写 status（`relay_late_completion_output`）。
//! - `AcpTurnFinished`：Direct 后续追问在同一 attempt 内收尾、**不产生新的 RunCompleted**——
//!   M5-bp 起该事件兼作门控的 turn 级触发：命中在飞 direct+issue 任务且最终回复带块 → 完成路径
//!   （complete + issue done + finalize）；在飞但不属门控（workflow/auto/非 issue）→ 交 run 收尾
//!   路径负责；无在飞映射（任务已终态）→ `relay_late_completion_output` 迟到补发（同一补写通道，
//!   PUT 幂等覆盖；Failed/Cancelled 无交付语义不上报）。
//! - `RunPaused`/`InterventionRequested`：**绝对不上报终态**（multica 继续 running，本地处理
//!   elicitation/permission，开发设计 2.5 Paused 盲区）。
//!
//! 归属：在飞与迟到补写均按事件的 project/task/run 匹配唯一来源。
//! HTTP 调用经 `tauri::async_runtime::spawn` 异步执行（订阅器回调在 runtime 热路径，不可阻塞）。

use std::sync::{Arc, OnceLock};

use gold_band::app::{AcpTurnOutcome, App, RuntimeLifecycleEvent};
use gold_band::config::{RemoteCompletedTask, RemoteTranscriptOrigin, StateConfig};
use gold_band::domain::{PauseReason, RunOutcome};
use gold_band::memory::MemoryService;
use gold_band::runtime::WorkerRefState;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tracing::{debug, info, warn};

use crate::multica::client::{MulticaClient, ReportDpmsStoryRequest};
use crate::multica::config::{get_pat, multica_base_url, multica_settings};
use crate::multica::error::MulticaError;
use crate::multica::handoff;
use crate::multica::loop_::WorkspaceSync;
use crate::multica::state::{
    ActiveRemoteRun, DPMS_PRODUCT_MEMORY_KEY, DPMS_STORY_MEMORY_KEY, MulticaRuntimeState,
    SharedMulticaState, UnresolvedRunSource,
};
use crate::remote::{REMOTE_SOURCE_SETTINGS_UPDATED_EVENT, REMOTE_TASKS_UPDATED_EVENT};
use crate::state::{DesktopContext, DesktopState};

/// 通知前端远程任务状态已变更（事件常量定义在通用层 `remote` 模块，前端 sidebar 监听 →
/// 触发当前 workspace 的看板与执行摘要独立刷新）。
///
/// 语义 = **任务生命周期**（claim/start/complete/fail/cancel、取消检测作废）。由 bridge 终态上报与
/// loop 取消检测 emit。连接态/工作空间绑定变更走 [`emit_remote_source_settings_updated`]。
///
/// 载荷为空——前端按「全量 re-fetch sidebar」处理（照搬 `emit_agent_registry_updated` 的 unit 载荷模式，
/// 避免在事件里组装部分 VM）。
pub(crate) fn emit_remote_tasks_updated<R: Runtime>(app_handle: &AppHandle<R>) {
    let _ = app_handle.emit(REMOTE_TASKS_UPDATED_EVENT, ());
}

/// 通知前端远程来源设置/连接态已变更（任务列表 + 设置页 re-fetch；连接/断开/保存配置/工作空间绑定 CRUD）。
///
/// 语义 = **配置层变更**（非任务生命周期）。connect/disconnect/save/workspace CRUD 统一 emit；
/// 任务列表（`connected` 与已绑定工作空间均受影响）与设置页都订阅 → 任一处改动两端同步 re-fetch，
/// 杜绝「绑定发生在任务列表弹窗、设置页显示旧数据」之类的跨视图不一致。
pub(crate) fn emit_remote_source_settings_updated<R: Runtime>(app_handle: &AppHandle<R>) {
    let _ = app_handle.emit(REMOTE_SOURCE_SETTINGS_UPDATED_EVENT, ());
}

// ── 纯函数（可单测）──────────────────────────────────────────────────────────

/// 终态动作（`RunOutcome` → 上报决策，开发设计 2.5 终态 4 分支表）。
enum TerminalAction {
    /// 成功 → `complete(output, session_id, work_dir)`。
    Complete {
        output: String,
        session_id: Option<String>,
        work_dir: Option<String>,
    },
    /// 失败 → `fail(error, failure_reason)`（reason=agent_error，resume-unsafe，用户 rerun）。
    Fail { error: String, reason: String },
}

/// 作废 remote task 对应的本地 run（取消检测 / 启动 reconcile 共用，开发设计 4.4）。
///
/// 调用方已经按连接及执行身份移除远端映射，并保留本地启动占位直到这里返回。
/// 这里只停对应本地 run，不上报终态、不写历史，也不按 remote ID 再次删除索引。
///
/// ACP 取消按 `(local_task_id, local_run_id)` **定点**（run 级）：单任务收尾不得波及同工作区
/// 其他会话/任务的活动 ACP 会话（workspace 级 `cancel_all_active_acp_attempts_best_effort`
/// 仅用于应用关闭/全局恢复，不可复用到 task 级生命周期）。
pub(crate) fn teardown_active_run(workspace_app: &App, local_task_id: &str, local_run_id: &str) {
    let _ = workspace_app.run_pause(local_task_id, local_run_id, PauseReason::ProcessInterrupted);
    workspace_app.cancel_active_acp_attempts_for_run_best_effort(local_task_id, local_run_id);
}

/// 按 `RunOutcome` 分类终态动作（纯函数，开发设计 2.5 终态表）。
fn classify_terminal(
    outcome: RunOutcome,
    node_label: &str,
    session_id: Option<&str>,
    work_dir: Option<&str>,
) -> TerminalAction {
    match outcome {
        RunOutcome::Success => TerminalAction::Complete {
            output: node_label.to_string(),
            session_id: session_id.map(str::to_string),
            work_dir: work_dir.map(str::to_string),
        },
        RunOutcome::Failure => TerminalAction::Fail {
            error: node_label.to_string(),
            reason: "agent_error".to_string(),
        },
        RunOutcome::Killed => TerminalAction::Fail {
            error: node_label.to_string(),
            // Killed = agent 进程真死（cancel 路径皆经 run_pause→Paused，从不产生 Killed，
            // 故无需「cancel-detection 上下文」消歧）。timeout 为 resume-safe，server 可 auto-retry。
            reason: "timeout".to_string(),
        },
    }
}

// ── M5-bp：direct 模式完成门控（开发设计 §12.55）──────────────────────────────

/// M5-bp 门控判定（纯函数）：在飞任务是否属 direct 模式 + issue 关联。
///
/// 两个维度都取自 `ActiveRemoteRun` 快照（lifecycle 事件不携带）：`run_mode`（发送时
/// `ConversationCreateInputVm.run_mode`）与 `issue_id`（claim 响应）。issue 空/纯空白视同非 issue
/// （与非 issue 来源任务的过滤惯例一致——协议块也不注入它们，无门控依据）。
fn is_gated_direct_issue_run(run: &ActiveRemoteRun) -> bool {
    run.run_mode == crate::multica::state::REMOTE_RUN_MODE_DIRECT
        && run
            .issue_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

/// M5-cf/M5-cg 阶段性上传作用域（纯函数）：**workflow 模式** + issue 关联的 run 走节点成功
/// 边界即时上送。M5-cg 起 auto 退出中段推送——动态图的「最后一个节点」在叶子启动时不可判定
/// （图运行时生长），产出侧只能把验收节点指定为收尾产出者，其块随 `/complete` 终态路径整体
/// 携带，中段逐叶上送会让下游读到无交付语义的中间产物。direct 任务不经此通道（完成门控 +
/// 终态补交的既有语义不变）；非 issue 任务无 issue 可写，同样不进。issue 空/纯空白视同非
/// issue（与门控判定的过滤惯例一致）。
fn is_workflow_issue_run(run: &ActiveRemoteRun) -> bool {
    run.run_mode == crate::multica::state::REMOTE_RUN_MODE_WORKFLOW
        && run
            .issue_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

/// M5-bp 决策点 1（run 收尾）的门控决策（纯函数）。
///
/// `block` = 从最终 assistant 回复提取的 `completion-output` 围栏块（提取动作含磁盘读，
/// 由调用方完成后传入——本函数只做无 IO 的分支决策，便于单测穷举）。
enum DirectCompletionDecision {
    /// 门控命中 + 块在 → complete（output = 块内容，即交付摘要；node_label 无下游语义）。
    Complete(String),
    /// 门控命中 + 无块 → 扣留完成：不上报终态、保留 active_runs/task_conversations，
    /// 远端保持 running（用户可继续对话推进，块出现后由 turn 收尾或下次 run 收尾完成）。
    Withhold,
    /// 非门控（非 direct / 非 issue）→ 既有 fail-open 路径（run 终态驱动完成，块尽力附带不门控）。
    Passthrough,
}

fn decide_run_completion(run: &ActiveRemoteRun, block: Option<String>) -> DirectCompletionDecision {
    if !is_gated_direct_issue_run(run) {
        return DirectCompletionDecision::Passthrough;
    }
    match block {
        Some(block) => DirectCompletionDecision::Complete(block),
        None => DirectCompletionDecision::Withhold,
    }
}

/// 终态交付的 M5-cj 会籍门禁（纯函数，可单测）。
///
/// workflow/auto 的 issue run 最终交付只认**获准节点**产出的块——装配侧判定 Final/Staged 时
/// 已记入 run 级 `designated_output_nodes`（auto 验收叶 = Final，终态 `/complete` 是其唯一
/// 交付通道，见 [`is_workflow_issue_run`] 测试注释）。终态节点无会籍（Prohibited / 未过解析器）
/// 却扫出块（格式模仿 / 引用前文）→ 剥离：字段不发送，multica 保留 issue 现值——与中段快照
/// 门禁（[`push_workflow_completion_snapshot`]）同判据同口径，堵住「终态路径绕过会籍」的旁路。
/// 非 issue 不门：scan 未执行、block 恒 None，且 server 对非 issue 任务静默忽略该字段。
fn gate_terminal_completion_output(
    has_issue: bool,
    designated: bool,
    block: Option<String>,
) -> Option<String> {
    if has_issue && !designated {
        return None;
    }
    block
}

/// 从 `WorkerRefState` 提取 ACP session_id + work_dir（断点续跑依据）。
///
/// `continue_ref.acpSessionId` 为 session_id，`continue_ref.cwd` 为 work_dir；缺失/空 → None。
fn extract_session(state: &WorkerRefState) -> Option<(String, String)> {
    let cont = state.continue_ref.as_ref()?;
    let session_id = cont.get("acpSessionId")?.as_str()?.to_string();
    if session_id.is_empty() {
        return None;
    }
    let work_dir = cont
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Some((session_id, work_dir))
}

/// 从 `attempt_dir/worker-ref.json` 读 session_id + work_dir（磁盘薄封装）。
fn read_worker_ref_session(attempt_dir: &str) -> Option<(String, String)> {
    let path = std::path::Path::new(attempt_dir).join("worker-ref.json");
    let data = std::fs::read(&path).ok()?;
    let state: WorkerRefState = serde_json::from_slice(&data).ok()?;
    extract_session(&state)
}

// ── 订阅器 ────────────────────────────────────────────────────────────────────

/// 构造 multica lifecycle 订阅器（注册于 `register_lifecycle_subscribers`）。
///
/// 回调在 runtime 热路径——只做轻量
/// 归属查找，命中 multica 在飞任务后 `spawn` 异步 HTTP（pin/complete/fail）。
pub fn create_multica_subscriber(
    app_handle: AppHandle,
) -> Arc<
    dyn Fn(gold_band::app::observability::TranscriptDelivery, RuntimeLifecycleEvent) + Send + Sync,
> {
    Arc::new(move |delivery, event| {
        match event {
            RuntimeLifecycleEvent::NodeCompleted {
                project_id,
                task_id,
                run_id,
                node_id,
                attempt_dir,
                outcome,
                ..
            } => {
                let Ok(Some((remote_task_id, run))) =
                    lookup_active_run(&app_handle, delivery, &project_id, &task_id, &run_id)
                else {
                    return; // 非 multica 在飞任务（本地普通 run）→ 不处理。
                };
                // M5-cf/M5-cg：节点成功边界即时上送阶段性快照（workflow + issue run；失败/
                // 取消节点无交付语义）。M5-cj 写序：快照在**事件回调内同步入队**（= 事件序），
                // 由 completion_output 顺序消费者执行——旧实现 spawn 后与 /complete 并发飞
                // HTTP，早节点的 stalled PUT 可晚于终态写入落地，服务端后写胜 → 过期内容
                // 永久驻留（run 已终态无后续写入自愈）。入队是纯 channel send，回调热路径
                // 仍只做轻量工作。入队侧 workflow+issue 预过滤（run 在手）——auto/direct 的
                // 成功节点不产生死 job；执行侧门禁仍是权威判定（预过滤与执行之间 run 可能
                // 被 cancel，队列残留作业须由执行侧拒绝）。
                if outcome == NODE_COMPLETED_OUTCOME_SUCCESS && is_workflow_issue_run(&run) {
                    enqueue_completion_output_job(CompletionOutputJob::Snapshot {
                        run: run.clone(),
                        node_id: node_id.clone(),
                        attempt_dir: attempt_dir.clone(),
                    });
                }
                // pin 路径不写 completion_output（session 采集是断点续跑关键路径），保持旁路
                // spawn：不参与写序，也不被写序阻塞。
                let app_handle = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    handle_node_completed(
                        app_handle.clone(),
                        remote_task_id,
                        run.clone(),
                        attempt_dir.clone(),
                        outcome,
                    )
                    .await;
                });
            }
            RuntimeLifecycleEvent::RunCompleted {
                project_id,
                task_id,
                run_id,
                outcome,
                node_label,
                node_id,
                attempt_dir,
                ..
            } => {
                let Ok(active) =
                    lookup_active_run(&app_handle, delivery, &project_id, &task_id, &run_id)
                else {
                    return;
                };
                let Some((remote_task_id, run)) = active else {
                    // 无在飞映射的本地 run：绝大多数是普通本地任务；唯一需要处理的例外是
                    // 「multica 任务终态后的追问 run」——首 run fail-open 标 done 时可能没
                    // 提出交付说明，用户追问后 agent 补交。反查 completed 历史含 state.json
                    // 磁盘读，故整体移入 spawn 异步执行（订阅器回调在热路径，不可阻塞）；
                    // Failure/Killed 无补发语义，不进 spawn。
                    if outcome == RunOutcome::Success {
                        let app_handle = app_handle.clone();
                        tauri::async_runtime::spawn(async move {
                            relay_late_completion_output(
                                app_handle,
                                &project_id,
                                &task_id,
                                &run_id,
                                attempt_dir.as_deref(),
                            )
                            .await;
                        });
                    }
                    return;
                };
                match outcome {
                    // Success 的 `/complete` 携带 completion_output（与服务端该字段同事务），
                    // 必须与快照写入同序（M5-cj 写序）：事件回调内同步入队——事件序上
                    // RunCompleted 晚于全部 NodeCompleted 快照，FIFO 消费保终态内容最后落定。
                    RunOutcome::Success => {
                        enqueue_completion_output_job(CompletionOutputJob::CompleteRun {
                            remote_task_id,
                            run,
                            node_label,
                            node_id,
                            attempt_dir,
                        });
                    }
                    // Failure/Killed 不写 completion_output（fail 上报），无写序诉求——
                    // 保持旁路 spawn，不被写序队列阻塞。
                    _ => {
                        let app_handle = app_handle.clone();
                        tauri::async_runtime::spawn(async move {
                            handle_run_failed(
                                app_handle,
                                remote_task_id,
                                run,
                                node_label,
                                outcome,
                                attempt_dir,
                            )
                            .await;
                        });
                    }
                }
            }
            RuntimeLifecycleEvent::AcpTurnFinished {
                project_id,
                task_id,
                run_id,
                outcome,
                batch_progress,
                attempt_dir,
                ..
            } => {
                // Failed/Cancelled 无交付语义。
                if outcome != AcpTurnOutcome::Completed {
                    return;
                }
                // Direct 排队的多条追问逐条触发 turn 事件，中间态 turn（batch_continues=true，
                // 后面还有排队 prompt）不是「最终回复」——此时提取的块可能是中间产物，跳过
                // 门控也跳过补发（终态 turn / run 收尾会再判）。
                if batch_progress.continues {
                    return;
                }
                // M5-bp 决策点 2：命中在飞 direct+issue 任务（含被扣留完成的）→ turn 收尾门控。
                // Direct 后续追问在同一 attempt 内收尾、不产生新的 RunCompleted，被扣留的任务
                // 只能靠本事件补判完成。
                let Ok(active) =
                    lookup_active_run(&app_handle, delivery, &project_id, &task_id, &run_id)
                else {
                    return;
                };
                if let Some((remote_task_id, run)) = active {
                    // 仅 direct 门控：工作流/自动编排的节点回合不经过会话 prompt 层（无本事件），
                    // 其阶段性上送挂在 NodeCompleted 边界（见上方 NodeCompleted 臂）。
                    let app_handle = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        handle_turn_completion_gate(app_handle, remote_task_id, run, attempt_dir)
                            .await;
                    });
                    return;
                }
                // 无在飞映射（任务已终态 / 普通本地会话）：M5-bl/bn 迟到补发——按 completed
                // 历史反查，在飞任务天然不在历史里。事件逐消息触发，反查含磁盘读故移入 spawn。
                let app_handle = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    relay_late_completion_output(
                        app_handle,
                        &project_id,
                        &task_id,
                        &run_id,
                        attempt_dir.as_deref(),
                    )
                    .await;
                });
            }
            // RunPaused / InterventionRequested / NodeStarted：不上报终态。
            _ => {}
        }
    })
}

/// 按事件的完整本地身份反查唯一在飞任务（锁内 clone 后释放）。
fn lookup_active_run<R: Runtime>(
    app: &AppHandle<R>,
    delivery: gold_band::app::observability::TranscriptDelivery,
    local_project_id: &str,
    local_task_id: &str,
    local_run_id: &str,
) -> Result<Option<(String, ActiveRemoteRun)>, UnresolvedRunSource> {
    let shared = shared_multica_state(app).ok_or(UnresolvedRunSource)?;
    let guard = MulticaRuntimeState::lock_degraded(&shared).ok_or(UnresolvedRunSource)?;
    Ok(guard
        .find_active_run_by_local(local_project_id, local_task_id, local_run_id)?
        .map(|(id, run)| {
            let mut run = run.clone();
            // Restrict this event job, not the canonical claim.
            if delivery == gold_band::app::observability::TranscriptDelivery::LocalOnly {
                run.transcript_delivery = delivery;
            }
            (id.clone(), run)
        }))
}

/// 原子「映射复验 + 认领」完成路径（M5-bp 双事件竞态守卫 + M5-cj，语义见
/// `MulticaRuntimeState::begin_completion_for_run`）。
///
/// 映射不可读时无法确认来源，不认领完成。
fn begin_completion_for_run<R: Runtime>(
    app: &AppHandle<R>,
    remote_task_id: &str,
    run: &ActiveRemoteRun,
) -> bool {
    shared_multica_state(app)
        .and_then(|shared| {
            shared.lock().ok().map(|mut guard| {
                guard.begin_completion_for_run(
                    remote_task_id,
                    &run.local_project_id,
                    &run.local_task_id,
                    &run.local_run_id,
                )
            })
        })
        .unwrap_or(false)
}

// MockRuntime has no desktop completion queue. Exercise the same event lookup and
// terminal jobs synchronously, so tests can verify the final HTTP destination.
#[cfg(test)]
pub(crate) async fn deliver_test_terminal<R: Runtime>(
    app: &AppHandle<R>,
    event: RuntimeLifecycleEvent,
) {
    let RuntimeLifecycleEvent::RunCompleted {
        project_id,
        task_id,
        run_id,
        outcome,
        node_label,
        node_id,
        attempt_dir,
        ..
    } = event
    else {
        panic!("expected a terminal event")
    };
    let (remote, run) = lookup_active_run(app, Default::default(), &project_id, &task_id, &run_id)
        .expect("unique execution")
        .expect("active remote execution");
    if outcome == RunOutcome::Success {
        execute_complete_run(app, &remote, run, node_label, &node_id, attempt_dir).await;
    } else {
        handle_run_failed(app.clone(), remote, run, node_label, outcome, attempt_dir).await;
    }
}

// ── 异步处理（spawn 内执行）────────────────────────────────────────────────────

/// Only claim writes the checkpoint. A worker may be in a worktree, and a late node
/// may refer to an already migrated parent; a pin can only update its session ID.
fn pin_checkpoint(
    state: &mut StateConfig,
    remote: &str,
    run: &ActiveRemoteRun,
    origin: Option<&RemoteTranscriptOrigin>,
    session_id: &str,
) -> bool {
    let Some(checkpoint) = state
        .remote_task_conversations
        .as_mut()
        .and_then(|m| m.get_mut(remote))
    else {
        return false;
    };
    if checkpoint.local_task_id != run.local_task_id
        || checkpoint.local_run_id != run.local_run_id
        || checkpoint.session_id.as_deref() == Some(session_id)
        || checkpoint.owner.as_ref().is_some_and(|owner| {
            Some(&owner.origin) != origin
                || owner.workspace_id != run.workspace_id
                || owner.project_id != run.local_project_id
                || run.issue_id != owner.issue_id
        })
    {
        return false;
    }
    checkpoint.session_id = Some(session_id.to_owned());
    true
}

/// NodeCompleted：采 session_id → 变更则 pin + 落 task_conversations。M5-cm 起节点成功边界
/// 兼任 DPMS 早回写钩子（workflow/auto 的 DPMS 创建节点成功即回写，不等终态）。
async fn handle_node_completed(
    app: AppHandle,
    remote_task_id: String,
    run: ActiveRemoteRun,
    attempt_dir: String,
    outcome: String,
) {
    // M5-cm 早回写（节点成功边界）：故事已写任务记忆即回写，平台立即可见。失败/取消节点无
    // 产出语义不触发；与 pin 逻辑相互独立（worker-ref 未就绪不阻断回写），守卫+去重在
    // [`report_dpms_story_if_changed`] 内。direct 任务同 turn 也有 turn 边界钩子，重复触发由
    // `confirmed_dpms_report` 去重吸收。
    if outcome == NODE_COMPLETED_OUTCOME_SUCCESS
        && let (Some(context), Some(shared)) = (desktop_context(&app), shared_multica_state(&app))
    {
        report_dpms_story_if_changed(&context, &shared, &remote_task_id, &run).await;
    }
    let Some((session_id, work_dir)) = read_worker_ref_session(&attempt_dir) else {
        return; // worker-ref 未就绪/非 ACP 节点 → 跳过。
    };
    let (Some(context), Some(shared)) = (desktop_context(&app), shared_multica_state(&app)) else {
        return;
    };
    let origin = crate::multica::transcript::origin(&context.config);
    // Validate the captured execution again after any asynchronous node work.
    let changed = match context.app().with_state(|state| {
        let current = shared.lock().is_ok_and(|runtime| {
            runtime
                .active_runs
                .get(&remote_task_id)
                .is_some_and(|live| live.same_execution(&run) && live.started_at == run.started_at)
        });
        let changed =
            current && pin_checkpoint(state, &remote_task_id, &run, origin.as_ref(), &session_id);
        (changed, changed)
    }) {
        Ok(c) => c,
        Err(e) => {
            warn!(%e, "multica pin: state rmw failed");
            return;
        }
    };
    if !changed {
        return; // session 未变 → 无需 pin。
    }
    let Some(client) = multica_client(&context) else {
        return;
    };
    let work_dir_ref = if work_dir.is_empty() {
        None
    } else {
        Some(work_dir.as_str())
    };
    if let Err(e) = client
        .pin_task_session(&remote_task_id, &session_id, work_dir_ref)
        .await
    {
        warn!(task = %remote_task_id, %e, "multica pin_task_session failed (ignored; next node retries)");
    }
    // session 已落盘 + pin 上报 → 通知前端刷新（远程任务进入 running / 续跑上下文就绪）。
    emit_remote_tasks_updated(&app);
}

/// RunCompleted 终态上报（M5-cj 拆分）：Success → [`execute_complete_run`]（写序队列消费者，
/// `/complete` 携带 completion_output，与服务端该字段同事务、后写胜，multica C6 改造 2026-10；
/// 从 `attempt_dir` 的 acp.timeline 投影 assistant 回复，direct 门控与工作流采集双口径，见
/// [`handoff::attempt_completion_scan`]）；Failure/Killed → [`handle_run_failed`]（不写
/// completion_output，无写序诉求）。`complete_task` 送达后另用码灵 PAT 把关联 issue 流转到
/// `done`（接入方案 D2：码灵作为中介，纯状态流转）。
///
/// **M5-bp（开发设计 §12.55）**：direct 模式 + issue 关联的 Success 由 completion-output 块
/// **门控**——无块 → 扣留完成（不上报、不 finalize，远端保持 running 供对话继续，块出现后由
/// turn 收尾补判）。工作流等非 direct 路径不门控，交付说明只认块（M5-ce，开发设计 §12.73：
/// attempt 全部 assistant 消息倒序找块；提不出 → 字段不发送，issue 现值保留）。
async fn execute_complete_run<R: Runtime>(
    app: &AppHandle<R>,
    remote_task_id: &str,
    run: ActiveRemoteRun,
    node_label: String,
    node_id: &str,
    attempt_dir: Option<String>,
) {
    // 执行时映射复验（M5-cj）：入队（事件回调）到执行（消费者）之间隔着前序作业的 HTTP，
    // 同 turn 的收尾门控（AcpTurnFinished 旁路 spawn）可在等待期间完成并 finalize 同一任务
    // （active_runs 已清）。事件时快照不回头，此处按 project/task/run 和 remote task 重查在飞
    // 映射：映射已落 = 他方已终态收尾 → 本作业整体退出（终态上报/历史/刷新均由认领方完成），
    // 防对已终态任务二次 complete。复验后、认领前的窗口仍由 begin_completion 兜底。
    let mapping_alive = shared_multica_state(app).is_some_and(|shared| {
        MulticaRuntimeState::lock_degraded(&shared).is_some_and(|guard| {
            guard
                .find_active_run_by_local(
                    &run.local_project_id,
                    &run.local_task_id,
                    &run.local_run_id,
                )
                .is_ok_and(|found| found.is_some_and(|(id, _)| id == remote_task_id))
        })
    });
    if !mapping_alive {
        info!(task = %remote_task_id, "multica complete-run job skip: run already finalized");
        return;
    }
    let Some(context) = desktop_context(app) else {
        return;
    };
    let (session_id, work_dir) = current_session(context.app(), remote_task_id);
    let Some(client) = multica_client(&context) else {
        return;
    };
    // Success 的终态动作（classify_terminal Success 分支内联：output = node_label，无下游语义）。
    let output = node_label;
    // 采集只在 issue 关联存在时进行（direct 门控判定 ⊆ issue 非空；工作流附带也仅 issue
    // 维度生效——server 对非 issue 任务静默忽略该字段）——非 issue 任务不做这次大文件
    // （acp.timeline）读，行为对齐旧实现。
    let issue = run.issue_id.as_deref().filter(|s| !s.trim().is_empty());
    let scan = match (issue.is_some(), attempt_dir.as_deref()) {
        (true, Some(dir)) => handoff::attempt_completion_scan(dir),
        _ => handoff::AttemptCompletionScan::default(),
    };
    match decide_run_completion(&run, scan.final_probe.block.clone()) {
        DirectCompletionDecision::Withhold => {
            // 扣留完成：不上报终态、不 finalize（保留 active_runs / task_conversations），
            // 远端保持 running——用户继续对话推进任务，块出现后由 turn 收尾（决策点 2）
            // 补判完成。心跳在续，server sweeper 不会误杀 running。
            log_completion_gate_miss(remote_task_id, "run finished", &scan.final_probe);
            return;
        }
        DirectCompletionDecision::Complete(block) => {
            // 门控命中 + 块在：完成路径（output = 块内容即交付摘要）。同一终 turn 会并发触发
            // turn 收尾（AcpTurnFinished 旁路 spawn），认领守卫保证完成路径单飞；原子「映射
            // 复验 + 认领」失败 = turn 收尾先到（认领占用中）或已完成（映射已清）→ 本路径
            // 整体退出（finalize 由认领方负责）。
            if !begin_completion_for_run(app, remote_task_id, &run) {
                return;
            }
            complete_remote_task(
                app,
                &client,
                remote_task_id,
                &run,
                &block,
                Some(block.as_str()),
                session_id.as_deref(),
                work_dir.as_deref(),
            )
            .await;
        }
        DirectCompletionDecision::Passthrough => {
            // 工作流/auto/非 issue：既有 fail-open 路径——run 终态驱动完成，不门控。
            // 交付说明只认块（multica C6 改造清单 §2.1）：attempt 全部 assistant 消息
            // 倒序找块（收尾节点带 JSON 输出验证时最后一条消息是裁决 JSON、块在它
            // 之前）；提不出 → 字段不发送（multica 保留 issue 现值），near-miss 可观测、
            // 终态后补交通道可恢复。
            //
            // M5-cj 终态会籍门禁：issue run 只上送**获准节点**（Final/Staged，装配侧记入
            // run 级 designated_output_nodes）扫出的块——无会籍终态节点（Prohibited / 图
            // 异常收尾）的块属格式模仿/引用，剥离不上送；auto 的交付唯一通道在此，不门禁
            // 则资格集对 auto 形同虚设。与中段快照门禁同判据（is_designated_output_node）。
            if let (Some(issue), Some(_)) = (issue, attempt_dir.as_deref()) {
                log_workflow_completion_delivery(remote_task_id, issue, &scan.attempt_probe);
            }
            let designated = shared_multica_state(app).is_some_and(|shared| {
                MulticaRuntimeState::lock_degraded(&shared).is_some_and(|guard| {
                    guard.is_designated_output_node(&run.local_run_id, node_id)
                })
            });
            let scanned_block = scan.attempt_probe.block;
            let stripped = issue.is_some() && !designated && scanned_block.is_some();
            let completion_output =
                gate_terminal_completion_output(issue.is_some(), designated, scanned_block);
            if stripped {
                info!(
                    task = %remote_task_id,
                    node = %node_id,
                    "multica completion-output: terminal block from undesignated node stripped (issue value preserved)"
                );
            }
            complete_remote_task(
                app,
                &client,
                remote_task_id,
                &run,
                &output,
                completion_output.as_deref(),
                session_id.as_deref(),
                work_dir.as_deref(),
            )
            .await;
        }
    }
    // M5-cm 终态兜底回写：早回写已覆盖中途创建，此处兜底「最后一轮才写记忆」与「中途回写
    // 网络失败」。放在 finalize（清 active_runs）之前——run 仍在飞，去重与「已收尾不再补发」
    // 判定都成立；扣留（Withhold）分支提前 return，非终态、由 turn 边界钩子负责。
    if let Some(shared) = shared_multica_state(app) {
        report_dpms_story_if_changed(&context, &shared, remote_task_id, &run).await;
    }
    finalize_terminal(app, remote_task_id, &run, PendingUpdate::ClearOnSuccess);
    // 远程任务终态（complete/fail）已上报 + 本地索引已清 → 通知前端刷新 sidebar。
    emit_remote_tasks_updated(app);
}

/// Failure/Killed 终态失败路径（原 run 收尾 Fail 分支拆出，M5-cj）：fail 上报 + failed 历史 +
/// 通知刷新。终态表（Failure→agent_error / Killed→timeout）仍以 [`classify_terminal`] 为单一
/// 真源。不写 completion_output（无交付语义）→ 不进写序队列，事件回调旁路 spawn 即可。
async fn handle_run_failed<R: Runtime>(
    app: AppHandle<R>,
    remote_task_id: String,
    run: ActiveRemoteRun,
    node_label: String,
    outcome: RunOutcome,
    attempt_dir: Option<String>,
) {
    let TerminalAction::Fail { error, reason } =
        classify_terminal(outcome, &node_label, None, None)
    else {
        return; // 不可达：订阅器只对 Failure/Killed 分支路由到此。
    };
    // 执行记录终态：登记最后一次用量刷新 → 落 error 行 → 排空，然后才上报 fail。
    // 这样 multica 侧先看到完整执行记录、再看到任务失败。
    if let Some(attempt_dir) = attempt_dir.as_deref() {
        crate::multica::transcript::accumulate_usage(
            run.transcript_delivery,
            &app,
            &run.local_project_id,
            &run.local_task_id,
            &run.local_run_id,
            attempt_dir,
        );
    }
    crate::multica::transcript::report_error(
        run.transcript_delivery,
        &app,
        &run.local_project_id,
        &run.local_task_id,
        &run.local_run_id,
        &error,
    );
    crate::multica::transcript::finish_run(
        run.transcript_delivery,
        &app,
        &run.local_project_id,
        &run.local_task_id,
        &run.local_run_id,
        crate::multica::transcript::DRAIN_TIMEOUT,
    )
    .await;
    let Some(context) = desktop_context(&app) else {
        return;
    };
    let Some(client) = multica_client(&context) else {
        return;
    };
    if let Err(e) = client.fail_task(&remote_task_id, &error, &reason).await {
        warn!(task = %remote_task_id, %e, "multica fail_task failed");
    }
    // M5-cl 建立失败路径回写；M5-cm 改走统一入口：角色可能已在失败前创建需求并写入记忆，
    // 链接事实照样要落（端点无任务状态前置校验）；fail_task 失败不影响（回写幂等，rerun 载荷
    // 收敛）。finalize（清 active_runs）之前执行，去重与「已收尾不再补发」判定成立。
    if let Some(shared) = shared_multica_state(&app) {
        report_dpms_story_if_changed(&context, &shared, &remote_task_id, &run).await;
    }
    finalize_terminal(&app, &remote_task_id, &run, PendingUpdate::AddOnFailure);
    emit_remote_tasks_updated(&app);
}

/// `complete_task` 送达的公共完成路径（M5-bp 起三处共用：run 收尾门控命中 / run 收尾 fail-open /
/// turn 收尾门控命中——同一完成语义不得有多份实现）。
///
/// `completion_output` 随 `/complete` 同事务上送（multica C6 改造：完成与写输出单请求、后写胜；
/// 超长 400 由 client 内「立即降级去字段重发」兜底，任务必须完成）。None = 无可附交付说明
/// （键缺席，不动 issue 现值）。`complete_task` 失败仅 warn（server 未收到 complete，调用方
/// 的 finalize 语义不变）。
///
/// **码灵对 issue 状态零写入**（看板 issue 化）：issue 的 done 聚合与回退由 Multica 服务端在
/// complete 事务提交后独立完成（`HasActiveDeliveryTaskForIssue` 判定），码灵不再发
/// `PUT /api/issues/{id}` 盲写 done——多任务 issue 被过早置 done 的根源即此盲写。
/// M5-cl 曾在此内联 DPMS 回写（issue done 之后顺带）；M5-cm 起回写提前到产出边界（节点成功/
/// turn 边界）并由各终态路径在 finalize 前兜底调用 [`report_dpms_story_if_changed`]——故事链接
/// 事实独立于任务终态上报，不再挂在 complete 之后。
async fn complete_remote_task<R: Runtime>(
    app: &AppHandle<R>,
    client: &MulticaClient,
    remote_task_id: &str,
    run: &ActiveRemoteRun,
    output: &str,
    completion_output: Option<&str>,
    session_id: Option<&str>,
    work_dir: Option<&str>,
) {
    // 执行记录：先排空消息与累计用量，再上报 complete——multica 侧看到的顺序才是
    // 「执行记录完整 → 任务完成」（协议允许终态后补报，但那会让时间线看起来像丢消息）。
    crate::multica::transcript::finish_run(
        run.transcript_delivery,
        app,
        &run.local_project_id,
        &run.local_task_id,
        &run.local_run_id,
        crate::multica::transcript::DRAIN_TIMEOUT,
    )
    .await;
    if let Err(e) = client
        .complete_task(
            remote_task_id,
            output,
            session_id,
            work_dir,
            completion_output,
        )
        .await
    {
        warn!(task = %remote_task_id, %e, "multica complete_task failed");
    }
}

// ── DPMS 需求回写（M5-cl 建立；M5-cm 早回写时机前移；M5-cn 载荷收缩为关联；M5-cu 补产品 ID）──
//
// 分工铁律：角色会话只写任务记忆（`storyId` 等），HTTP 回写由 daemon 侧（码灵中介，
// 自身 PAT）执行。触发条件取 claim 快照（领取即定版）：dpms_required=true 且当时未链接
// system_story_id。时机（M5-cm）：**早回写**——workflow/auto 节点成功边界、direct turn 边界
// 即回写（产出后平台立即可见，不等终态）；终态路径（complete×3 / fail / cancel）保留为兜底，
// 覆盖「最后一轮才创建」「中途发送网络失败」与「失败/取消前已创建」。
// 载荷（M5-cn 定版 + M5-cu 补键）：回传 `dpms_story_id` 与可选的 `dpms_product_id`——
// 二者共同构成 multica 从 DPMS 拉取的 join key（DPMS 查询按产品隔离，story id 单独不可
// 寻址）；其余字段镜像（链接/负责人/发布计划）仍由 multica 拉取，码灵不搬运值（搬运时刻
// ≠ 查看时刻，推送注定陈旧）。

/// 回写触发判定（纯函数）：claim 快照 `dpms_required` 且当时未链接（`claim_system_story_id`
/// 为 None）且 issue 关联。缺键/false（旧 server 灰度）/ 非 issue 任务 → 不触发，全程无 DPMS 语义。
fn should_report_dpms_story(run: &ActiveRemoteRun) -> bool {
    run.dpms_required
        && run.claim_system_story_id.is_none()
        && run
            .issue_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
}

/// 守卫未命中的原因描述（可观测用）：三条件各自独立短路，报告首个未满足项——
/// 「为何没回写」一眼可判（M5-cn：此前该分支完全静默，内网排查需日志往返）。
fn dpms_report_skip_reason(run: &ActiveRemoteRun) -> Option<&'static str> {
    if !run.dpms_required {
        Some("dpms_required=false in claim snapshot")
    } else if run.claim_system_story_id.is_some() {
        Some("issue already linked at claim (system_story_id present)")
    } else if !run
        .issue_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        Some("issue_id missing")
    } else {
        None
    }
}

/// 任务记忆快照 → 回写 body（纯函数，M5-cn 定版 + M5-cu 补产品 ID）：`storyId` 解析为正整数
/// 才可回写（键缺失/非数字/非正 → None 不回写，不做启发式修复）。`dpms.productId` 同口径
/// 解析但**可选**：缺失/非法 → 只回传 story id，不阻断关联（旧角色未写该键时行为与 M5-cn
/// 完全一致）；合法时与 story id 一并上送，作为 multica 拉取 DPMS 字段的 join key。
fn dpms_report_body_from_snapshot(
    snapshot: &gold_band::memory::Snapshot,
) -> Option<ReportDpmsStoryRequest> {
    let positive_id = |key: &str| {
        snapshot
            .task
            .iter()
            .find(|record| record.entry.key == key)
            .map(|record| record.entry.value.trim())
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|id| *id > 0)
    };
    Some(ReportDpmsStoryRequest {
        dpms_story_id: positive_id(DPMS_STORY_MEMORY_KEY)?,
        dpms_product_id: positive_id(DPMS_PRODUCT_MEMORY_KEY),
    })
}

/// 回写取值：读任务记忆组装 body。读失败/`storyId` 缺失或不可解析 → None（warn 可观测；
/// None = 不回写——角色未创建或未写记忆时静默跳过，服务端 `dpms_story_missing` 对账告警
/// 兜底「任务已终态但从未回写」的运营缺口）。
///
/// 记忆属**工作区项目**：调用方（bridge 各边界）只持 home context，此处按 run 快照
/// `local_project_id` → home StateConfig 反查工作区路径 → 构造绑定该目录的 App（home App 的
/// `paths.project_id` ≠ 任务项目，直接用会被 `MemoryService` locator 校验拒绝——与
/// seeding/teardown 同一解析路径，单一事实源）。
fn read_dpms_report_body(
    context: &DesktopContext,
    run: &ActiveRemoteRun,
) -> Option<ReportDpmsStoryRequest> {
    let workspace_path = context
        .app()
        .load_state()
        .ok()
        .and_then(|home_state| {
            crate::conversation_workspace::workspace_entry_for_project(
                &home_state,
                &run.local_project_id,
            )
        })
        .map(|(workspace_path, _)| workspace_path)
        .or_else(|| {
            warn!(
                task = %run.local_task_id,
                project = %run.local_project_id,
                "multica dpms story report: workspace not found for local project"
            );
            None
        })?;
    let workspace_app = crate::conversation_workspace::app_for_workspace(&context, &workspace_path)
        .map_err(|error| {
            warn!(
                task = %run.local_task_id,
                %error,
                "multica dpms story report: workspace app init failed"
            );
            error
        })
        .ok()?;
    MemoryService::new(
        workspace_app.paths.clone(),
        &run.local_project_id,
        Some(run.local_task_id.clone()),
    )
    .and_then(|service| service.read())
    .map_err(|error| {
        warn!(
            task = %run.local_task_id,
            %error,
            "multica dpms story report: task memory read failed"
        );
        error
    })
    .ok()
    .and_then(|snapshot| dpms_report_body_from_snapshot(&snapshot))
}

/// 节点、turn 和终态共用：取 claim 和任务记忆，随后按当前 run 决定是否发送。
/// 2xx 确认关联；409 只记被拒的请求体。网络失败由后续边界重试。
pub(crate) async fn report_dpms_story_if_changed(
    context: &DesktopContext,
    shared: &SharedMulticaState,
    remote_task_id: &str,
    run: &ActiveRemoteRun,
) {
    if let Some(reason) = dpms_report_skip_reason(run) {
        debug!(
            task = %remote_task_id,
            reason,
            "multica dpms story report: guard skipped"
        );
        return;
    }
    let Some(body) = read_dpms_report_body(context, run) else {
        // 触发条件命中但无可回写值（角色未写记忆/storyId 不可解析）：可观测，区分「没建」与「回写失败」。
        debug!(
            task = %run.local_task_id,
            "multica dpms story report: no reportable storyId in task memory"
        );
        return;
    };
    let Some(client) = multica_client(context) else {
        return;
    };
    report_dpms_body(&client, shared, remote_task_id, run, body).await;
}

async fn report_dpms_body(
    client: &MulticaClient,
    shared: &SharedMulticaState,
    remote_task_id: &str,
    run: &ActiveRemoteRun,
    body: ReportDpmsStoryRequest,
) {
    let Some(issue) = crate::multica::vm::normalized_issue_ref(run.issue_id.as_deref()) else {
        return;
    };
    let may_send = || {
        MulticaRuntimeState::lock_degraded(shared).is_some_and(|state| {
            state.active_runs.get(remote_task_id).is_some_and(|live| {
                live.same_execution(run)
                    && should_report_dpms_story(live)
                    && live.confirmed_dpms_report.as_ref() != Some(&body)
                    && live.rejected_dpms_report.as_ref() != Some(&body)
            })
        })
    };
    let confirmed = match client
        .report_issue_dpms_story(&run.workspace_id, issue, &body, may_send)
        .await
    {
        Ok(false) => return,
        Ok(true) => true,
        Err(MulticaError::IssueLinkConflict) => false,
        Err(e) => {
            warn!(task = %remote_task_id, issue, %e, "multica report_issue_dpms_story failed (next boundary retries; terminal is last chance)");
            return;
        }
    };
    if let Some(mut state) = MulticaRuntimeState::lock_degraded(shared) {
        if let Some(live) = state
            .active_runs
            .get_mut(remote_task_id)
            .filter(|live| live.same_execution(run))
        {
            if confirmed {
                live.confirmed_dpms_report = Some(body);
            } else {
                live.rejected_dpms_report = Some(body);
            }
        }
    }
}

/// M5-bp 决策点 2（turn 收尾）：被扣留/在飞的 direct+issue 任务带块 turn → 完成路径（开发设计
/// §12.55）。
///
/// 前置（订阅器已过滤）：turn `Completed`、非 batch 中间态、命中在飞映射。此处再判门控维度
/// （direct + issue）：不属门控（workflow / auto / 非 issue——run 收尾路径负责其终态）或无块
/// （对话继续，扣留状态不变）→ no-op；有块 → 与决策点 1 同一完成路径（complete + issue done +
/// finalize + 通知刷新）。
///
/// 与 run 收尾的并发（同 turn 双事件，几乎同时到达）：两个 handler 的归属查找都发生在各自
/// 订阅器回调、先于任一 finalize——**没有天然的先后互斥**（初版「先到者 finalize 后到者落空」
/// 的论证不成立）。由完成路径认领（`begin_completion`）保证单飞：先认领者执行 complete+
/// finalize，后到者整体退出；认领随 finalize 终结（`end_completion`），complete 失败也不泄漏。
async fn handle_turn_completion_gate(
    app: AppHandle,
    remote_task_id: String,
    run: ActiveRemoteRun,
    attempt_dir: Option<String>,
) {
    if !is_gated_direct_issue_run(&run) {
        return;
    }
    // M5-cm 早回写（direct 的 turn 边界）：direct 任务不经节点边界（无 NodeCompleted 钩子
    // 语义），每个 turn 收尾即回写——故事在对话中途创建时平台立即可见，不等完成块出现。
    // 无块（对话继续）路径也先回写再退出，扣留状态不影响。
    if let (Some(context), Some(shared)) = (desktop_context(&app), shared_multica_state(&app)) {
        report_dpms_story_if_changed(&context, &shared, &remote_task_id, &run).await;
    }
    // final 口径（最后一条 assistant 消息）：direct 门控的协议语义是块出现在「最终回复末尾」。
    let probe = attempt_dir
        .as_deref()
        .map(handoff::final_completion_probe)
        .unwrap_or_default();
    let Some(block) = probe.block else {
        log_completion_gate_miss(&remote_task_id, "turn finished", &probe);
        return;
    };
    // 双事件竞态守卫：run 收尾（RunCompleted）可能已认领同一任务的完成路径——认领失败
    // = 对方在完成中，本 handler 整体退出（其 finalize 会清 active_runs 并通知刷新）。
    // M5-cj：认领升级为原子「映射复验 + 认领」——写序队列把 run 收尾完成路径延迟执行后，
    // 本 handler 与其顺序不再同步，他方可能已完成并 finalize（认领随 finalize 释放，单纯
    // 认领成功不再等价于「无人完成过」）；映射已清 → 同样整体退出，防二次 complete。
    // 认领放在 context/client 取得**之后**：断连等早退路径不认领（认领后无 finalize 释放，
    // 会阻塞该任务后续事件的完成路径直到重启）。
    let Some(context) = desktop_context(&app) else {
        return;
    };
    let Some(client) = multica_client(&context) else {
        return;
    };
    if !begin_completion_for_run(&app, &remote_task_id, &run) {
        return;
    }
    let (session_id, work_dir) = current_session(context.app(), &remote_task_id);
    complete_remote_task(
        &app,
        &client,
        &remote_task_id,
        &run,
        &block,
        Some(block.as_str()),
        session_id.as_deref(),
        work_dir.as_deref(),
    )
    .await;
    // M5-cm 终态兜底回写：覆盖「最后 turn 才写记忆」与「早回写网络失败」（finalize 清
    // active_runs 之前执行）。
    if let (Some(context), Some(shared)) = (desktop_context(&app), shared_multica_state(&app)) {
        report_dpms_story_if_changed(&context, &shared, &remote_task_id, &run).await;
    }
    finalize_terminal(&app, &remote_task_id, &run, PendingUpdate::ClearOnSuccess);
    emit_remote_tasks_updated(&app);
}

/// `NodeCompleted.outcome` 的成功取值（orchestrator `completed_node_snapshot` / 动态 worker
/// 发射口径：`"SUCCESS"` / `"FAILED"` / `"INVALID"` / `"KILLED"`）。
const NODE_COMPLETED_OUTCOME_SUCCESS: &str = "SUCCESS";

// ── M5-cj：completion_output 有序写入 ─────────────────────────────────────────
//
// 根因（P1 乱序覆盖）：阶段性快照 PUT 与终态 `/complete`（同样携带 completion_output）是
// 两个并发 spawn 的 HTTP，早节点 stalled 的 PUT 可晚于终态写入落地；服务端后写胜 → 过期
// 内容永久驻留（run 已终态、无后续写入自愈），下游父任务读到旧交付。发送侧内容去重
// （`issue_output_pushed`）只防重复发送，不保到达序。
//
// 修复形态（状态规则 §6「锁不覆盖网络调用」的合规实现）：**事件回调内同步入队**（纯
// channel send，事件序 = 入队序）+ 单消费者顺序执行（scan/dedup/PUT 都在消费者任务里，
// 临界区只有入队）。全局单队列足够：写入频率是节点边界/任务终态粒度，串行即该字段的
// 正确语义；不引入 per-issue 队列（写入方天然按 run 聚簇，全局 FIFO 已保证同 issue 序）。
// turn 收尾完成与迟到补发**不入队**：direct 任务无快照写入方（快照是 workflow 专属），
// 与本队列无并发交叠；迟到补发仅在 run 终态后触发（此时队列中该任务的作业已全部执行
// 完），冲突只剩「分钟级 stalled 的 PUT 晚于补发落地」的极端窗口，且下次补发整体覆盖
// 自愈（既有语义）。

/// completion_output 写入作业（事件回调入队的轻量描述子，重活由消费者执行）。
enum CompletionOutputJob {
    /// 节点成功边界的阶段性快照（M5-cf/M5-cg，workflow 专属）。
    Snapshot {
        run: ActiveRemoteRun,
        node_id: String,
        attempt_dir: String,
    },
    /// run 成功终态的 `/complete`（completion_output 随 complete 同事务上送）。
    ///
    /// `node_id` = 终态节点（RunCompleted 事件携带）：终态交付会籍门禁
    /// （[`gate_terminal_completion_output`]）按它查 run 级 designated 集。
    CompleteRun {
        remote_task_id: String,
        run: ActiveRemoteRun,
        node_label: String,
        node_id: String,
        attempt_dir: Option<String>,
    },
}

/// 全局写序队列句柄（main.rs setup 经 [`init_completion_output_queue`] 装配一次）。
static COMPLETION_OUTPUT_QUEUE: OnceLock<tokio::sync::mpsc::UnboundedSender<CompletionOutputJob>> =
    OnceLock::new();

/// 装配写序队列并启动消费者（main.rs setup 调用，须早于 lifecycle 订阅器注册）。
pub fn init_completion_output_queue(app: tauri::AppHandle) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let _ = COMPLETION_OUTPUT_QUEUE.set(tx);
    tauri::async_runtime::spawn(async move {
        drive_completion_output_jobs(rx, move |job| {
            let app = app.clone();
            async move {
                execute_completion_output_job(&app, job).await;
            }
        })
        .await;
    });
}

/// 事件回调侧入队（纯 send，不阻塞；队列未装配/已关闭时记 warn 丢弃——消费者只在进程
/// 退出时关闭，正常运行期间不发生）。
fn enqueue_completion_output_job(job: CompletionOutputJob) {
    match COMPLETION_OUTPUT_QUEUE.get() {
        Some(tx) => {
            if tx.send(job).is_err() {
                warn!("multica completion-output write queue closed; job dropped");
            }
        }
        None => warn!(
            "multica completion-output write queue not initialized; job dropped (init in main.rs setup)"
        ),
    }
}

/// 顺序消费：逐个 await 执行，入队序 = 执行序（= 事件序）。执行器注入化供写序回归测试
/// 固定「先入队先完成、慢作业不重排」的不变量。
async fn drive_completion_output_jobs<F, Fut>(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<CompletionOutputJob>,
    mut execute: F,
) where
    F: FnMut(CompletionOutputJob) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    while let Some(job) = rx.recv().await {
        execute(job).await;
    }
}

/// 消费者分发：Snapshot → 快照上送（含 M5-cj 资格门禁）；CompleteRun → 成功终态完成路径。
async fn execute_completion_output_job(app: &tauri::AppHandle, job: CompletionOutputJob) {
    match job {
        CompletionOutputJob::Snapshot {
            run,
            node_id,
            attempt_dir,
        } => {
            push_workflow_completion_snapshot(app, &run, &node_id, Some(&attempt_dir)).await;
        }
        CompletionOutputJob::CompleteRun {
            remote_task_id,
            run,
            node_label,
            node_id,
            attempt_dir,
        } => {
            execute_complete_run(app, &remote_task_id, run, node_label, &node_id, attempt_dir)
                .await;
        }
    }
}

/// 图节点成功边界的即时上送（M5-cf 中途上传，M5-cg 收窄为 workflow 专属）：阶段性交付
/// 不必等工作项完成。
///
/// 场景：开发任务工作流的中间节点（如构建部署后挂「交付上传」角色）产出
/// `completion-output` 块——下游测试任务的拉取节点此刻即可取到，开发/测试工作流并行。
///
/// 触发事件是 **`NodeCompleted`**（节点成功边界）：`AcpTurnFinished` 是会话 prompt 层
/// 事件（仅 `submit_conversation_prompt_inner` 聊天回合发射），工作流图的节点回合
/// 不经过该层——M5-cf 初版挂在 `AcpTurnFinished` 上导致中段上送永不触发（2026-10-25
/// 内网实测：multica 侧零写入，revision 停留在 claim 时刻）。
///
/// **上送侧会籍门禁（M5-cj）**：提示词门禁只约束「模型被要求产出交付」，协议块本质是自由
/// 文本——Prohibited 节点的回复仍可能含块（复述/引用上游交付说明），旧实现照单上送 → 禁止
/// 节点可覆写 issue 交付。此处按 `designated_output_nodes`（装配时随产出协议同源记录的
/// Final/Staged 节点集，见 `MulticaCompletionProtocolResolver::completion_protocol_section`）
/// 会籍判定：非指定节点（含 frozen 旧 run 无记录）的块一律不上送——fail-closed，开发阶段
/// 破坏式更新不留兼容路径。记录与模型所见同源（同一装配时点写入），不重开完成边界反查
/// （M5-cf 改动七十四回归的根因）。无记录节点是常态（绝大多数节点 Prohibited 且零成本
/// 跳过），无块节点静默跳过防逐节点日志噪音。
///
/// 口径与完成采集一致（[`handoff::attempt_completion_scan`]：attempt 全部 assistant 消息
/// 倒序最后一块胜——节点按工作流要求以 JSON 裁决收尾、块在裁决之前时也不漏）。值与上次
/// 上送相同 → 跳过（发送侧去重，锁内比较、PUT 在锁外——网络调用不进临界区）。PUT 走单键
/// 形态（服务端无状态门槛，内网确认 2026-10-24），失败记 WARN 不重试：完成路径 `/complete`
/// 仍整体携带 attempt 最后一块（后写胜），本通道失败自愈。
async fn push_workflow_completion_snapshot(
    app: &AppHandle,
    run: &ActiveRemoteRun,
    node_id: &str,
    attempt_dir: Option<&str>,
) {
    if !is_workflow_issue_run(run) {
        return;
    }
    let Some(attempt_dir) = attempt_dir else {
        return;
    };
    // M5-cj 上送侧会籍门禁：先于 context/采集获取（无会籍即零成本退出，不做 timeline 读）。
    let designated = shared_multica_state(app).is_some_and(|shared| {
        MulticaRuntimeState::lock_degraded(&shared)
            .is_some_and(|guard| guard.is_designated_output_node(&run.local_run_id, node_id))
    });
    if !designated {
        // 无记录节点是常态（多数节点 Prohibited），逐节点 info 只会成为噪音——debug 级。
        debug!(
            task_run = %run.local_run_id,
            node = %node_id,
            "multica completion-output snapshot skipped: node not designated"
        );
        return;
    }
    let Some(context) = desktop_context(app) else {
        return;
    };
    let issue = run
        .issue_id
        .as_deref()
        .expect("is_workflow_issue_run guarantees non-blank issue");
    let Some(block) = handoff::attempt_completion_scan(attempt_dir)
        .attempt_probe
        .block
    else {
        return;
    };
    // 值去重：与上次上送相同即跳过。成功后回写缓存；失败不回写（下一 turn / 完成路径重试）。
    if let Some(shared) = shared_multica_state(app) {
        let already_pushed = MulticaRuntimeState::lock_degraded(&shared).is_some_and(|guard| {
            guard
                .issue_output_pushed
                .get(issue)
                .is_some_and(|pushed| pushed == &block)
        });
        if already_pushed {
            return;
        }
    }
    let Some(client) = multica_client(&context) else {
        return;
    };
    match client
        .update_issue_completion_output(&run.workspace_id, issue, &block)
        .await
    {
        Ok(()) => {
            if let Some(shared) = shared_multica_state(app) {
                if let Some(mut guard) = MulticaRuntimeState::lock_degraded(&shared) {
                    guard.issue_output_pushed.insert(issue.to_string(), block);
                }
            }
            info!(
                task_run = %run.local_run_id,
                issue,
                "multica completion-output mid-workflow push delivered"
            );
        }
        Err(e) => {
            warn!(
                task_run = %run.local_run_id,
                issue,
                %e,
                "multica completion-output mid-workflow push failed (ignored; completion path overwrites)"
            );
        }
    }
}

/// 终态后追问的迟到 `completion-output` 补发（issue 完成输出传递特性，多 run/多 turn 场景）。
///
/// 背景：首 run Success 时 fail-open——issue 已 done 但交付说明未写入（agent 没按协议产出
/// 围栏块）；用户在本地会话继续追问、agent 补交了块。触发源有两个（同一补写通道，PUT 幂等
/// 覆盖）：终态后追问 **run**（`RunCompleted` 反查不到 active run）与 Direct 后续追问
/// **turn**（`AcpTurnFinished`——追问在同一 attempt 内收尾、不产生新的 RunCompleted）。
/// 均按事件的 project/task/run 从终态历史找回唯一 issue 关联，用**不带 status 键**的 PUT 只补写
/// `completion_output`（服务端字段级 merge：issue 状态可能已被 reopen/人工流转，迟到写入
/// 不得拉回 done）。
///
/// - 未连接 / 历史/issue 关联缺失 → 静默跳过：普通本地会话的常态出口（`AcpTurnFinished`
///   逐消息触发，不刷日志）。
/// - 命中 multica 终态任务但提不出块 → info 日志：这正是「补发触发过但无内容可送」的
///   诊断分界（M5-bl 排查时四个静默 return 让触发缺失不可见）。
/// - PUT 失败 → warn：迟到的自愈写入，不重试不阻断（下次补交整体覆盖，服务端
///   「done 后补写自愈」语义）。
/// - 本地状态零改动（completed 历史与 issue 状态均不动）。
///
/// 过滤顺序：内存检查（连接态）→ state.json（小文件，completed 历史反查）→ attempt
/// timeline（大文件，提块）——turn 级触发逐消息发生，先用小文件过滤非 multica 任务，
/// 避免每条追问消息都读大 timeline。
async fn relay_late_completion_output(
    app: AppHandle,
    local_project_id: &str,
    local_task_id: &str,
    local_run_id: &str,
    attempt_dir: Option<&str>,
) {
    // 读配置、历史和 timeline 前记住绑定；不跨文件读取或 HTTP 持锁。
    let Some(sync) = app.try_state::<WorkspaceSync>() else {
        return;
    };
    let Ok(generation) = sync.binding().map(|current| *current) else {
        return;
    };
    let Some(context) = desktop_context(&app) else {
        return;
    };
    let Some(client) = multica_client(&context) else {
        return;
    };
    // 先按 completed 历史过滤（state.json 小文件）：非 multica 终态任务（普通本地会话的
    // 常态）直接跳过，不为它们做大体积 timeline 读取。
    let Ok(state) = context.app().load_state() else {
        info!(task = %local_task_id, "multica late relay skip: state read failed");
        return;
    };
    let Some((workspace_id, issue, remote_task_id)) =
        find_completed_issue_task(&state, local_project_id, local_task_id, local_run_id)
    else {
        return;
    };
    // 命中 multica 终态任务后再提块（attempt timeline 磁盘读）。补发通道只认块——它的语义是
    // 「agent 事后补交了交付块」，只看最后一条消息（协议要求重新输出的完整块在回复末尾）。
    let probe = attempt_dir
        .map(handoff::final_completion_probe)
        .unwrap_or_default();
    let Some(output) = probe.block else {
        match probe.near_miss_reason {
            Some(reason) => warn!(
                task = %remote_task_id,
                reason,
                "multica late relay skip: near-miss completion-output fence rejected (info string must sit on the ``` opening line)"
            ),
            None => info!(
                task = %remote_task_id,
                "multica late relay skip: no completion-output block in final reply"
            ),
        }
        return;
    };
    if let Err(e) =
        put_late_completion_output(&sync, generation, &client, &workspace_id, &issue, &output).await
    {
        warn!(
            task = %remote_task_id,
            issue = %issue,
            %e,
            "multica late completion-output relay failed (ignored; next relay overwrites)"
        );
        return;
    }
    info!(
        task = %remote_task_id,
        issue = %issue,
        chars = output.chars().count(),
        "multica late completion-output relayed"
    );
}

/// 最后一次本机绑定校验，不尝试撤销已发出的请求或判定远端是否已有后继 task。
async fn put_late_completion_output(
    sync: &WorkspaceSync,
    generation: u64,
    client: &MulticaClient,
    workspace: &str,
    issue: &str,
    output: &str,
) -> Result<(), MulticaError> {
    drop(sync.current_binding(generation)?);
    client
        .update_issue_completion_output(workspace, issue, output)
        .await
}

/// 终态本地收尾：移 active_runs + 清 task_conversations + 记 completed 历史快照（status 由 pending 决定）。
fn finalize_terminal<R: Runtime>(
    app: &AppHandle<R>,
    remote_task_id: &str,
    run: &ActiveRemoteRun,
    pending: PendingUpdate,
) {
    let (Some(context), Some(shared)) = (desktop_context(app), shared_multica_state(app)) else {
        return;
    };
    let status = match pending {
        PendingUpdate::ClearOnSuccess => "completed",
        PendingUpdate::AddOnFailure => "failed",
    };
    let mut read = false;
    if let Err(e) = context.app().with_state(|state| {
        read = true;
        let changed = finalize_terminal_state(
            state,
            &shared,
            remote_task_id,
            run,
            status,
            app.try_state::<crate::multica::transcript::TranscriptRegistry>()
                .as_deref(),
        );
        (changed, ())
    }) {
        // A broken history file must not leave a terminal run occupying the live slot.
        if !read {
            if let Some(mut runtime) = MulticaRuntimeState::lock_degraded(&shared) {
                take_terminal_run(&mut runtime, remote_task_id, run);
            }
        }
        warn!(%e, "multica finalize: state rmw failed");
    }
}

pub(super) fn finalize_terminal_state(
    state: &mut StateConfig,
    shared: &SharedMulticaState,
    remote_task_id: &str,
    run: &ActiveRemoteRun,
    status: &str,
    registry: Option<&crate::multica::transcript::TranscriptRegistry>,
) -> bool {
    // Stay inside the history transaction but release the runtime lock before registry cleanup.
    let Some(resolved_run) = MulticaRuntimeState::lock_degraded(shared)
        .and_then(|mut runtime| take_terminal_run(&mut runtime, remote_task_id, run))
    else {
        return false;
    };
    if let Some(convs) = state.remote_task_conversations.as_mut() {
        convs.remove(remote_task_id);
    }
    record_completed_task(
        state,
        completed_task_from_run(
            remote_task_id,
            &resolved_run,
            status,
            chrono::Utc::now().to_rfc3339(),
        ),
        registry,
    );
    true
}

/// Consume the current run and its completion claim together. A late callback owns neither
/// the replacement's in-memory facts nor its checkpoint/history row.
fn take_terminal_run(
    runtime: &mut MulticaRuntimeState,
    remote: &str,
    run: &ActiveRemoteRun,
) -> Option<ActiveRemoteRun> {
    runtime
        .active_runs
        .get(remote)
        .filter(|live| live.same_execution(run))?;
    let current = runtime.drop_active_run(remote)?;
    runtime.end_completion(remote);
    Some(current)
}

/// 由在飞 run 快照构造终态历史条目（纯函数：不碰 AppHandle/StateConfig，便于单测固化字段来源）。
///
/// `kind`（中立词汇，翻译自 wire `issue_kind`）必须**取自 `run`**（claim 响应落盘的类型快照）——
/// multica C1 验收：终态行的类型徽标不丢。编译器只强制该字段被赋值、不强制取值来源，
/// 故用单测锁住「来源是 run 而非空值」。
/// `title` 为空/纯空白时回退为 remote_task_id（行标签缺失的兜底，与 claim 时的 thread_name 语义一致）。
fn completed_task_from_run(
    remote_task_id: &str,
    run: &ActiveRemoteRun,
    status: &str,
    completed_at: String,
) -> RemoteCompletedTask {
    RemoteCompletedTask {
        remote_task_id: remote_task_id.to_string(),
        local_task_id: run.local_task_id.clone(),
        local_run_id: run.local_run_id.clone(),
        workspace_id: run.workspace_id.clone(),
        local_project_id: run.local_project_id.clone(),
        issue_ref: run.issue_id.clone(),
        // 类型快照自 ActiveRemoteRun（claim 响应落盘的值）→ 终态行类型徽标不丢（multica C1）。
        kind: run.issue_kind.clone(),
        status: status.to_string(),
        title: run
            .title
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| remote_task_id.to_string()),
        completed_at,
        dpms_required: run.dpms_required,
        dpms_story_id: run.confirmed_dpms_story_id(),
    }
}

/// 「最近完成」历史容量上限（最新在前，超出截断）。
pub(super) const MAX_MULTICA_COMPLETED_HISTORY: usize = 50;

/// 把终态任务快照写入「最近完成」历史（去重 by remote_task_id，最新在前，截断至上限）。
///
/// 每次终态 finalize 调用一次；同 remote_task_id 重复终态（理论上不应发生）时覆盖为最新而非重复堆积。
pub(super) fn record_completed_task(
    state: &mut StateConfig,
    entry: RemoteCompletedTask,
    registry: Option<&crate::multica::transcript::TranscriptRegistry>,
) {
    if let Some(index) = state
        .remote_completed_tasks
        .iter()
        .position(|row| row.remote_task_id == entry.remote_task_id)
    {
        let old = state.remote_completed_tasks.remove(index);
        if old.local_project_id != entry.local_project_id
            || old.local_task_id != entry.local_task_id
            || old.local_run_id != entry.local_run_id
        {
            forget_completed_watermark(state, &old, registry);
        }
    }
    let list = &mut state.remote_completed_tasks;
    list.insert(0, entry);
    if list.len() > MAX_MULTICA_COMPLETED_HISTORY {
        let removed = list.split_off(MAX_MULTICA_COMPLETED_HISTORY);
        for row in removed {
            forget_completed_watermark(state, &row, registry);
        }
    }
}

fn forget_completed_watermark(
    state: &mut StateConfig,
    row: &RemoteCompletedTask,
    registry: Option<&crate::multica::transcript::TranscriptRegistry>,
) {
    if let Some(map) = state.remote_transcript_continuity.as_mut() {
        if map.get(&row.remote_task_id).is_some_and(|seed| {
            seed.owner.as_ref().is_none_or(|owner| {
                owner.project_id == row.local_project_id
                    && owner.task_id == row.local_task_id
                    && owner.run_id == row.local_run_id
            })
        }) {
            map.remove(&row.remote_task_id);
        }
    }
    if let Some(registry) = registry {
        registry.forget_completed(row);
    }
}

/// 仅移出当前 workspace 的直接任务历史，清理所删执行的追问水位，不影响续跑记录。
pub(crate) fn remove_completed_task_entry(
    state: &mut StateConfig,
    workspace_id: &str,
    remote_task_id: &str,
    (project, task, run): (&str, &str, &str),
    registry: Option<&crate::multica::transcript::TranscriptRegistry>,
) -> bool {
    if [project, task, run].iter().any(|id| id.trim().is_empty()) {
        return false;
    }
    let removed: Vec<_> = state
        .remote_completed_tasks
        .extract_if(.., |row| {
            row.workspace_id == workspace_id
                && row.remote_task_id == remote_task_id
                && row.local_project_id == project
                && row.local_task_id == task
                && row.local_run_id == run
                && row
                    .issue_ref
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
        })
        .collect();
    let changed = !removed.is_empty();
    for row in removed {
        forget_completed_watermark(state, &row, registry);
    }
    changed
}

/// 终态对「最近完成」历史快照 status 的处置（success→completed / failure→failed）。
enum PendingUpdate {
    /// Success：completed 历史记 `completed`。
    ClearOnSuccess,
    /// Failure：completed 历史记 `failed`。
    AddOnFailure,
}

/// 工作流收尾的交付说明投递观测（块是唯一交付物，无全文兜底）：块命中即协议正路径静默；
/// 块缺失 → 字段不发送（multica 保留 issue 现值，协议合法行为）——近似形态滑落（§12.55，
/// 指令遵从度信号，终态后补交通道可恢复）升级 WARN 带机器可检索原因，完全无块降为 info，
/// 不制造告警噪音。
fn log_workflow_completion_delivery(
    task: &str,
    issue: &str,
    probe: &handoff::CompletionBlockProbe,
) {
    if probe.block.is_some() {
        return;
    }
    match probe.near_miss_reason {
        Some(reason) => warn!(
            task,
            issue,
            reason,
            "multica completion-output: near-miss fence rejected — completion_output not sent (issue value preserved)"
        ),
        None => info!(
            task,
            issue,
            "multica completion-output: no fenced block in final attempt — completion_output not sent (issue value preserved)"
        ),
    }
}

/// 完成门控未命中日志（开发设计 §12.55 根因修复）：回复里存在近似 completion-output 围栏
/// （info 串未与开栏同行等形态滑落）时升级 WARN 并带机器可检索原因——与「完全未输出块」的
/// 正常扣留区分，内网日志一眼定位格式滑落；无近似形态时维持 info 级（对话继续属预期行为）。
fn log_completion_gate_miss(
    task: &str,
    phase: &'static str,
    probe: &handoff::CompletionBlockProbe,
) {
    match probe.near_miss_reason {
        Some(reason) => warn!(
            task,
            phase,
            reason,
            "multica completion gate: near-miss completion-output fence rejected — info string must sit on the ``` opening line (task stays running)"
        ),
        None => info!(
            task,
            phase,
            "multica completion gate: {} without completion-output block (task stays running)",
            phase
        ),
    }
}

/// 先按事件的完整本地身份确定唯一来源，再判断该来源能否补写；历史顺序不代表远端执行代次。
fn find_completed_issue_task(
    state: &StateConfig,
    local_project_id: &str,
    local_task_id: &str,
    local_run_id: &str,
) -> Option<(String, String, String)> {
    let mut sources = state.remote_completed_tasks.iter().filter(|c| {
        c.local_project_id == local_project_id
            && c.local_task_id == local_task_id
            && c.local_run_id == local_run_id
    });
    let source = sources.next()?;
    if sources.next().is_some() || source.status != "completed" {
        return None;
    }
    let issue = source
        .issue_ref
        .as_ref()
        .filter(|id| !id.trim().is_empty())?;
    Some((
        source.workspace_id.clone(),
        issue.clone(),
        source.remote_task_id.clone(),
    ))
}

// ── 配置/状态访问 helper ────────────────────────────────────────────────────────

pub(crate) fn desktop_context<R: Runtime>(app: &AppHandle<R>) -> Option<DesktopContext> {
    Some(app.try_state::<DesktopState>()?.context().ok()?)
}

pub(crate) fn shared_multica_state<R: Runtime>(app: &AppHandle<R>) -> Option<SharedMulticaState> {
    Some(app.try_state::<SharedMulticaState>()?.inner().clone())
}

pub(crate) fn multica_client(context: &DesktopContext) -> Option<MulticaClient> {
    if !multica_settings(&context.config).connected {
        return None;
    }
    let base_url = multica_base_url(&context.config).unwrap_or_default();
    let pat = get_pat(&context.config).unwrap_or_default();
    MulticaClient::new(base_url, Some(pat)).ok()
}

/// 取 task_conversations[remote] 的 (session_id, work_dir)（complete 上报用）。
fn current_session(app: App, remote_task_id: &str) -> (Option<String>, Option<String>) {
    let Ok(state) = app.load_state() else {
        return (None, None);
    };
    let Some(conv) = state
        .remote_task_conversations
        .as_ref()
        .and_then(|m| m.get(remote_task_id))
    else {
        return (None, None);
    };
    (conv.session_id.clone(), conv.work_dir.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gold_band::domain::SessionMode;
    use gold_band::memory::{Entry, Record, Snapshot};
    use serde_json::json;

    fn worker_ref(session_id: Option<&str>, cwd: Option<&str>) -> WorkerRefState {
        let continue_ref = match (session_id, cwd) {
            (Some(s), Some(w)) => Some(json!({ "acpSessionId": s, "cwd": w })),
            (Some(s), None) => Some(json!({ "acpSessionId": s })),
            _ => None,
        };
        WorkerRefState {
            version: "1".into(),
            provider: "claude-acp".into(),
            mode: SessionMode::Continue,
            supports_open_session: true,
            supports_continue_session: true,
            continue_ref,
            open_command: None,
        }
    }

    #[test]
    fn extract_session_reads_acp_session_and_cwd() {
        let (sid, wd) = extract_session(&worker_ref(Some("sess-9"), Some("/repo"))).unwrap();
        assert_eq!(sid, "sess-9");
        assert_eq!(wd, "/repo");
    }

    #[test]
    fn extract_session_missing_cwd_yields_empty_workdir() {
        // cwd 缺失 → session 仍取到，work_dir 空（complete 上报时 work_dir=None）。
        let (sid, wd) = extract_session(&worker_ref(Some("sess-9"), None)).unwrap();
        assert_eq!(sid, "sess-9");
        assert_eq!(wd, "");
    }

    #[test]
    fn extract_session_none_when_session_missing_or_empty() {
        assert!(extract_session(&worker_ref(None, None)).is_none());
        assert!(extract_session(&worker_ref(Some(""), Some("/repo"))).is_none());
    }

    #[test]
    fn classify_terminal_success_emits_complete_with_session() {
        let action = classify_terminal(RunOutcome::Success, "执行", Some("sess-9"), Some("/repo"));
        match action {
            TerminalAction::Complete {
                output,
                session_id,
                work_dir,
            } => {
                assert_eq!(output, "执行");
                assert_eq!(session_id.as_deref(), Some("sess-9"));
                assert_eq!(work_dir.as_deref(), Some("/repo"));
            }
            _ => panic!("expected Complete"),
        }
    }

    #[test]
    fn classify_terminal_failure_emits_agent_error() {
        let action = classify_terminal(RunOutcome::Failure, "agent exit 1", None, None);
        match action {
            TerminalAction::Fail { error, reason } => {
                assert_eq!(error, "agent exit 1");
                assert_eq!(reason, "agent_error"); // resume-unsafe → 用户 rerun，不触发 auto-retry
            }
            _ => panic!("expected Fail"),
        }
    }

    #[test]
    fn classify_terminal_killed_fails_with_timeout_reason() {
        // Killed = agent 进程真死（cancel 路径皆经 run_pause→Paused 从不产生 Killed）→
        // fail(timeout)，resume-safe，server 可 auto-retry。
        assert!(matches!(
            classify_terminal(RunOutcome::Killed, "killed", None, None),
            TerminalAction::Fail { ref reason, .. } if reason == "timeout"
        ));
    }

    fn completed(remote: &str, completed_at: &str) -> RemoteCompletedTask {
        RemoteCompletedTask {
            remote_task_id: remote.into(),
            local_task_id: format!("task-{remote}"),
            local_run_id: format!("run-{remote}"),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            issue_ref: None,
            kind: Some("dev".into()),
            status: "completed".into(),
            title: format!("title-{remote}"),
            completed_at: completed_at.into(),
            dpms_required: false,
            dpms_story_id: None,
        }
    }

    #[test]
    fn record_completed_task_prepends_newest_and_dedups() {
        // 终态按发生顺序写入 → 最新在前（前端「最近完成」分区直接渲染顺序即时间倒序）。
        let mut state = StateConfig::default();
        record_completed_task(&mut state, completed("rt-1", "2026-08-06T01:00:00Z"), None);
        record_completed_task(&mut state, completed("rt-2", "2026-08-06T02:00:00Z"), None);
        let ids: Vec<&str> = state
            .remote_completed_tasks
            .iter()
            .map(|c| c.remote_task_id.as_str())
            .collect();
        assert_eq!(ids, vec!["rt-2", "rt-1"]);

        // 同 remote_task_id 重复终态 → 覆盖为最新（去重，不堆积）。
        record_completed_task(&mut state, completed("rt-1", "2026-08-06T03:00:00Z"), None);
        let ids: Vec<&str> = state
            .remote_completed_tasks
            .iter()
            .map(|c| c.remote_task_id.as_str())
            .collect();
        assert_eq!(ids, vec!["rt-1", "rt-2"], "rt-1 应前移并去重");
        assert_eq!(
            state.remote_completed_tasks[0].completed_at,
            "2026-08-06T03:00:00Z"
        );
    }

    fn active_run(title: Option<&str>, issue_kind: Option<&str>) -> ActiveRemoteRun {
        ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            local_task_id: "local-task-1".into(),
            local_run_id: "local-run-1".into(),
            issue_id: Some("issue-1".into()),
            title: title.map(str::to_string),
            started_at: "2026-09-10T00:00:00Z".into(),
            issue_kind: issue_kind.map(str::to_string),
            run_mode: "direct".into(),
            dpms_required: false,
            claim_system_story_id: None,
            confirmed_dpms_report: None,
            rejected_dpms_report: None,
        }
    }

    #[test]
    fn session_pin_preserves_retry_owner_and_root_without_recreating_parent() {
        let run = active_run(None, None);
        let mut state: StateConfig = serde_json::from_value(serde_json::json!({
            "remoteTaskConversations": {"parent": {
                "localTaskId": run.local_task_id, "localRunId": run.local_run_id, "workDir": "/repo",
                "owner": {"origin": {"server": "https://example.invalid", "account": "a"},
                    "workspaceId": run.workspace_id, "projectId": run.local_project_id, "issueId": run.issue_id,
                    "runtimeId": "rid", "agentId": "agent", "taskUuid": "task", "runUuid": "run"}
            }}
        })).unwrap();
        let mut expected = state.remote_task_conversations.as_ref().unwrap()["parent"].clone();
        let origin = &expected.owner.as_ref().unwrap().origin;
        assert!(pin_checkpoint(
            &mut state,
            "parent",
            &run,
            Some(origin),
            "session"
        ));
        expected.session_id = Some("session".into());
        let map = state.remote_task_conversations.as_mut().unwrap();
        assert_eq!(map.remove("parent").unwrap(), expected);
        assert!(!pin_checkpoint(
            &mut state,
            "parent",
            &run,
            Some(origin),
            "late"
        ));
        assert!(state.remote_task_conversations.unwrap().is_empty());
    }

    // ===== DPMS 需求回写（M5-cl 触发条件；M5-cm 载荷组装与守卫；M5-cn 单字段契约 + 守卫可观测）=====

    // Drive the actual client and bridge together; the callback runs after receipt of the POST,
    // before its response. No sleep, user configuration, or task-memory fixture is involved.
    async fn dpms_posts(
        shared: &SharedMulticaState,
        run: &ActiveRemoteRun,
        id: i64,
        mut respond: impl FnMut() -> Option<&'static str>,
    ) -> usize {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            MulticaClient::new(format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let body = ReportDpmsStoryRequest {
            dpms_story_id: id,
            dpms_product_id: None,
        };
        let mut count = 0;
        tokio::select! {
            () = report_dpms_body(&client, shared, "remote", run, body) => (),
            () = async {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut reader = BufReader::new(stream);
                    let mut lines = String::new();
                    while !lines.ends_with("\r\n\r\n") {
                        assert_ne!(reader.read_line(&mut lines).await.unwrap(), 0);
                    }
                    assert!(lines.starts_with("POST /api/daemon/issues/issue-1/dpms-story "));
                    let len = lines.lines().find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
                    }).unwrap();
                    let mut payload = vec![0; len];
                    reader.read_exact(&mut payload).await.unwrap();
                    assert_eq!(serde_json::from_slice::<serde_json::Value>(&payload).unwrap()["dpms_story_id"], id);
                    count += 1;
                    if let Some(status) = respond() {
                        reader.get_mut().write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                    }
                }
            } => unreachable!(),
        }
        count
    }

    #[tokio::test]
    async fn dpms_write_skips_absent_and_replaced_active() {
        let shared = crate::multica::state::shared_state();
        let mut run = active_run(None, None);
        run.dpms_required = true;
        assert_eq!(
            dpms_posts(&shared, &run, 99, || Some("200 OK")).await,
            0,
            "absent active"
        );
        for field in ["workspace", "project", "task", "run", "issue"] {
            let mut replacement = run.clone();
            match field {
                "workspace" => replacement.workspace_id.push('2'),
                "project" => replacement.local_project_id.push('2'),
                "task" => replacement.local_task_id.push('2'),
                "run" => replacement.local_run_id.push('2'),
                _ => replacement.issue_id = Some("issue-2".into()),
            }
            shared
                .lock()
                .unwrap()
                .register_active_run("remote", replacement);
            assert_eq!(
                dpms_posts(&shared, &run, 99, || Some("200 OK")).await,
                0,
                "replaced {field}"
            );
        }
    }

    #[tokio::test]
    async fn dpms_write_does_not_apply_late_response_or_retry_after_replacement() {
        let shared = crate::multica::state::shared_state();
        let mut run = active_run(None, None);
        run.dpms_required = true;
        for reply in [Some("200 OK"), Some("409 Conflict"), None] {
            shared
                .lock()
                .unwrap()
                .register_active_run("remote", run.clone());
            let requests = dpms_posts(&shared, &run, 99, || {
                let mut replacement = run.clone();
                replacement.local_run_id.push('2');
                shared
                    .lock()
                    .unwrap()
                    .register_active_run("remote", replacement);
                reply
            })
            .await;
            let replacement = shared.lock().unwrap().active_runs["remote"].clone();
            assert_eq!(requests, 1, "no retry for replaced run");
            assert_eq!(
                completed_task_from_run("remote", &replacement, "completed", String::new())
                    .dpms_story_id,
                None,
                "late receipt"
            );
            assert_eq!(
                dpms_posts(&shared, &replacement, 99, || Some("200 OK")).await,
                1,
                "new run has no old dedup receipt"
            );
        }
    }

    #[tokio::test]
    async fn dpms_write_conflict_deduplicates_without_confirming_rejected_id() {
        let shared = crate::multica::state::shared_state();
        let mut run = active_run(None, None);
        run.dpms_required = true;
        shared
            .lock()
            .unwrap()
            .register_active_run("remote", run.clone());
        let confirmed = || {
            completed_task_from_run(
                "remote",
                &shared.lock().unwrap().active_runs["remote"],
                "completed",
                String::new(),
            )
            .dpms_story_id
        };
        assert_eq!(
            dpms_posts(&shared, &run, 99, || Some("409 Conflict")).await,
            1
        );
        assert_eq!(confirmed(), None, "remote ID unknown after rejection");
        assert!(
            crate::multica::vm::RemoteTaskVm::from_active_run(
                "remote",
                &shared.lock().unwrap().active_runs["remote"],
                "proj-1"
            )
            .dpms_link_pending
        );
        assert_eq!(
            dpms_posts(&shared, &run, 99, || Some("409 Conflict")).await,
            0
        );
        assert_eq!(dpms_posts(&shared, &run, 42, || Some("200 OK")).await, 1);
        assert_eq!(confirmed(), Some(42));
        assert_eq!(dpms_posts(&shared, &run, 42, || Some("200 OK")).await, 0);
        assert_eq!(
            dpms_posts(&shared, &run, 98, || Some("409 Conflict")).await,
            1
        );
        assert_eq!(confirmed(), Some(42), "rejection preserves confirmed ID");
        assert_eq!(
            dpms_posts(&shared, &run, 98, || Some("409 Conflict")).await,
            0
        );
    }

    #[test]
    fn should_report_dpms_story_requires_all_three_claim_conditions() {
        // 触发 = claim 快照 dpms_required && 当时未链接 system_story_id && issue 关联。
        // 三条件穷举：任一不满足 → 不回写。
        let mut run = active_run(None, None);
        run.dpms_required = true;
        assert!(should_report_dpms_story(&run), "全条件命中 → 回写");

        // 缺键/false 灰度（旧 server / 回写成功后的 rerun 载荷 dpms_required=false）。
        run.dpms_required = false;
        assert!(!should_report_dpms_story(&run));

        // claim 时已链接（rerun 播种路径）→ 终态不再回写（防重复链接/409）。
        run.dpms_required = true;
        run.claim_system_story_id = Some(889001);
        assert!(!should_report_dpms_story(&run));

        // issue 关联缺失 / 纯空白（chat / autopilot 等非 issue 任务）→ 无回写语义。
        run.claim_system_story_id = None;
        run.issue_id = None;
        assert!(!should_report_dpms_story(&run));
        run.issue_id = Some("   ".into());
        assert!(!should_report_dpms_story(&run));
    }

    #[test]
    fn dpms_report_body_from_snapshot_maps_memory_keys_and_guards() {
        // M5-cn 载荷组装 + M5-cu 产品 ID：storyId 解析为正整数才可回写（键缺失/非数字/非正 →
        // None 整体不回写，不做启发式修复，服务端 dpms_story_missing 对账告警兜底）；
        // dpms.productId 合法时随行上送（DPMS 按产品隔离，组成 join key），缺失/非法 →
        // 只回传 story id（旧角色灰度兼容）；其余 dpms.* 键仍是角色自身预填/展示用，不消费。
        let snapshot = |records: Vec<Record>| Snapshot {
            project_id: "proj-1".into(),
            task_id: Some("local-task-1".into()),
            workspace_path: camino::Utf8PathBuf::new(),
            task_path: Some(camino::Utf8PathBuf::new()),
            workspace: Vec::new(),
            task: records,
            effective: Vec::new(),
            limits: json!({}),
        };
        let record = |key: &str, value: &str| Record {
            entry: Entry {
                key: key.into(),
                value: value.into(),
                desc: String::new(),
            },
            revision: "r1".into(),
        };

        // storyId / dpms.productId 两端 trim 后解析；记忆中的其他 DPMS 键（角色预填用）不进 body。
        assert_eq!(
            dpms_report_body_from_snapshot(&snapshot(vec![
                record("storyId", " 889001 "),
                record("storyName", "登录修复"),
                record("dpms.devUser", "张三"),
                record("dpms.productId", " 889121 "),
                record("dpms.productName", "码灵"),
            ])),
            Some(ReportDpmsStoryRequest {
                dpms_story_id: 889001,
                dpms_product_id: Some(889121),
            })
        );
        // 产品键缺失 → 只回传 story id（旧角色灰度兼容，body 与 M5-cn 单字段契约等价）。
        assert_eq!(
            dpms_report_body_from_snapshot(&snapshot(vec![record("storyId", "889001")])),
            Some(ReportDpmsStoryRequest {
                dpms_story_id: 889001,
                dpms_product_id: None,
            })
        );
        // 产品键非法（非数字/零/负数/空）→ 省略产品字段，但 story 关联照常回传。
        for bad in ["abc", "88.5", "0", "-5", ""] {
            assert_eq!(
                dpms_report_body_from_snapshot(&snapshot(vec![
                    record("storyId", "889001"),
                    record("dpms.productId", bad),
                ])),
                Some(ReportDpmsStoryRequest {
                    dpms_story_id: 889001,
                    dpms_product_id: None,
                }),
                "产品值 {bad:?} 必须判不可上送但不阻断 story 关联"
            );
        }
        // storyId 非数字 / 零 / 负数 / 键缺失 → 整体 None（不回写）。
        for bad in ["abc", "88.5", "0", "-5", ""] {
            assert_eq!(
                dpms_report_body_from_snapshot(&snapshot(vec![
                    record("storyId", bad),
                    record("dpms.productId", "889121"),
                ])),
                None,
                "storyId 值 {bad:?} 必须判不可回写"
            );
        }
        assert_eq!(
            dpms_report_body_from_snapshot(&snapshot(vec![record("storyName", "登录修复")])),
            None
        );
    }

    #[test]
    fn dpms_report_skip_reason_reports_first_unmet_guard() {
        // M5-cn 可观测性：守卫未命中不再静默——三条件各自短路，报告首个未满足项，
        // 「为何没回写」从日志一行可判（内网排查实例：dpms_required=false 需日志往返定位）。
        let run = |dpms_required: bool,
                   claim_system_story_id: Option<i64>,
                   issue_id: Option<&str>|
         -> ActiveRemoteRun {
            let mut run = active_run(None, None);
            run.dpms_required = dpms_required;
            run.claim_system_story_id = claim_system_story_id;
            run.issue_id = issue_id.map(str::to_string);
            run
        };
        // 全条件命中 → None（回写路径继续）。
        assert_eq!(
            dpms_report_skip_reason(&run(true, None, Some("iss-1"))),
            None
        );
        // 首个未满足项逐一报告（顺序即短路顺序）。
        assert_eq!(
            dpms_report_skip_reason(&run(false, None, Some("iss-1"))),
            Some("dpms_required=false in claim snapshot")
        );
        assert_eq!(
            dpms_report_skip_reason(&run(false, Some(1), None)),
            Some("dpms_required=false in claim snapshot")
        );
        assert_eq!(
            dpms_report_skip_reason(&run(true, Some(889001), Some("iss-1"))),
            Some("issue already linked at claim (system_story_id present)")
        );
        assert_eq!(
            dpms_report_skip_reason(&run(true, None, Some("  "))),
            Some("issue_id missing")
        );
    }

    #[test]
    fn explicit_removal_only_affects_matching_direct_task_in_its_workspace() {
        let row = |ws: &str, issue: Option<&str>, task_id: &str| {
            let mut row = completed(task_id, "2026-09-20T01:00:00Z");
            row.workspace_id = ws.into();
            row.issue_ref = issue.map(str::to_owned);
            row
        };
        let keep = vec![
            row("ws-A", Some("issue-1"), "rt-1"),
            row("ws-B", None, "rt-1"),
            row("ws-A", None, "rt-other"),
        ];
        let mut state = StateConfig::default();
        state.remote_completed_tasks = keep.clone();
        state.remote_completed_tasks.push(row("ws-A", None, "rt-1"));

        let locator = ("proj-1", "task-rt-1", "run-rt-1");
        state.remote_transcript_continuity = Some(
            [(String::from("rt-1"), Default::default())]
                .into_iter()
                .collect(),
        );
        for stale in [
            ("other", locator.1, locator.2),
            (locator.0, "other", locator.2),
            (locator.0, locator.1, "other"),
            (" ", locator.1, locator.2),
        ] {
            assert!(!remove_completed_task_entry(
                &mut state, "ws-A", "rt-1", stale, None
            ));
            assert!(
                state
                    .remote_transcript_continuity
                    .as_ref()
                    .unwrap()
                    .contains_key("rt-1")
            );
        }
        assert!(remove_completed_task_entry(
            &mut state, "ws-A", "rt-1", locator, None
        ));
        assert_eq!(state.remote_completed_tasks, keep);
        assert!(
            !state
                .remote_transcript_continuity
                .as_ref()
                .unwrap()
                .contains_key("rt-1")
        );
        assert!(!remove_completed_task_entry(
            &mut state, "ws-A", "rt-1", locator, None
        ));
        assert_eq!(state.remote_completed_tasks, keep);
    }

    #[test]
    fn finishing_a_new_task_for_the_same_issue_preserves_both_run_links() {
        let run = active_run(None, None);
        let mut second_run = run.clone();
        second_run.local_run_id = "another-run".into();
        let mut state = StateConfig::default();
        let first = completed_task_from_run("old-task", &run, "failed", "2026-12-07".into());
        let second =
            completed_task_from_run("new-task", &second_run, "completed", "2026-12-08".into());
        record_completed_task(&mut state, first.clone(), None);
        record_completed_task(&mut state, second.clone(), None);
        assert!(!remove_completed_task_entry(
            &mut state,
            &run.workspace_id,
            "old-task",
            (&run.local_project_id, &run.local_task_id, &run.local_run_id),
            None
        ));
        assert_eq!(state.remote_completed_tasks, vec![second, first]);
    }

    // ===== story dev/test 拆分：C1「终态历史保留类型快照」的接口层固化 =====

    #[test]
    fn completed_task_from_run_keeps_claim_kind_snapshot() {
        // 终态行的类型徽标唯一来源是 claim 落盘的 run.issue_kind（multica C1）。
        // 该字段若被改成 None / 常量，看板终态行会静默失去类型徽标——此处锁住「来源 = run」。
        for kind in ["dev", "test", "bug", "general"] {
            let entry = completed_task_from_run(
                "rt-1",
                &active_run(Some("标题"), Some(kind)),
                "completed",
                "2026-09-10T01:00:00Z".into(),
            );
            assert_eq!(entry.kind.as_deref(), Some(kind), "类型快照必须透传");
            assert_eq!(entry.status, "completed");
            assert_eq!(entry.title, "标题");
        }

        // 旧历史 / 无 issue 任务（claim 响应无 issue_kind）→ None：徽标不渲染，不臆造类型。
        let legacy = completed_task_from_run(
            "rt-2",
            &active_run(Some("标题"), None),
            "failed",
            "2026-09-10T01:00:00Z".into(),
        );
        assert!(legacy.kind.is_none());
        assert_eq!(legacy.status, "failed");

        // 行标签缺失/纯空白 → 回退 remote_task_id（终态行仍有可读标签）。
        let untitled = completed_task_from_run(
            "rt-3",
            &active_run(Some("   "), Some("dev")),
            "completed",
            "2026-09-10T01:00:00Z".into(),
        );
        assert_eq!(untitled.title, "rt-3");
        let no_title = completed_task_from_run(
            "rt-4",
            &active_run(None, None),
            "completed",
            "2026-09-10T01:00:00Z".into(),
        );
        assert_eq!(no_title.title, "rt-4");
    }

    #[test]
    fn dpms_write_late_terminal_cannot_replace_history_or_drop_current_run() {
        let old = active_run(None, None);
        let mut current = old.clone();
        current.local_project_id.push('2');
        let runtime = crate::multica::state::shared_state();
        let mut state = StateConfig::default();
        let original = completed("remote", "2026-09-10T01:00:00Z");
        state.remote_completed_tasks.push(original.clone());
        runtime
            .lock()
            .unwrap()
            .register_active_run("remote", current.clone());
        assert!(!finalize_terminal_state(
            &mut state, &runtime, "remote", &old, "failed", None
        ));
        assert_eq!(
            runtime.lock().unwrap().active_runs["remote"].local_project_id,
            current.local_project_id
        );
        assert_eq!(state.remote_completed_tasks, vec![original]);
        assert!(finalize_terminal_state(
            &mut state,
            &runtime,
            "remote",
            &current,
            "completed",
            None
        ));
        assert!(!runtime.lock().unwrap().active_runs.contains_key("remote"));
        assert_eq!(
            state.remote_completed_tasks[0].local_project_id,
            current.local_project_id
        );
        assert!(!finalize_terminal_state(
            &mut state, &runtime, "remote", &old, "failed", None
        ));
    }

    #[test]
    fn dpms_write_history_retains_claim_confirmed_id_without_a_post() {
        let mut run = active_run(None, None);
        run.claim_system_story_id = Some(42);
        assert_eq!(
            completed_task_from_run("remote", &run, "completed", String::new()).dpms_story_id,
            Some(42)
        );
    }

    #[test]
    fn completed_task_from_run_snapshots_dpms_report_state() {
        // 终态行「待回传 DPMS」徽标的数据源：dpms_required（claim 定版）+ confirmed_dpms_report
        // 载荷（仅记录 2xx 确认）。此处锁住「来源 = run 快照」——被改成常量会让
        // 徽标静默失真（该提醒的不提醒 / 已回传的仍提醒）。
        let mut run = active_run(Some("标题"), Some("dev"));
        run.dpms_required = true;
        let pending =
            completed_task_from_run("rt-1", &run, "completed", "2026-10-31T00:00:00Z".into());
        assert!(pending.dpms_required);
        assert!(
            pending.dpms_story_id.is_none(),
            "未回传 → None（徽标保持提醒）"
        );

        run.confirmed_dpms_report = Some(ReportDpmsStoryRequest {
            dpms_story_id: 889001,
            dpms_product_id: None,
        });
        let reported =
            completed_task_from_run("rt-2", &run, "completed", "2026-10-31T00:01:00Z".into());
        assert_eq!(
            reported.dpms_story_id,
            Some(889001),
            "已回传 → story id 快照（徽标即消）"
        );

        run.dpms_required = false;
        let untouched =
            completed_task_from_run("rt-3", &run, "failed", "2026-10-31T00:02:00Z".into());
        assert!(!untouched.dpms_required);
    }

    #[test]
    fn terminal_history_uses_latest_confirmation_from_same_live_run() {
        let snapshot = active_run(None, None);
        let mut live = snapshot.clone();
        live.confirmed_dpms_report = Some(ReportDpmsStoryRequest {
            dpms_story_id: 42,
            dpms_product_id: None,
        });
        let runtime = crate::multica::state::shared_state();
        runtime.lock().unwrap().register_active_run("remote", live);
        let mut state = StateConfig::default();
        assert!(finalize_terminal_state(
            &mut state,
            &runtime,
            "remote",
            &snapshot,
            "completed",
            None
        ));
        assert_eq!(state.remote_completed_tasks[0].dpms_story_id, Some(42));
    }

    #[test]
    fn record_completed_task_caps_history_at_limit() {
        // 超 MAX 的旧条目被截断（最新 MAX 条保留，仍按时间倒序）。
        let mut state = StateConfig::default();
        state.remote_transcript_continuity = Some(
            (0..(MAX_MULTICA_COMPLETED_HISTORY + 5))
                .map(|i| (format!("rt-{i}"), Default::default()))
                .collect(),
        );
        for i in 0..(MAX_MULTICA_COMPLETED_HISTORY + 5) {
            record_completed_task(
                &mut state,
                completed(&format!("rt-{i}"), "2026-08-06T00:00:00Z"),
                None,
            );
        }
        assert_eq!(
            state.remote_completed_tasks.len(),
            MAX_MULTICA_COMPLETED_HISTORY
        );
        let watermarks = state.remote_transcript_continuity.as_ref().unwrap();
        assert_eq!(watermarks.len(), MAX_MULTICA_COMPLETED_HISTORY);
        assert!(!watermarks.contains_key("rt-0"));
        // 最新写入（rt-(MAX+4)）在最前，最老被截断。
        assert_eq!(
            state.remote_completed_tasks[0].remote_task_id,
            format!("rt-{}", MAX_MULTICA_COMPLETED_HISTORY + 4)
        );
    }

    // ===== issue 完成输出传递：提取/扫描接口已下沉 handoff（attempt_completion_scan /
    // final_completion_probe），场景固化见 handoff 测试；此处不再重复桥接层副本 =====

    // ===== 终态后追问 run 的迟到 completion-output 补发（多 run 场景，纯函数固化）=====

    /// 直造一条 completed 历史条目（local_task_id / status / issue_ref 可指定——
    /// 迟到补发反查的三个命中维度）。
    fn history_entry(
        local_task_id: &str,
        status: &str,
        issue_ref: Option<&str>,
    ) -> RemoteCompletedTask {
        RemoteCompletedTask {
            remote_task_id: format!("rt-{local_task_id}"),
            local_task_id: local_task_id.into(),
            local_run_id: format!("run-{local_task_id}"),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            issue_ref: issue_ref.map(str::to_string),
            kind: Some("dev".into()),
            status: status.into(),
            title: format!("title-{local_task_id}"),
            completed_at: "2026-09-20T00:00:00Z".into(),
            dpms_required: false,
            dpms_story_id: None,
        }
    }

    #[test]
    fn find_completed_issue_task_allows_original_run_even_with_other_history_on_issue() {
        let mut state = StateConfig::default();
        state.remote_completed_tasks = vec![
            history_entry("lt-new", "completed", Some("iss-1")),
            history_entry("lt-1", "completed", Some("iss-1")),
        ];
        assert_eq!(
            find_completed_issue_task(&state, "proj-1", "lt-1", "run-lt-1"),
            Some(("ws-1".into(), "iss-1".into(), "rt-lt-1".into()))
        );
    }

    #[test]
    fn find_completed_issue_task_skips_failed_blank_issue_and_foreign_local_tasks() {
        // failed 任务无 done 流转、issue_ref 空/空白无补写对象、local_task_id 不同是别的任务
        // ——三者都必须落空，否则会把迟到输出补发到错误对象（含普通本地 run 误发）。
        for (status, issue) in [
            ("failed", Some("iss-1")),
            ("completed", None),
            ("completed", Some("   ")),
        ] {
            let mut state = StateConfig::default();
            state
                .remote_completed_tasks
                .push(history_entry("lt-1", status, issue));
            assert_eq!(
                find_completed_issue_task(&state, "proj-1", "lt-1", "run-lt-1"),
                None,
                "status={status} issue={issue:?} 不命中"
            );
        }
        // local_task_id 不同（普通本地 run / 其他任务）→ 落空。
        let mut state = StateConfig::default();
        state
            .remote_completed_tasks
            .push(history_entry("lt-other", "completed", Some("iss-1")));
        assert_eq!(
            find_completed_issue_task(&state, "proj-1", "lt-1", "run-lt-1"),
            None
        );
    }

    #[test]
    fn find_completed_issue_task_rejects_mismatched_project_task_or_run() {
        let mut state = StateConfig::default();
        state
            .remote_completed_tasks
            .push(history_entry("lt-1", "completed", Some("iss-1")));
        for (project, task, run) in [
            ("proj-2", "lt-1", "run-lt-1"),
            ("proj-1", "lt-other", "run-lt-1"),
            ("proj-1", "lt-1", "run-other"),
        ] {
            assert_eq!(find_completed_issue_task(&state, project, task, run), None);
        }
    }

    #[test]
    fn find_completed_issue_task_rejects_ambiguous_locator_before_checking_eligibility() {
        let eligible = history_entry("lt-1", "completed", Some("iss-1"));
        for (status, issue) in [
            ("completed", Some("iss-1")),
            ("failed", Some("iss-1")),
            ("completed", None),
        ] {
            let mut other = history_entry("lt-1", status, issue);
            other.remote_task_id = "rt-other".into();
            let mut state = StateConfig::default();
            state.remote_completed_tasks = vec![eligible.clone(), other];
            for _ in 0..2 {
                assert_eq!(
                    find_completed_issue_task(&state, "proj-1", "lt-1", "run-lt-1"),
                    None
                );
                state.remote_completed_tasks.reverse();
            }
        }
    }

    #[tokio::test]
    async fn late_completion_output_changed_binding_does_not_send_put() {
        let sync = WorkspaceSync::default();
        let original = *sync.binding().unwrap();
        *sync.binding().unwrap() += 1;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            MulticaClient::new(format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        tokio::select! {
            result = put_late_completion_output(&sync, original, &client, "ws", "issue", "output") => {
                assert!(matches!(result, Err(MulticaError::ConnectCancelled)));
            }
            _ = listener.accept() => panic!("late relay contacted the server after rebinding"),
        }
    }

    // ===== M5-bp：direct 模式远程任务完成门控（开发设计 §12.55，纯函数固化）=====

    /// 造一个在飞 run（`active_run` 基础上覆写 run_mode / issue_id——门控判定的两个维度）。
    fn gated_run(run_mode: &str, issue_id: Option<&str>) -> ActiveRemoteRun {
        let mut run = active_run(Some("标题"), Some("dev"));
        run.run_mode = run_mode.to_string();
        run.issue_id = issue_id.map(str::to_string);
        run
    }

    #[test]
    fn is_gated_direct_issue_run_requires_direct_mode_and_issue_link() {
        // direct + issue 关联 → 门控命中（run 收尾无块扣留、turn 收尾有块完成）。
        assert!(is_gated_direct_issue_run(&gated_run(
            "direct",
            Some("iss-1")
        )));
        // workflow / auto → 非 direct：graph/计划终态即 definition of done，走既有 fail-open 路径。
        assert!(!is_gated_direct_issue_run(&gated_run(
            "workflow",
            Some("iss-1")
        )));
        assert!(!is_gated_direct_issue_run(&gated_run(
            "auto",
            Some("iss-1")
        )));
        // 非 issue 来源（server chat/autopilot/quick-create）→ 协议块不注入、无门控依据。
        assert!(!is_gated_direct_issue_run(&gated_run("direct", None)));
        assert!(!is_gated_direct_issue_run(&gated_run(
            "direct",
            Some("   ")
        )));
    }

    #[test]
    fn is_workflow_issue_run_scopes_mid_workflow_push() {
        // M5-cg：仅 workflow + issue 关联 → 节点成功边界（NodeCompleted）即时上送通道命中。
        // auto 退出中途上送：动态编排的叶节点在装配时无法预知谁是最后一个（图运行中生长），
        // 交付统一由 `/complete` 终态路径整体携带 attempt 最后一块（后写胜）。
        assert!(is_workflow_issue_run(&gated_run("workflow", Some("iss-1"))));
        // auto / direct（不经此通道）/ 非 issue / 空白 issue → 不上送。
        assert!(!is_workflow_issue_run(&gated_run("auto", Some("iss-1"))));
        assert!(!is_workflow_issue_run(&gated_run("direct", Some("iss-1"))));
        assert!(!is_workflow_issue_run(&gated_run("workflow", None)));
        assert!(!is_workflow_issue_run(&gated_run("workflow", Some("   "))));
    }

    #[test]
    fn decide_run_completion_withholds_gated_run_without_block() {
        // 决策点 1 核心：direct + issue + 最终回复无 completion-output 块 → 扣留完成
        // （不上报终态、保留 active_runs/task_conversations，远端保持 running 供对话继续）。
        assert!(matches!(
            decide_run_completion(&gated_run("direct", Some("iss-1")), None),
            DirectCompletionDecision::Withhold
        ));
    }

    #[test]
    fn decide_run_completion_completes_gated_run_with_block() {
        // 有块 → complete，且 output 用块内容（交付摘要）而非 node_label（run 级标签无下游语义）。
        assert!(matches!(
            decide_run_completion(
                &gated_run("direct", Some("iss-1")),
                Some("交付说明".to_string())
            ),
            DirectCompletionDecision::Complete(ref output) if output == "交付说明"
        ));
    }

    #[test]
    fn decide_run_completion_passes_through_non_direct_and_non_issue() {
        // workflow / auto / 非 issue → 既有 fail-open 路径（run 终态驱动完成，块尽力附带不门控）。
        for run_mode in ["workflow", "auto"] {
            assert!(matches!(
                decide_run_completion(&gated_run(run_mode, Some("iss-1")), None),
                DirectCompletionDecision::Passthrough
            ));
        }
        assert!(matches!(
            decide_run_completion(&gated_run("direct", None), None),
            DirectCompletionDecision::Passthrough
        ));
    }

    #[test]
    fn gate_terminal_completion_output_strips_block_from_undesignated_node() {
        // M5-cj 会籍门禁在**终态交付**的应用（与中段快照同判据）：终态节点无会籍
        // （Prohibited / 未过解析器）却扫出块（格式模仿 / 引用前文块）→ 剥离，字段不发送
        // （multica 保留 issue 现值）。终态 `/complete` 是 auto 的唯一交付通道，此处不门禁
        // 即整个 M5-cj 资格集对 auto 形同虚设。
        assert_eq!(
            gate_terminal_completion_output(true, false, Some("伪交付".to_string())),
            None,
            "issue run + 无会籍节点 → 剥离"
        );
        // 有会籍（Final/Staged，装配侧判定并记入 designated_output_nodes）→ 放行。
        assert_eq!(
            gate_terminal_completion_output(true, true, Some("交付说明".to_string())),
            Some("交付说明".to_string())
        );
        // 非 issue：scan 未执行 block 恒 None；即便未来采集也不按会籍门（server 对非 issue
        // 任务静默忽略该字段）。
        assert_eq!(
            gate_terminal_completion_output(false, false, Some("本地交付".to_string())),
            Some("本地交付".to_string())
        );
        // 有会籍但没产出块 → 仍 None（near-miss 由交付日志另行观测）。
        assert_eq!(gate_terminal_completion_output(true, true, None), None);
    }

    // ---- M5-cj：completion_output 写序（事件回调入队 → 单消费者顺序执行）----

    fn snapshot_job(local_run: &str, node_id: &str) -> CompletionOutputJob {
        let mut run = gated_run("workflow", Some("iss-1"));
        run.local_run_id = local_run.to_string();
        CompletionOutputJob::Snapshot {
            run,
            node_id: node_id.to_string(),
            attempt_dir: format!("attempts/{local_run}"),
        }
    }

    fn complete_job(local_run: &str) -> CompletionOutputJob {
        let mut run = gated_run("workflow", Some("iss-1"));
        run.local_run_id = local_run.to_string();
        CompletionOutputJob::CompleteRun {
            remote_task_id: format!("remote-{local_run}"),
            run,
            node_label: "收尾".to_string(),
            node_id: format!("node-{local_run}"),
            attempt_dir: Some(format!("attempts/{local_run}")),
        }
    }

    #[tokio::test]
    async fn completion_output_queue_executes_jobs_in_fifo_order() {
        // M5-cj 写序回归（PR 评审 #2 根因固化）：入队序 = 执行序。首作业是 stalled PUT
        // （120ms 挂起）时，后入队的 `/complete` 不得先落——旧实现的两个并发 spawn 正是
        // 「早节点快照晚于终态写入落地、服务端后写胜」的乱序来源。
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let finished = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
        let recorded = finished.clone();
        let consumer = tokio::spawn(async move {
            drive_completion_output_jobs(rx, move |job| {
                let finished = finished.clone();
                async move {
                    let label = match job {
                        CompletionOutputJob::Snapshot { .. } => "snapshot",
                        CompletionOutputJob::CompleteRun { .. } => "complete",
                    };
                    if label == "snapshot" {
                        // 模拟 stalled PUT：挂起期间后续作业已在队列里。
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                    }
                    finished.lock().expect("test order lock").push(label);
                }
            })
            .await;
        });
        tx.send(snapshot_job("run-1", "node-a")).expect("enqueue");
        tx.send(complete_job("run-1")).expect("enqueue");
        tx.send(snapshot_job("run-2", "node-b")).expect("enqueue");
        drop(tx);
        consumer.await.expect("consumer task");
        assert_eq!(
            *recorded.lock().expect("test order lock"),
            vec!["snapshot", "complete", "snapshot"],
            "慢快照不得重排后续 /complete：FIFO = 事件序"
        );
    }
}

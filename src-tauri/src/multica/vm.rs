//! Multica 看板与执行摘要的展示 VM：issue 来自远端 workspace board；task 来自执行侧。

use std::collections::BTreeMap;

use gold_band::config::{DesktopLanguage, RemoteCompletedTask, RemoteWorkspaceRef};
use gold_band::prompts::{
    RUNTIME_REMOTE_TASK_ATTACHMENT_FAILURES, RUNTIME_REMOTE_TASK_COMPLETION_PROTOCOL,
    RUNTIME_REMOTE_TASK_CONTEXT, RUNTIME_REMOTE_TASK_DPMS_GATE, RUNTIME_REMOTE_TASK_HANDOFF_NOTE,
    RUNTIME_REMOTE_TASK_PARENT_OUTPUT, prompt_by_language, render,
};
use gold_band::provider::PromptHiddenSection;
use serde::Serialize;
use serde_json::json;

use crate::multica::client::{RemoteTask, ReportDpmsStoryRequest};
use crate::multica::markdown_source::markdown_source_to_plain_text;
use crate::multica::state::ActiveRemoteRun;

/// 远程任务行（camelCase，对齐 line 650 TS）。`auth_token` 永不入 VM（不回显执行凭证）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTaskVm {
    pub id: String,
    /// 来源侧工作项引用（翻译自 wire `issue_id`，中立词汇 `issue_ref`，不暴露 issue 语义）。
    pub issue_ref: Option<String>,
    /// pending / detail 原样透传 wire 状态；只有精确的 `queued` 才表示可领取。
    pub status: String,
    pub workspace_id: String,
    pub title: String,
    pub last_activity_at: Option<String>,
    /// 仅只读详情回填 composer 的可编辑文本（含任务上下文、指派说明与正文）；列表不预填。
    pub requirement: Option<String>,
    /// 本地 run 链接，供前端整行点击直达本地 conversation-run。
    /// queued 行（`from_pending`）恒 None（无可直达的本地会话）；running 行（`from_active_run`，
    /// 改动七：执行中任务也留在侧栏）与终态行（`from_completed`）构造时填入，其余构造器留 None。
    pub local_task_id: Option<String>,
    pub run_id: Option<String>,
    pub project_id: Option<String>,
    /// 工作项类型（中立词汇 `kind`，翻译自 wire `issue_kind`；`dev`|`test`|`bug`|`general`，
    /// story dev/test 拆分）。序列化为 `kind: string | null`。
    ///
    /// pending / detail 透传 wire 字段；active / completed 行取本地快照（`ActiveRemoteRun` /
    /// `RemoteCompletedTask` 的对应字段）。旧 server 不发、旧历史缺字段 → None，前端不渲染徽标。
    pub kind: Option<String>,
    /// test 任务就绪标记（服务端派生，翻译自 wire `is_ready`）。序列化为 `readiness: boolean | null`。
    ///
    /// 仅 pending / detail 行有意义（queued 才有「能否执行」的问题）；active（已领取执行中）
    /// 与 completed（终态）行恒 None，前端不渲染就绪态。旧 server 不发 → None。
    pub readiness: Option<bool>,
    /// issue 需求附件元数据（展示用，不下载）：仅 detail 构造回填，供 composer 在「点执行 →
    /// 进输入框」阶段展示附件可见性——文件本体仍在发送时（claim 响应带 mat_ 令牌后）由
    /// `stage_issue_attachments` 下载（详情阶段服务端不发令牌，无下载凭证）。pending / active /
    /// 终态行无附件展示需求，不回填（侧栏轮询不为无人消费的元数据增加负载）。旧 server
    /// 不发 `issue_attachments` → 空数组，前端不渲染。
    pub attachments: Vec<RemoteTaskAttachmentVm>,
    /// DPMS 需求「待回传」提醒（M5-cn 契约定版后的 UI 投影，前端渲染红色「DPMS」徽标）：
    /// true = 该任务需要创建 DPMS 需求且 story 关联尚未回传。三源合成——pending/detail 行 =
    /// wire `dpms_required == true` 且 issue 尚无 `system_story_id`；active 行 = claim 快照
    /// `dpms_required` 且已链接排除（`claim_system_story_id` 空）且本 run 尚未成功回传
    /// （`confirmed_dpms_report` 空）；completed 行 = 终态快照 `dpms_required && dpms_story_id.is_none()`。
    /// 不涉及 DPMS / 已回传 / 旧历史 / 旧 server → false，不渲染徽标。
    pub dpms_link_pending: bool,
    /// Only this task carries node evidence; other tasks on the issue remain independent.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub node_delivery_unavailable: bool,
}

/// issue 需求附件的详情投影：服务端 id 用于发送时排除附件；文件名和类型仅用于展示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTaskAttachmentVm {
    pub id: String,
    pub filename: String,
    pub content_type: Option<String>,
}

/// 远程看板身份及本轮成功读取的 workspace。读板不依赖本机是否认识任何 task。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteIssueBoardVm {
    pub binding_generation: u64,
    /// 当前任务来源（`desktop_remote_task_source` 指针取值，如 "multica"）——前端来源选择器
    /// 与 draft 绑定的通用层路由键（不变量 3）。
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

/// 同一工作区内实时执行或历史读取的独立响应。sync_complete 只描述本次读取的来源；
/// 历史读取不产生或撤销 queued / rerun 的实时资格。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteExecutionSummaryVm {
    pub runtime_id: Option<String>,
    pub binding_generation: u64,
    pub workspace_id: String,
    pub tasks: Vec<RemoteTaskVm>,
    pub sync_complete: bool,
}

pub(crate) fn normalized_issue_ref(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|id| !id.is_empty())
}

impl RemoteTaskVm {
    /// 远程 pending 列表行（可能已 dispatched）。`workspace_id` 来自其所属 workspace。
    pub fn from_pending(task: &RemoteTask, workspace_id: &str) -> Self {
        Self::from_remote(task, workspace_id)
    }

    /// 只读任务详情通过 [`detail_prefill`] 生成可编辑的起始输入。发送时沿用用户提交的文本，
    /// claim 只为 [`remote_task_hidden_section`] 提供执行上下文，不重新预填。
    pub fn from_detail(task: &RemoteTask, workspace_id: &str, language: DesktopLanguage) -> Self {
        let mut vm = Self::from_remote(task, workspace_id);
        vm.requirement = detail_prefill(task, language);
        // 附件元数据透传（展示投影）：文件本体不在详情阶段下载（无 mat_ 令牌），仅让输入框可见。
        vm.attachments = task
            .issue_attachments
            .iter()
            .map(|a| RemoteTaskAttachmentVm {
                id: a.id.clone(),
                filename: a.display_name(),
                content_type: a.content_type.clone(),
            })
            .collect();
        vm
    }

    /// 终态回看行（`remote_completed_tasks` 本地历史，改动六）。`completed_at` → `last_activity_at`
    /// （前端复用既有时间渲染；终态时间即「最近活动」），并填入本地 run 链接供整行点击直达会话。
    /// `project_id` 由调用方经 workspaces 列表解析（未绑定 workspace 不进列表，调用前已过滤）。
    pub fn from_completed(c: &RemoteCompletedTask, project_id: &str) -> Self {
        Self {
            id: c.remote_task_id.clone(),
            issue_ref: normalized_issue_ref(c.issue_ref.as_deref()).map(str::to_owned),
            // 本地历史 status 已是归一值（"completed" | "failed"），原样透传。
            status: c.status.clone(),
            workspace_id: c.workspace_id.clone(),
            title: display_title(Some(c.title.as_str()), &c.remote_task_id),
            last_activity_at: Some(c.completed_at.clone()),
            requirement: None,
            local_task_id: Some(c.local_task_id.clone()),
            run_id: Some(c.local_run_id.clone()),
            project_id: Some(project_id.to_string()),
            // 类型取本地快照（multica C1：终态行类型徽标不丢）；终态无「就绪」语义 → 恒 None。
            kind: c.kind.clone(),
            readiness: None,
            // 终态行无输入框展示场景，附件元数据不回填。
            attachments: Vec::new(),
            // 待回传 DPMS = 终态快照「要求创建且未回传」（旧历史缺字段缺省 false/None → 不渲染）。
            dpms_link_pending: c.dpms_required && c.dpms_story_id.is_none(),
            node_delivery_unavailable: false,
        }
    }

    /// 在飞执行行（`active_runs` 内存态，改动七）。status 固定 `running`——任务已被本 runtime 领取并 start，
    /// 处在执行中（既不在 server pending 池、也未进终态历史），补全后侧栏覆盖任务全生命周期
    /// （待领取 → 进行中 → 已完成）。`last_activity_at` 取 `started_at`（在飞任务的「最近活动」即启动时刻），
    /// 并填入本地 run 链接供整行点击直达进行中的会话（与终态行同路径）。title 空 → remote_task_id 兜底。
    /// `project_id` 由调用方经 workspaces 列表解析（与 `from_completed` 一致）。
    pub fn from_active_run(remote_task_id: &str, run: &ActiveRemoteRun, project_id: &str) -> Self {
        Self {
            id: remote_task_id.to_string(),
            issue_ref: normalized_issue_ref(run.issue_id.as_deref()).map(str::to_owned),
            status: "running".to_string(),
            workspace_id: run.workspace_id.clone(),
            title: display_title(run.title.as_deref(), remote_task_id),
            last_activity_at: Some(run.started_at.clone()),
            requirement: None,
            local_task_id: Some(run.local_task_id.clone()),
            run_id: Some(run.local_run_id.clone()),
            project_id: Some(project_id.to_string()),
            // 类型取 claim 时随 ActiveRemoteRun 落的快照；已领取执行中无「就绪」语义 → 恒 None。
            kind: run.issue_kind.clone(),
            readiness: None,
            // 执行中行无输入框展示场景，附件元数据不回填。
            attachments: Vec::new(),
            // 待回传 DPMS = claim 快照「要求创建 + 未预链接 + 本 run 尚未成功回传」
            //（与 bridge 回写守卫同源数据，回传成功后徽标即消）。
            dpms_link_pending: run.dpms_required && run.confirmed_dpms_story_id().is_none(),
            node_delivery_unavailable: false,
        }
    }

    fn from_remote(task: &RemoteTask, workspace_id: &str) -> Self {
        Self {
            id: task.id.clone(),
            issue_ref: normalized_issue_ref(task.issue_id.as_deref()).map(str::to_owned),
            status: task.status.clone(),
            workspace_id: workspace_id.to_string(),
            title: display_title(task.title.as_deref(), &task.id),
            last_activity_at: task.last_activity_at.clone(),
            // 不从 pending 摘要预填；只读取任务详情时由 from_detail 覆盖。
            requirement: None,
            local_task_id: None,
            run_id: None,
            project_id: None,
            // wire 字段透传并翻译为中立词汇（from_pending / from_detail 共用本构造；claim-at-send 门控数据源）。
            kind: task.issue_kind.clone(),
            readiness: task.is_ready,
            // pending 列表行不展示附件；仅 from_detail 覆盖（见字段注释）。
            attachments: Vec::new(),
            // 待回传 DPMS = wire「要求创建且 issue 尚无 story 关联」（与 claim 守卫同源判定；
            // 旧 server 缺键 → false 不渲染）。
            dpms_link_pending: task.dpms_required == Some(true) && task.system_story_id.is_none(),
            node_delivery_unavailable: task.has_node_evidence(),
        }
    }
}

/// 远程任务首条 prompt 的隐式上下文区段标题（前端以链接按钮展示、点开右侧工作区只读面板，
/// 与「Gold Band runtime context」等既有区段标题同级）。
pub(crate) const REMOTE_TASK_HIDDEN_SECTION_TITLE: &str = "Gold Band remote task context";

/// composer 预填：任务名称 → DPMS 溯源 → 上游交付说明 → 指派说明 → 需求正文。
/// 各块可选，块间空行分隔；正文来源优先级见 [`RemoteTask::requirement_text`]。
///
/// 任务名称（`thread_name`）是预填首行——远程任务从 multica 列表点入，输入框自身不带标题展示，
/// 名称行补齐任务身份上下文；标题由 [`title_block`] 解码（首行即标题本身，无标签前缀），缺省 /
/// 纯空白 → 跳过名称块。
/// 溯源字段全缺省 / 纯空白 → 跳过溯源块；`parent_output` 缺省 / 纯空白 → 跳过上游块（行为与引入
/// 各块前一致，版本解耦）；正文缺失但任一块存在 → 只发块（不丢信息）。分层依据：DPMS 溯源是
/// **用户需在发送前核对的目标环境信息**（发布计划 / 负责人 / 需求链接），上游交付说明是**子任务赖以
/// 执行的父任务交付内容**（部署/验证地址、变更范围、测试要点），二者都归 user 侧可见预填。
/// 正文不回退 title——名称块已保证标题在场，回退只会让无正文任务把标题重复一遍。
fn detail_prefill(task: &RemoteTask, language: DesktopLanguage) -> Option<String> {
    let blocks = [
        title_block(task),
        dpms_context_block(task, language),
        parent_output_block(task, language),
        requirement_block(task, language),
    ];
    let joined = blocks
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n");
    (!joined.trim().is_empty()).then_some(joined)
}

/// 指派说明独立限定执行范围；仅在它出现时为正文加标题，避免与说明混读。
fn requirement_block(task: &RemoteTask, language: DesktopLanguage) -> Option<String> {
    let body = task.requirement_text();
    let Some(note) = task
        .handoff_note
        .as_deref()
        .map(markdown_source_to_plain_text)
        .filter(|note| !note.trim().is_empty())
    else {
        return body;
    };
    #[derive(Serialize)]
    struct HandoffContext<'a> {
        handoff_note: &'a str,
        body: Option<&'a str>,
    }
    let context = HandoffContext {
        handoff_note: note.trim(),
        body: body.as_deref().filter(|text| !text.trim().is_empty()),
    };
    let template = prompt_by_language(language, RUNTIME_REMOTE_TASK_HANDOFF_NOTE);
    Some(render(template, context).expect("remote task handoff note template renders"))
}

/// 远程任务首条 prompt 的隐式上下文：
///
/// 1. 完成输出协议块（**direct 模式**且 issue 关联的任务才注入，M5-cg 收敛）——写侧协议指令收尾。
/// 2. 附件软失败清单块（M5-bu，issue 附件下载有失败才注入）——告知 agent 哪些需求附件未能落地，
///    需与用户确认替代来源（局部失败隔离：不阻断任务启动，但 agent 不得臆测缺失文件内容）。
/// 3. DPMS 创建门块（issue 关联且 `dpms_required` 为真，见 [`dpms_gate_block`]）。
///
/// DPMS 溯源、上游交付说明、指派说明与需求正文由 [`detail_prefill`] 预填 composer、
/// 用户可见可编辑，**同一份上下文只下发一次**（任何块若同时进区段会重复注入）。完成输出协议块**必须**
/// 留在隐式侧：它落在用户可编辑文本里时，误删即静默断链（agent 不再产出 `completion-output`，
/// issue done 时无输出可中继）。协议块属 runtime 决定的稳定执行上下文（AGENTS.md system/user prompt
/// 划分标准），随发送时 claim 响应取值，以 `<hidden>` 区段附在首条 prompt 需求正文之后（对齐
/// `scheduled_task_context` 隐式注入先例；发送前用户不再可见，会话内可点开审计）。
/// 三块全缺省时不创建隐式区段。
///
/// M5-cg 产出侧门禁：任务级冻结区段**只承载 direct 协议**——direct 的产出边界就是最终回复本身，
/// 任务级一份即准；工作流 / auto 的产出资格按**节点身份**各不相同（sink / 标记节点 / 验收节点才
/// 产出），冻结一份通用文本会让所有节点拿到同一套自我认定规则（M5-cf 内网回归根因）。编排形态的
/// 协议在节点装配时按指定渲染（引擎 [`gold_band::app::upstream`] + 桌面
/// `MulticaCompletionProtocolResolver`），冻结区段只留 DPMS 创建门与附件失败清单。
pub(crate) fn remote_task_hidden_section(
    task: &RemoteTask,
    language: DesktopLanguage,
    attachment_failures: &[AttachmentFailure],
    run_mode: &str,
) -> Option<PromptHiddenSection> {
    let content = [
        completion_protocol_block(task, language, run_mode),
        dpms_gate_block(task, language),
        attachment_failures_block(attachment_failures, language),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n\n");
    (!content.trim().is_empty()).then(|| PromptHiddenSection {
        title: REMOTE_TASK_HIDDEN_SECTION_TITLE.to_string(),
        content,
    })
}

/// DPMS 创建门块（`src/prompts/{zh-CN,en}/runtime/remote_task_dpms_gate.md`，M5-cl）。
///
/// 注入条件：issue 关联（`issue_id` 非空白）且 claim 载荷 `dpms_required == Some(true)`。
/// **模式无关**（direct/workflow/auto 统一为任务级事实注入——三种形态都无法按载荷跳转工作流
/// 节点，门只承载事实与写记忆契约，节点/角色行为由各自定义承载）。`dpms_required` 缺键/false
/// （含旧 server 灰度契约「缺键 = false」）→ None，全程无 DPMS 创建语义。模板无变量（指令
/// 恒定文案），空上下文渲染即原文；留在隐式侧的原因与完成输出协议块相同——落在用户可编辑
/// 预填里会被误删而静默断链，且属 runtime 决定的稳定执行上下文。溯源字段值仍在预填侧
/// （[`dpms_context_block`]，用户可见可核对），「同一上下文只下发一次」不破坏。
fn dpms_gate_block(task: &RemoteTask, language: DesktopLanguage) -> Option<String> {
    blank_to_none(task.issue_id.as_deref())?;
    if task.dpms_required != Some(true) {
        return None;
    }
    let template = prompt_by_language(language, RUNTIME_REMOTE_TASK_DPMS_GATE);
    let rendered = render(template, serde_json::json!({})).expect("remote task dpms gate renders");
    Some(rendered.trim().to_string())
}

/// 单个需求附件的下载软失败记录（M5-bu）：staging 阶段逐文件收集，渲染进隐式区段清单。
#[derive(Debug, Clone)]
pub(crate) struct AttachmentFailure {
    pub filename: String,
    pub reason: String,
}

/// 附件软失败清单块（`src/prompts/{zh-CN,en}/runtime/remote_task_attachment_failures.md`）。
///
/// 下载成功的需求附件走原生 attachment 通道（`authoring/inputs`，agent 直接拿到文件），
/// 不进区段；仅失败项需要 agent 知悉。清单为空 → None（不渲染块，行为与引入前一致）。
fn attachment_failures_block(
    failures: &[AttachmentFailure],
    language: DesktopLanguage,
) -> Option<String> {
    if failures.is_empty() {
        return None;
    }
    let template = prompt_by_language(language, RUNTIME_REMOTE_TASK_ATTACHMENT_FAILURES);
    let context = json!({
        "failures": failures
            .iter()
            .map(|f| json!({ "filename": f.filename, "reason": f.reason }))
            .collect::<Vec<_>>(),
    });
    let rendered =
        render(template, &context).expect("remote task attachment failures template renders");
    Some(rendered.trim().to_string())
}

/// 上游交付说明块（`src/prompts/{zh-CN,en}/runtime/remote_task_parent_output.md` 按语言渲染）。
///
/// wire `parent_output` 缺省 / 纯空白 → None（不渲染块）。三次调整后随 DPMS 溯源与需求正文一起进
/// composer 预填（[`detail_prefill`]，用户可见可编辑），不进隐式区段。纯上下文语义，无门控语义——
/// 是否执行仍按 `is_ready` 判定（父曾 done 又 reopen 时本块仍可能渲染）。
fn parent_output_block(task: &RemoteTask, language: DesktopLanguage) -> Option<String> {
    let parent_output = blank_to_none(task.parent_output.as_deref())?;
    let template = prompt_by_language(language, RUNTIME_REMOTE_TASK_PARENT_OUTPUT);
    let rendered = render(
        template,
        &ParentOutputTemplateContext {
            parent_output: &parent_output,
        },
    )
    .expect("remote task parent output template renders");
    Some(rendered.trim().to_string())
}

/// 完成输出协议块（`src/prompts/{zh-CN,en}/runtime/remote_task_completion_protocol.md`）。
///
/// **注入条件：direct 模式 + issue 关联任务**（`issue_id` 非空白、`run_mode` 为
/// [`crate::multica::state::REMOTE_RUN_MODE_DIRECT`]）。M5-cg 起 direct 专属——编排形态
/// （workflow / auto）的协议按节点身份在装配时注入（见 [`remote_task_hidden_section`] 文档），
/// 冻结段不再承载。非 issue 来源任务（chat / autopilot / quick-create）无 issue done 流转，
/// 指令无人消费 → 不注入。不看 `issue_kind`——是否真有下游子任务无法从 claim 响应得知，
/// 顶层无子的输出无人消费、无害（multica 侧「一律带」亦成立）。
fn completion_protocol_block(
    task: &RemoteTask,
    language: DesktopLanguage,
    run_mode: &str,
) -> Option<String> {
    blank_to_none(task.issue_id.as_deref())?;
    if run_mode != crate::multica::state::REMOTE_RUN_MODE_DIRECT {
        return None;
    }
    let template = prompt_by_language(language, RUNTIME_REMOTE_TASK_COMPLETION_PROTOCOL);
    // 模板无变量（协议指令恒定文案），空上下文渲染即原文。
    let rendered =
        render(template, serde_json::json!({})).expect("remote task completion protocol renders");
    Some(rendered.trim().to_string())
}

/// 上游交付说明模板上下文（minijinja strict：`{{ parent_output }}` 单变量）。
#[derive(Serialize)]
struct ParentOutputTemplateContext<'a> {
    parent_output: &'a str,
}

/// 侧栏行标题（三源统一：pending / 在飞 / 终态）：`thread_name` 与需求正文同为 web 侧
/// 序列化产出，统一过 [`markdown_source_to_plain_text`] 解码（防 `\_`/HTML 残留直接透传到
/// 列表行，与 composer 预填首行 [`title_block`] 同一渲染口径）；缺失 / 纯空白 / 解码后空白
/// → `fallback`（remote_task_id，兑现 client.rs 的兜底约定——每行都有可辨识标签）。
fn display_title(raw: Option<&str>, fallback: &str) -> String {
    raw.map(markdown_source_to_plain_text)
        .map(|decoded| decoded.trim().to_string())
        .filter(|decoded| !decoded.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

/// 任务名称块：解码后的标题本身即预填首行（M5-cc 起无「任务名称：/Task name: 」标签前缀，
/// 标签随模板一并删除——无语言差异、无装饰文案的模板没有存在意义）。
///
/// `thread_name` 缺省 / 纯空白 → None（不渲染块，行为与引入前一致，版本解耦）。标题与正文
/// 同过 [`markdown_source_to_plain_text`]——`thread_name` 同为 web 侧序列化产出，防 `\_`/
/// HTML 残留直接透传到输入框首行。
fn title_block(task: &RemoteTask) -> Option<String> {
    let title = markdown_source_to_plain_text(&blank_to_none(task.title.as_deref())?);
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    Some(title.to_string())
}

/// DPMS 溯源块（`src/prompts/{zh-CN,en}/runtime/remote_task_context.md` 按语言渲染）。
///
/// 5 个溯源字段全部缺省 / 纯空白 → None（不渲染块、不拼正文）。字符串字段逐个空白过滤，
/// 与 [`RemoteTask::requirement_text`] 的空白过滤惯例一致。
fn dpms_context_block(task: &RemoteTask, language: DesktopLanguage) -> Option<String> {
    let context = RemoteTaskContextTemplateContext {
        release_plan_id: task.release_plan_id,
        dev_user: blank_to_none(task.dev_user.as_deref()),
        test_user: blank_to_none(task.test_user.as_deref()),
        business_story_id: task.business_story_id,
        origin_url: blank_to_none(task.origin_url.as_deref()),
        dpms_product_id: task.dpms_product_id,
        system_story_id: task.system_story_id,
    };
    if context.is_empty() {
        return None;
    }
    let template = prompt_by_language(language, RUNTIME_REMOTE_TASK_CONTEXT);
    let rendered = render(template, &context).expect("remote task context template renders");
    Some(rendered.trim().to_string())
}

/// 纯空白字符串 → None（模板按 `{% if %}` 跳过该行）。
fn blank_to_none(value: Option<&str>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty()).map(str::to_string)
}

/// 远程任务溯源模板上下文（minijinja strict：字段恒序列化为 null/值，`{% if null %}` 为假）。
#[derive(Serialize)]
struct RemoteTaskContextTemplateContext {
    release_plan_id: Option<i64>,
    dev_user: Option<String>,
    test_user: Option<String>,
    business_story_id: Option<i64>,
    origin_url: Option<String>,
    dpms_product_id: Option<i64>,
    system_story_id: Option<i64>,
}

impl RemoteTaskContextTemplateContext {
    fn is_empty(&self) -> bool {
        self.release_plan_id.is_none()
            && self.dev_user.is_none()
            && self.test_user.is_none()
            && self.business_story_id.is_none()
            && self.origin_url.is_none()
            && self.dpms_product_id.is_none()
            && self.system_story_id.is_none()
    }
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

/// 待决上游拉取槽（M5-cj 卡片水合）：重进会话后恢复「拉取决策卡片/等待态」的数据源。
/// `task_id` 为本地任务 display id（前端对话归属键）、`task_title` 取自 run 快照；`retried`
/// 标识「继续等待」已选过一轮（前端水合时直接进入等待态而非选择态）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MulticaUpstreamPullPendingVm {
    pub task_id: String,
    pub run_id: String,
    pub node_id: String,
    pub parent_issue_id: String,
    pub task_title: Option<String>,
    pub retried: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试夹具：最小可用 `RemoteTask`（字段缺省与 wire 缺键同形）。
    fn fixture_task(id: &str) -> RemoteTask {
        RemoteTask {
            id: id.into(),
            status: "queued".into(),
            ..Default::default()
        }
    }

    /// 测试夹具：最小可用 `ActiveRemoteRun`（claim 快照字段缺省）。
    fn fixture_active_run(_remote_task_id: &str) -> ActiveRemoteRun {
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
            run_mode: "direct".into(),
            dpms_required: false,
            claim_system_story_id: None,
            confirmed_dpms_report: None,
            rejected_dpms_report: None,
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
            dpms_required: false,
            dpms_story_id: None,
        }
    }

    #[test]
    fn all_execution_sources_normalize_issue_references() {
        for (raw, expected) in [("  ", None), (" i-1 ", Some("i-1"))] {
            let mut task = fixture_task("t");
            task.issue_id = Some(raw.into());
            let mut active = fixture_active_run("t");
            active.issue_id = Some(raw.into());
            let mut terminal = fixture_completed("t");
            terminal.issue_ref = Some(raw.into());
            for row in [
                RemoteTaskVm::from_pending(&task, "ws-1"),
                RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::En),
                RemoteTaskVm::from_active_run("t", &active, "p"),
                RemoteTaskVm::from_completed(&terminal, "p"),
            ] {
                assert_eq!(row.issue_ref.as_deref(), expected);
            }
        }
    }

    #[test]
    fn pending_and_detail_preserve_exact_wire_status() {
        let mut task = fixture_task("rt-1");
        for status in [
            "queued",
            "dispatched",
            "running",
            "future-state",
            "QUEUED",
            "",
        ] {
            task.status = status.into();
            assert_eq!(RemoteTaskVm::from_pending(&task, "ws-1").status, status);
            assert_eq!(
                RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::En).status,
                status
            );
        }
    }

    #[test]
    fn from_pending_maps_fields() {
        let task = RemoteTask {
            id: "t-1".into(),
            issue_id: Some("iss-1".into()),
            status: "queued".into(),
            auth_token: Some("secret".into()),
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Fix bug".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: None,
            last_activity_at: Some("2026-08-04T10:00:00Z".into()),
            issue_kind: Some("dev".into()),
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let vm = RemoteTaskVm::from_pending(&task, "ws-1");
        assert_eq!(vm.id, "t-1");
        assert_eq!(vm.issue_ref.as_deref(), Some("iss-1"));
        assert_eq!(vm.status, "queued");
        assert_eq!(vm.workspace_id, "ws-1");
        assert_eq!(vm.title, "Fix bug");
        // pending 列表不预填，只有读取详情才填入 requirement。
        assert!(vm.requirement.is_none());
        // story 拆分：pending 行透传 wire 类型；无就绪标记（dev 不受门控）→ None。
        assert_eq!(vm.kind.as_deref(), Some("dev"));
        assert!(vm.readiness.is_none());
        // auth_token 永不入 VM（执行凭证不回显）。
    }

    #[test]
    fn from_pending_passes_through_test_readiness() {
        // test 行：issue_kind 与 is_ready 均透传（看板置灰 + canClaim 谓词的数据源）。
        let task = RemoteTask {
            id: "t-9".into(),
            issue_id: None,
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Test login".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: None,
            last_activity_at: None,
            issue_kind: Some("test".into()),
            is_ready: Some(false),
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let vm = RemoteTaskVm::from_pending(&task, "ws-1");
        assert_eq!(vm.kind.as_deref(), Some("test"));
        assert_eq!(vm.readiness, Some(false));

        // detail 同源（claim-at-send 门控读它）——两构造共用 from_remote，一并锁定。
        let detail = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn);
        assert_eq!(detail.kind.as_deref(), Some("test"));
        assert_eq!(detail.readiness, Some(false));
    }

    #[test]
    fn from_detail_surfaces_issue_attachments_metadata() {
        // 输入框附件可见性：detail 构造透出元数据投影（display_name 回退 + content_type 透传），
        // pending 构造不透出（侧栏行无展示需求）。
        let task: RemoteTask = serde_json::from_value(json!({
            "id": "t-1",
            "status": "queued",
            "issue_attachments": [
                {"id": "att-1", "filename": "  多值测试样本.zip ", "content_type": "application/zip"},
                {"id": "att-2", "filename": "   "}
            ]
        }))
        .unwrap();
        let vm = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn);
        assert_eq!(vm.attachments.len(), 2);
        assert_eq!(
            serde_json::to_value(&vm).unwrap()["attachments"][0]["id"],
            "att-1"
        );
        assert_eq!(vm.attachments[0].filename, "多值测试样本.zip");
        assert_eq!(
            vm.attachments[0].content_type.as_deref(),
            Some("application/zip")
        );
        // 空文件名回退附件 id（与软失败清单同一展示名事实源）。
        assert_eq!(vm.attachments[1].filename, "att-2");
        assert_eq!(vm.attachments[1].content_type, None);

        let pending = RemoteTaskVm::from_pending(&task, "ws-1");
        assert!(pending.attachments.is_empty());
    }

    #[test]
    fn from_detail_fills_requirement_from_source_priority() {
        // 任务详情正文取来源优先级首个非空值；标题单独预填。
        let task = RemoteTask {
            id: "t-1".into(),
            issue_id: Some("iss-1".into()),
            status: "queued".into(),
            auth_token: Some("secret".into()),
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Thread name".into()),
            quick_create_prompt: Some("Full prompt body".into()),
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: None,
            last_activity_at: Some("2026-08-04T10:00:00Z".into()),
            issue_kind: None,
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let vm = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn);
        let requirement = vm.requirement.expect("requirement prefilled");
        // M5-ca：预填以任务名称块开头（无 DPMS/上游块 → 名称行 + 空行 + 正文）。
        assert_eq!(requirement, "Thread name\n\nFull prompt body");
        // 完成输出协议块不进预填（隐式注入，见 remote_task_hidden_section 测试；上游交付说明进预填）。
        assert!(!requirement.contains("completion-output"));
        // title 与 requirement 各司其职（title 仍是 thread_name，不混进正文）。
        assert_eq!(vm.title, "Thread name");

        // issue 场景（无来源字段）→ 正文缺失；预填只剩任务名称块（标题不重复当正文，M5-ca）。
        let issue = RemoteTask {
            id: "t-2".into(),
            issue_id: None,
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Login bug".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: None,
            last_activity_at: None,
            issue_kind: None,
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        assert_eq!(
            RemoteTaskVm::from_detail(&issue, "ws-1", DesktopLanguage::ZhCn)
                .requirement
                .as_deref(),
            Some("Login bug")
        );

        // issue 带 body（改动四：任务详情端点回填 issue_description）→ requirement 取正文而非标题。
        let issue_body = RemoteTask {
            id: "t-3".into(),
            issue_id: Some("iss-3".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Login bug".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: Some("Steps to repro...".into()),
            last_activity_at: None,
            issue_kind: None,
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let vm_body = RemoteTaskVm::from_detail(&issue_body, "ws-1", DesktopLanguage::ZhCn);
        // 无 DPMS 字段 → 名称行 + 空行 + 正文（issue_description 优先级不变；协议块走隐式注入）。
        assert_eq!(
            vm_body.requirement.as_deref(),
            Some("Login bug\n\nSteps to repro...")
        );
        // title 仍是 thread_name，不混进正文。
        assert_eq!(vm_body.title, "Login bug");
    }

    #[test]
    fn from_detail_omits_blank_handoff_and_empty_body_heading() {
        let mut task = fixture_task("t");
        task.issue_description = Some("原文\n第二行\n".into());
        for note in [None, Some(" \n\t"), Some("<p>&nbsp;</p>")] {
            task.handoff_note = note.map(str::to_owned);
            assert_eq!(
                RemoteTaskVm::from_detail(&task, "ws", DesktopLanguage::ZhCn).requirement,
                task.issue_description
            );
        }

        task.handoff_note = Some("仅验收登录".into());
        for body in [None, Some(" \n\t"), Some("<p>&nbsp;</p>")] {
            task.issue_description = body.map(str::to_owned);
            assert_eq!(
                RemoteTaskVm::from_detail(&task, "ws", DesktopLanguage::ZhCn)
                    .requirement
                    .as_deref(),
                Some("【指派说明】\n请优先按以下范围执行：\n仅验收登录")
            );
        }
    }

    #[test]
    fn from_detail_preserves_handoff_and_non_issue_body_as_literal_text() {
        let mut task = fixture_task("t");
        task.handoff_note = Some("dev\\_app &amp; QA\n{{ scope }} `<p>`".into());
        task.chat_message = Some("a &lt;b&gt;<br>路径 `a\\_b`".into());
        task.autopilot_description = Some("lower priority".into());
        assert!(
            RemoteTaskVm::from_pending(&task, "ws")
                .requirement
                .is_none()
        );
        for language in [DesktopLanguage::En, DesktopLanguage::JaJp] {
            let vm = RemoteTaskVm::from_detail(&task, "ws", language);
            assert_eq!(
                vm.requirement.as_deref(),
                Some(concat!(
                    "[Assignment instructions]\nPrioritize the following scope:\n",
                    "dev_app & QA\n{{ scope }} `<p>`\n\n",
                    "[Task content]\na <b>\n路径 `a\\_b`"
                ))
            );
        }
    }

    #[test]
    fn from_detail_prepends_task_title_block() {
        // M5-ca：任务名称块是预填首块——输入框第一行即任务身份，先于 DPMS/上游/正文；首行即
        // 标题本身（M5-cc 去标签，无语言分支）；标题过 markdown_source_to_plain_text
        // （与正文同一解码边界，thread_name 同为 web 侧产出）。
        let task: RemoteTask = serde_json::from_value(json!({
            "id": "t-1",
            "status": "queued",
            "thread_name": "包名 my\\_app 修复",
            "issue_description": "正文"
        }))
        .unwrap();
        let requirement = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn)
            .requirement
            .expect("requirement prefilled");
        assert!(requirement.starts_with("包名 my_app 修复\n\n正文"));

        // 标题缺省 / 纯空白 → 跳过名称块（行为与引入前一致，版本解耦）。
        let no_title: RemoteTask = serde_json::from_value(json!({
            "id": "t-2",
            "status": "queued",
            "thread_name": "   ",
            "issue_description": "正文"
        }))
        .unwrap();
        assert_eq!(
            RemoteTaskVm::from_detail(&no_title, "ws-1", DesktopLanguage::ZhCn)
                .requirement
                .as_deref(),
            Some("正文")
        );
    }

    #[test]
    fn from_detail_prepends_dpms_context_block_to_requirement() {
        // DPMS 溯源字段存在（issue 任务 + server 已同步 DPMS，2026-09-17 任务接口新增字段）
        // → composer 预填 = 溯源块 + 空行 + 需求正文（用户发送前可核对目标环境）。
        let task = RemoteTask {
            id: "t-1".into(),
            issue_id: Some("iss-1".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Fix login".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: Some("Steps to repro...".into()),
            last_activity_at: None,
            issue_kind: Some("dev".into()),
            is_ready: Some(true),
            release_plan_id: Some(538181),
            dev_user: Some("alice,bob".into()),
            test_user: Some("carol".into()),
            business_story_id: Some(674290),
            origin_url: Some("https://dpms.example.com/story/674290".into()),
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let vm = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn);
        let requirement = vm.requirement.expect("requirement prefilled");
        // 名称块在最前，溯源块次之、正文在后（用户先见任务身份，再核对目标环境，再读/改需求）。
        assert!(requirement.starts_with("Fix login\n\n本任务来自 DPMS 关联的工作项"));
        assert!(requirement.contains("- 发布计划 ID: 538181"));
        assert!(requirement.contains("- 开发负责人: alice,bob"));
        assert!(requirement.contains("- 测试负责人: carol"));
        assert!(requirement.contains("- 业务需求 ID: 674290"));
        assert!(requirement.contains("- 需求链接: https://dpms.example.com/story/674290"));
        assert!(requirement.ends_with("Steps to repro..."));
        assert!(requirement.find("Fix login").unwrap() < requirement.find("需求溯源信息").unwrap());
        assert!(
            requirement.find("需求溯源信息").unwrap()
                < requirement.find("Steps to repro...").unwrap()
        );

        // 预填不得包含隐式侧协议块（落在用户可编辑文本里 = 误删即静默断链）。
        assert!(!requirement.contains("completion-output"));

        // 英文语言 → 同一数据渲染英文模板（名称块 + 溯源块双语同构）。
        let requirement_en = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::En)
            .requirement
            .expect("requirement prefilled");
        assert!(
            requirement_en.starts_with("Fix login\n\nThis task comes from a DPMS-linked work item")
        );
        assert!(requirement_en.contains("- Release plan ID: 538181"));
        assert!(
            requirement_en.contains("- Requirement link: https://dpms.example.com/story/674290")
        );
        assert!(requirement_en.ends_with("Steps to repro..."));
    }

    #[test]
    fn from_detail_without_dpms_fields_keeps_plain_requirement() {
        // DPMS 字段全缺省（非 issue 任务 / 旧 server / 未同步 DPMS 的 issue）→ 预填退化为纯正文
        // （行为与引入溯源块前一致，版本解耦）；issue 关联时协议块仍走隐式区段。
        let task = RemoteTask {
            id: "t-2".into(),
            issue_id: Some("iss-2".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Login bug".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: Some("Steps...".into()),
            last_activity_at: None,
            issue_kind: None,
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        assert_eq!(
            RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn).requirement,
            Some("Login bug\n\nSteps...".into())
        );

        // 纯空白字符串字段视为缺失（逐字段空白过滤）：只剩一个非空白字段也渲染，空白字段不出行。
        let task_blank = RemoteTask {
            dev_user: Some("   ".into()),
            origin_url: Some("https://dpms.example.com/story/1".into()),
            ..task
        };
        let requirement_blank =
            RemoteTaskVm::from_detail(&task_blank, "ws-1", DesktopLanguage::ZhCn)
                .requirement
                .expect("requirement prefilled");
        assert!(requirement_blank.contains("- 需求链接: https://dpms.example.com/story/1"));
        assert!(!requirement_blank.contains("开发负责人"));

        // 正文缺失但溯源存在 → 只发块（不丢身份信息）。
        let task_block_only = RemoteTask {
            issue_description: None,
            title: None,
            ..task_blank
        };
        let block_only = RemoteTaskVm::from_detail(&task_block_only, "ws-1", DesktopLanguage::ZhCn)
            .requirement
            .expect("dpms block only");
        assert!(block_only.contains("- 需求链接: https://dpms.example.com/story/1"));
        assert!(!block_only.contains("Steps..."));
    }

    #[test]
    fn remote_task_hidden_section_excludes_prefilled_dpms_block() {
        // 同一份上下文只下发一次：DPMS 溯源已在 composer 预填（用户可见），区段里必须不含它，
        // 否则模型会收到两份。区段只承载完成输出协议（上游交付说明亦在预填侧，
        // 见 from_detail_prefills_upstream_handoff_between_dpms_and_body）。
        let task = RemoteTask {
            id: "t-1".into(),
            issue_id: Some("iss-1".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Fix login".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: Some("Steps to repro...".into()),
            last_activity_at: None,
            issue_kind: Some("dev".into()),
            is_ready: Some(true),
            release_plan_id: Some(538181),
            dev_user: Some("alice,bob".into()),
            test_user: Some("carol".into()),
            business_story_id: Some(674290),
            origin_url: Some("https://dpms.example.com/story/674290".into()),
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let section = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], "direct")
            .expect("hidden section assembled");
        assert_eq!(section.title, REMOTE_TASK_HIDDEN_SECTION_TITLE);
        let content = section.content;
        assert!(!content.contains("DPMS"));
        assert!(!content.contains("538181"));
        assert!(!content.contains("alice,bob"));
        assert!(!content.contains("Steps to repro..."));
        assert!(content.contains("completion-output"));
        // 英文侧同构（溯源块同样不进区段）。
        let section_en = remote_task_hidden_section(&task, DesktopLanguage::En, &[], "direct")
            .expect("hidden section");
        assert!(!section_en.content.contains("DPMS"));
        assert!(section_en.content.contains("completion-output"));
    }

    #[test]
    fn remote_task_hidden_section_freezes_protocol_only_for_direct_runs() {
        // M5-cg 产出侧门禁：issue 关联任务在 direct 模式冻结完成输出协议；workflow / auto 的
        // 协议按节点身份在装配时注入（MulticaCompletionProtocolResolver），冻结区段只承载
        // 附件失败清单（无失败 → 无区段）——不再给所有节点同一份通用协议文本。
        let task = RemoteTask {
            id: "t-2".into(),
            issue_id: Some("iss-2".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Fix login".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: Some("Steps to repro...".into()),
            last_activity_at: None,
            issue_kind: Some("dev".into()),
            is_ready: Some(true),
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        for mode in ["workflow", "auto"] {
            assert!(
                remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], mode).is_none(),
                "{mode} run must not freeze the completion protocol"
            );
        }
        // 有附件失败 → 区段仍在（清单块），但不得混入协议正文。
        let failures = vec![AttachmentFailure {
            filename: "spec.pdf".into(),
            reason: "HTTP 404".into(),
        }];
        let section =
            remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &failures, "workflow")
                .expect("failures-only section");
        assert!(!section.content.contains("completion-output"));
        assert!(section.content.contains("spec.pdf"));
        // direct 仍冻结协议正文（既有行为不变）。
        let direct = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], "direct")
            .expect("direct protocol section");
        assert!(direct.content.contains("completion-output"));
    }

    // ===== M5-cl：DPMS 创建门块（模式无关）+ 溯源块新行 =====

    #[test]
    fn remote_task_hidden_section_injects_dpms_gate_only_when_required() {
        // 门块注入条件：issue 关联 + dpms_required == Some(true)（claim 快照）。模式无关——
        // workflow / auto 无任务级协议块，但门是任务级事实，三种形态同样注入。
        let task = RemoteTask {
            id: "t-dpms".into(),
            issue_id: Some("iss-dpms".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: None,
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: None,
            last_activity_at: None,
            issue_kind: Some("dev".into()),
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: Some(true),
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        // direct：协议块 + 门块同区段（门块承载写记忆契约，不与溯源预填重复）。
        let direct = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], "direct")
            .expect("direct section with dpms gate");
        assert!(direct.content.contains("completion-output"));
        assert!(direct.content.contains("本任务包含 DPMS 系统需求创建环节"));
        assert!(direct.content.contains("`storyId`"));
        // workflow / auto：无协议块但门块仍在（此前该形态无区段，现在有门即有区段）。
        for mode in ["workflow", "auto"] {
            let section = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], mode)
                .unwrap_or_else(|| panic!("{mode} section must exist with dpms gate"));
            assert!(!section.content.contains("completion-output"));
            assert!(section.content.contains("本任务包含 DPMS 系统需求创建环节"));
        }
        // 英文同构。
        let section_en = remote_task_hidden_section(&task, DesktopLanguage::En, &[], "workflow")
            .expect("en section with dpms gate");
        assert!(section_en.content.contains("DPMS system story creation"));

        // dpms_required 缺键（旧 server 灰度「缺键 = false」）/ 显式 false（回写后 rerun 载荷）
        // → 无门块；direct 区段退回纯协议块，workflow + 无失败 → 无区段（既有行为不变）。
        let mut not_required = task.clone();
        not_required.dpms_required = None;
        let direct_legacy =
            remote_task_hidden_section(&not_required, DesktopLanguage::ZhCn, &[], "direct")
                .expect("protocol-only section");
        assert!(direct_legacy.content.contains("completion-output"));
        assert!(!direct_legacy.content.contains("DPMS 系统需求创建"));
        assert!(
            remote_task_hidden_section(&not_required, DesktopLanguage::ZhCn, &[], "workflow")
                .is_none(),
            "workflow + dpms_required 缺键 + 无失败 → 无区段"
        );
        not_required.dpms_required = Some(false);
        assert!(
            remote_task_hidden_section(&not_required, DesktopLanguage::ZhCn, &[], "workflow")
                .is_none(),
            "dpms_required 显式 false 同缺键语义"
        );

        // issue 关联缺失（chat / autopilot 等非 issue 任务）→ 即便 dpms_required=true 也无门块。
        let mut non_issue = task;
        non_issue.issue_id = None;
        assert!(
            remote_task_hidden_section(&non_issue, DesktopLanguage::ZhCn, &[], "workflow")
                .is_none(),
            "非 issue 任务无 DPMS 门语义"
        );
    }

    #[test]
    fn from_detail_dpms_block_renders_product_and_system_story_lines() {
        // M5-cl 溯源块新行：dpms_product_id（产品必答推荐值）/ system_story_id（rerun 已链接）
        // 进 composer 预填（用户可见可核对），与既有五行同一块、按模板行序渲染。
        let task = RemoteTask {
            id: "t-prov".into(),
            issue_id: Some("iss-prov".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Fix login".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: Some("Steps...".into()),
            last_activity_at: None,
            issue_kind: Some("dev".into()),
            is_ready: None,
            release_plan_id: Some(538181),
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: Some(false),
            system_story_id: Some(889001),
            dpms_product_id: Some(100943),
            ..Default::default()
        };
        let requirement = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn)
            .requirement
            .expect("requirement prefilled");
        assert!(requirement.contains("- 发布计划 ID: 538181"));
        assert!(requirement.contains("- 产品 ID（任务指定）: 100943"));
        assert!(requirement.contains("- 已创建 DPMS 需求 ID: 889001"));
        // 行序：产品 / 已创建需求行在既有五行之后、正文之前。
        let product = requirement.find("产品 ID").unwrap();
        let story = requirement.find("已创建 DPMS 需求 ID").unwrap();
        let plan = requirement.find("发布计划 ID").unwrap();
        assert!(plan < product && product < story);
        assert!(requirement.ends_with("Steps..."));

        // 英文同构。
        let requirement_en = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::En)
            .requirement
            .expect("requirement prefilled");
        assert!(requirement_en.contains("- Product ID (task-specified): 100943"));
        assert!(requirement_en.contains("- Created DPMS story ID: 889001"));

        // 两键缺省 → 新行不渲染（旧载荷行为不变，版本解耦）。
        let legacy = RemoteTask {
            system_story_id: None,
            dpms_product_id: None,
            ..task
        };
        let requirement_legacy = RemoteTaskVm::from_detail(&legacy, "ws-1", DesktopLanguage::ZhCn)
            .requirement
            .expect("requirement prefilled");
        assert!(!requirement_legacy.contains("产品 ID"));
        assert!(!requirement_legacy.contains("已创建 DPMS 需求 ID"));
    }

    // ===== 上游交付说明预填 + 完成输出协议区段（issue 完成输出传递特性）=====

    #[test]
    fn from_detail_prefills_upstream_handoff_between_dpms_and_body() {
        // 三次调整：上游交付说明（父任务 completion-output）进 composer 预填，位于 DPMS 溯源块之后、
        // 需求正文之前；隐式区段只剩完成输出协议块（同一份上下文只下发一次）。
        let task = RemoteTask {
            id: "t-5".into(),
            issue_id: Some("iss-5".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Fix login".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: Some("只验证登录页".into()),
            issue_description: Some("Steps to repro...".into()),
            last_activity_at: None,
            issue_kind: Some("test".into()),
            is_ready: Some(true),
            release_plan_id: Some(538181),
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: Some("部署地址: https://t.example.com\n测试要点: 回归登录链路".into()),
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let vm = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn);
        let requirement = vm.requirement.as_deref().expect("requirement prefilled");
        // 任务名称 → DPMS 溯源 → 上游交付说明 → 指派说明 → 需求正文。
        let anchors = [
            requirement.find("Fix login").expect("task title block"),
            requirement.find("本任务来自 DPMS").expect("dpms block"),
            requirement
                .find("上游（父工作项）")
                .expect("upstream handoff block"),
            requirement.find("【指派说明】").expect("assignment note"),
            requirement.find("只验证登录页").expect("assignment scope"),
            requirement.find("【任务内容】").expect("body heading"),
            requirement
                .find("Steps to repro...")
                .expect("requirement body"),
        ];
        assert!(anchors.windows(2).all(|w| w[0] < w[1]));
        assert!(requirement.ends_with("Steps to repro..."));
        // 上游交付说明正文渲染进预填（父输出文本不丢，用户发送前可核对）。
        assert!(requirement.contains("部署地址: https://t.example.com"));
        assert!(requirement.contains("测试要点: 回归登录链路"));

        // 隐式区段只剩协议块：不含上游块、不含父输出文本。
        let section = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], "direct")
            .expect("hidden section");
        assert!(!section.content.contains("上游"));
        assert!(!section.content.contains("部署地址: https://t.example.com"));
        for visible in ["只验证登录页", "Steps to repro..."] {
            assert_eq!(requirement.matches(visible).count(), 1);
            assert!(!section.content.contains(visible));
        }
        assert!(section.content.contains("completion-output"));

        // 英文语言 → 同一数据渲染英文模板（预填上游块 + 区段协议块双语同构）。
        let requirement_en = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::En)
            .requirement
            .expect("requirement prefilled");
        assert!(requirement_en.contains("upstream (parent) work item"));
        assert!(requirement_en.ends_with("Steps to repro..."));
        let section_en = remote_task_hidden_section(&task, DesktopLanguage::En, &[], "direct")
            .expect("hidden section");
        assert!(!section_en.content.contains("upstream (parent)"));
        assert!(section_en.content.contains("completion-output"));
    }

    #[test]
    fn from_detail_without_parent_output_omits_upstream_block() {
        // parent_output 缺省（旧 server / 父无输出 / 无父 / 非 issue 任务）→ 预填不渲染上游块，
        // 行为与引入该块前一致（版本解耦）；协议块不受影响仍进区段（issue 关联）。
        let task = RemoteTask {
            id: "t-6".into(),
            issue_id: Some("iss-6".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: Some("Fix login".into()),
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: Some("Steps...".into()),
            last_activity_at: None,
            issue_kind: None,
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let vm = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn);
        assert_eq!(vm.requirement.as_deref(), Some("Fix login\n\nSteps..."));
        let section = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], "direct")
            .expect("hidden section");
        assert!(section.content.contains("completion-output"));

        // 纯空白 parent_output 同样视为缺失（与 DPMS 字段的逐字段空白过滤惯例一致）。
        let blank = RemoteTask {
            parent_output: Some("   ".into()),
            ..task
        };
        assert_eq!(
            RemoteTaskVm::from_detail(&blank, "ws-1", DesktopLanguage::ZhCn).requirement,
            Some("Fix login\n\nSteps...".into())
        );
    }

    #[test]
    fn remote_task_hidden_section_issue_linked_without_body_yields_protocol_only() {
        // 正文缺失但 issue 关联（无来源字段、无 title、无 DPMS 字段）→ 预填 None，
        // 隐式区段只含协议块（issue done 流转的写侧指令不依赖正文存在）。
        let task = RemoteTask {
            id: "t-8".into(),
            issue_id: Some("iss-8".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: None,
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: None,
            last_activity_at: None,
            issue_kind: None,
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let vm = RemoteTaskVm::from_detail(&task, "ws-1", DesktopLanguage::ZhCn);
        assert_eq!(vm.requirement, None);
        let section = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], "direct")
            .expect("protocol-only section");
        assert!(section.content.starts_with("本工作项关联远程工作项"));
        assert!(section.content.contains("completion-output"));

        // 正文缺失但父输出存在 → 预填只剩上游交付说明块（不丢父交付内容；协议块仍在区段）。
        let with_parent_output = RemoteTask {
            parent_output: Some("部署地址: https://t.example.com".into()),
            ..task.clone()
        };
        let prefill = RemoteTaskVm::from_detail(&with_parent_output, "ws-1", DesktopLanguage::ZhCn)
            .requirement
            .expect("upstream-block-only prefill");
        assert!(prefill.starts_with("本任务的上游（父工作项）"));
        assert!(prefill.contains("部署地址: https://t.example.com"));
        assert!(!prefill.contains("completion-output"));
        assert!(
            remote_task_hidden_section(&with_parent_output, DesktopLanguage::ZhCn, &[], "direct")
                .expect("protocol section")
                .content
                .starts_with("本工作项关联远程工作项")
        );

        // 全段缺席（非 issue 任务、无任何正文来源）→ 预填与隐式区段均为 None，与历史行为一致。
        let non_issue = RemoteTask {
            issue_id: None,
            ..task
        };
        assert_eq!(
            RemoteTaskVm::from_detail(&non_issue, "ws-1", DesktopLanguage::ZhCn).requirement,
            None
        );
        assert!(
            remote_task_hidden_section(&non_issue, DesktopLanguage::ZhCn, &[], "direct").is_none()
        );
    }

    #[test]
    fn remote_task_hidden_section_renders_attachment_failures() {
        // 附件软失败清单（M5-bu）：issue 任务 + 有失败 → 协议块在前、失败清单块在后拼接进同一区段；
        // 空失败 → 不渲染清单块（区段只剩协议块，行为与引入前一致）；非 issue 任务 + 有失败 →
        // 清单块独立成立（软失败告知不依赖 issue 关联，chat 来源任务同样可能带附件失败）。
        let task = RemoteTask {
            id: "t-9".into(),
            issue_id: Some("iss-9".into()),
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: None,
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: None,
            last_activity_at: None,
            issue_kind: None,
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        let failures = vec![
            AttachmentFailure {
                filename: "多值测试样本.zip".into(),
                reason: "HTTP 404".into(),
            },
            AttachmentFailure {
                filename: "需求说明.pdf".into(),
                reason: "timeout after 120s".into(),
            },
        ];
        let section = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &failures, "direct")
            .expect("protocol + failures section");
        assert_eq!(section.title, REMOTE_TASK_HIDDEN_SECTION_TITLE);
        assert!(section.content.contains("completion-output"));
        assert!(section.content.contains("需求附件未能下载到本地"));
        assert!(section.content.contains("多值测试样本.zip（HTTP 404）"));
        assert!(
            section
                .content
                .contains("需求说明.pdf（timeout after 120s）")
        );
        // 协议块在前、清单块在后（锚点顺序锁定）。
        let protocol_at = section.content.find("completion-output").expect("protocol");
        let failures_at = section
            .content
            .find("需求附件未能下载到本地")
            .expect("failures list");
        assert!(protocol_at < failures_at);

        // 英文侧同构（双语模板都渲染清单）。
        let section_en =
            remote_task_hidden_section(&task, DesktopLanguage::En, &failures, "direct")
                .expect("english section");
        assert!(
            section_en
                .content
                .contains("could not be downloaded locally")
        );
        assert!(section_en.content.contains("多值测试样本.zip (HTTP 404)"));

        // 空失败 → 区段只剩协议块，不含清单文案（byte 级与引入前单块区段一致；协议模板自身
        // 提及「附件」一词，故用清单块独有短语断言缺席）。
        let no_failures = remote_task_hidden_section(&task, DesktopLanguage::ZhCn, &[], "direct")
            .expect("protocol only");
        assert!(no_failures.content.contains("completion-output"));
        assert!(!no_failures.content.contains("未能下载到本地"));

        // 非 issue 任务 + 有失败 → 清单块独立成区段（不为 None）。
        let non_issue = RemoteTask {
            issue_id: None,
            ..task
        };
        let failures_only =
            remote_task_hidden_section(&non_issue, DesktopLanguage::ZhCn, &failures, "direct")
                .expect("failures-only section");
        assert!(!failures_only.content.contains("completion-output"));
        assert!(failures_only.content.contains("需求附件未能下载到本地"));
    }

    #[test]
    fn from_pending_falls_back_to_id_when_title_missing() {
        // title: None → 用 task id 兜底（兑现 client.rs 的兜底约定）。
        let mut task = RemoteTask {
            id: "t-7".into(),
            issue_id: None,
            status: "queued".into(),
            auth_token: None,
            prior_session_id: None,
            parent_task_id: None,
            title: None,
            quick_create_prompt: None,
            chat_message: None,
            trigger_comment_content: None,
            autopilot_description: None,
            handoff_note: None,
            issue_description: None,
            last_activity_at: None,
            issue_kind: None,
            is_ready: None,
            release_plan_id: None,
            dev_user: None,
            test_user: None,
            business_story_id: None,
            origin_url: None,
            parent_output: None,
            issue_attachments: Vec::new(),
            attribution: None,
            dpms_required: None,
            system_story_id: None,
            dpms_product_id: None,
            ..Default::default()
        };
        assert_eq!(RemoteTaskVm::from_pending(&task, "ws-1").title, "t-7");

        // title: Some("  ")（纯空白）→ 同样兜底，不留空标签。
        task.title = Some("   ".into());
        assert_eq!(RemoteTaskVm::from_pending(&task, "ws-1").title, "t-7");

        // title: 非空白 → 原样返回。
        task.title = Some("Real name".into());
        assert_eq!(RemoteTaskVm::from_pending(&task, "ws-1").title, "Real name");
    }

    #[test]
    fn remote_task_vm_serializes_camel_case_keys() {
        let vm = RemoteTaskVm {
            id: "t-1".into(),
            issue_ref: Some("iss-1".into()),
            status: "queued".into(),
            workspace_id: "ws-1".into(),
            title: "Fix bug".into(),
            last_activity_at: Some("2026-08-04T10:00:00Z".into()),
            requirement: Some("prefill body".into()),
            local_task_id: None,
            run_id: None,
            project_id: None,
            kind: Some("test".into()),
            readiness: Some(true),
            attachments: Vec::new(),
            dpms_link_pending: true,
            node_delivery_unavailable: false,
        };
        let json = serde_json::to_value(&vm).unwrap();
        // 锁定 camelCase 键名（对齐 line 650 TS，前端按这些键取值）。
        assert_eq!(json["id"], "t-1");
        assert_eq!(json["issueRef"], "iss-1");
        assert_eq!(json["status"], "queued");
        assert_eq!(json["workspaceId"], "ws-1");
        assert_eq!(json["title"], "Fix bug");
        assert_eq!(json["lastActivityAt"], "2026-08-04T10:00:00Z");
        assert_eq!(json["requirement"], "prefill body");
        // 中立词汇字段（web/src/types.ts 的 kind / readiness，翻译自 wire issueKind / isReady）。
        assert_eq!(json["kind"], "test");
        assert_eq!(json["readiness"], true);
        assert!(json.get("rerunOfTaskId").is_none());
        // DPMS 待回传提醒（M5-cn 后 UI 投影）：camelCase 键，前端红色「DPMS」徽标的判据。
        assert_eq!(json["dpmsLinkPending"], true);
        // 附件元数据（输入框可见性）：空数组序列化为 []，前端按长度判空不渲染。
        assert_eq!(json["attachments"], serde_json::json!([]));
        // active 行无本地 run 链接（终态行才填）。
        assert!(json["localTaskId"].is_null());
        assert!(json["runId"].is_null());
        assert!(json["projectId"].is_null());
        // retryable / pinnedTasks 死管线已删（M1）：序列化结果不含这些键。
        assert!(json.get("retryable").is_none());
        // issue 状态字段已删（看板 issue 化）：task 行不再序列化 issue 状态——issue 状态只
        // 存在于 RemoteIssueVm（workspace board 现取），task 行序列化含这些键即为回归。
        assert!(json.get("issueStatusCategory").is_none());
        assert!(json.get("issueStatusName").is_none());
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
            runtime_id: None,
            binding_generation: 7,
            workspace_id: "ws-1".into(),
            tasks: Vec::new(),
            sync_complete: false,
        };
        assert_eq!(
            serde_json::to_value(summary).unwrap(),
            json!({
                "bindingGeneration": 7, "workspaceId": "ws-1", "runtimeId": null, "tasks": [], "syncComplete": false
            })
        );
    }

    #[test]
    fn from_completed_carries_local_run_link_and_terminal_status() {
        // 终态回看行（改动六）：本地历史 → RemoteTaskVm，带本地 run 链接供整行点击直达会话。
        let c = RemoteCompletedTask {
            remote_task_id: "rt-1".into(),
            local_task_id: "task-1".into(),
            local_run_id: "run-1".into(),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            issue_ref: Some("iss-1".into()),
            kind: Some("test".into()),
            status: "completed".into(),
            title: "Done thing".into(),
            completed_at: "2026-08-06T01:23:45Z".into(),
            // DPMS 快照：要求创建且未回传 → 终态行渲染「待回传 DPMS」徽标。
            dpms_required: true,
            dpms_story_id: None,
        };
        let vm = RemoteTaskVm::from_completed(&c, "proj-1");
        assert_eq!(vm.id, "rt-1");
        assert_eq!(vm.issue_ref.as_deref(), Some("iss-1"));
        assert_eq!(vm.status, "completed"); // 本地历史 status 原样透传
        assert_eq!(vm.workspace_id, "ws-1");
        assert_eq!(vm.title, "Done thing");
        // completed_at → last_activity_at（前端复用既有时间渲染）。
        assert_eq!(vm.last_activity_at.as_deref(), Some("2026-08-06T01:23:45Z"));
        // 本地 run 链接齐备（前端 onSelectRun(projectId, taskId, runId) 直达会话）。
        assert_eq!(vm.local_task_id.as_deref(), Some("task-1"));
        assert_eq!(vm.run_id.as_deref(), Some("run-1"));
        assert_eq!(vm.project_id.as_deref(), Some("proj-1"));
        // story 拆分：终态行类型取本地快照（徽标不丢）；终态无就绪语义 → 恒 None。
        assert_eq!(vm.kind.as_deref(), Some("test"));
        assert!(vm.readiness.is_none());
        // 要求创建且未回传 → 待回传徽标为真；已回传（dpms_story_id 有值）→ 徽标即消。
        assert!(vm.dpms_link_pending);
        let reported = RemoteCompletedTask {
            dpms_story_id: Some(889001),
            ..c.clone()
        };
        assert!(!RemoteTaskVm::from_completed(&reported, "proj-1").dpms_link_pending);

        // 旧历史条目（缺 kind）→ None，徽标不渲染（无迁移、无兼容层）。
        let legacy = RemoteCompletedTask {
            kind: None,
            dpms_required: false,
            ..c.clone()
        };
        let legacy_vm = RemoteTaskVm::from_completed(&legacy, "proj-1");
        assert!(legacy_vm.kind.is_none());
        assert!(legacy_vm.readiness.is_none());
        assert!(!legacy_vm.dpms_link_pending, "不涉及 DPMS 的终态无徽标");

        // title 空白 → 用 remote_task_id 兜底（不留空标签）。
        let blank = RemoteCompletedTask {
            title: "  ".into(),
            ..c.clone()
        };
        assert_eq!(RemoteTaskVm::from_completed(&blank, "proj-1").title, "rt-1");

        // failed 终态同样进列表（status 原样透传）。
        let failed = RemoteCompletedTask {
            status: "failed".into(),
            ..c
        };
        assert_eq!(
            RemoteTaskVm::from_completed(&failed, "proj-1").status,
            "failed"
        );
    }

    #[test]
    fn sidebar_row_titles_decode_web_serialization_for_all_sources() {
        // 回归：thread_name 与需求正文同为 web 侧序列化产出——三个侧栏行来源（pending /
        // 在飞 / 终态）的标题都须解码（防 `\_`/HTML 残留直接透传到列表行），与 composer
        // 预填首行（title_block）同一渲染口径；解码后空白仍走 id 兜底。
        let pending = RemoteTask {
            title: Some(r"修复\_登录\_bug".into()),
            ..fixture_task("t-decode")
        };
        assert_eq!(
            RemoteTaskVm::from_pending(&pending, "ws-1").title,
            "修复_登录_bug"
        );

        let run = ActiveRemoteRun {
            title: Some("上线<b>支付</b>模块".into()),
            ..fixture_active_run("rt-decode")
        };
        assert_eq!(
            RemoteTaskVm::from_active_run("rt-decode", &run, "proj-1").title,
            "上线支付模块"
        );

        let completed = RemoteCompletedTask {
            title: r"修复\_登录\_bug".into(),
            ..fixture_completed("rt-done")
        };
        assert_eq!(
            RemoteTaskVm::from_completed(&completed, "proj-1").title,
            "修复_登录_bug"
        );

        // 原文纯空白（解码后仍空白）→ id 兜底，不留空标签。
        let blank = RemoteTask {
            title: Some("   ".into()),
            ..fixture_task("t-blank")
        };
        assert_eq!(RemoteTaskVm::from_pending(&blank, "ws-1").title, "t-blank");
    }

    #[test]
    fn from_active_run_marks_running_and_carries_local_link() {
        // 改动七：在飞任务（active_runs）→ running 行，带本地 run 链接供整行点击直达进行中的会话。
        let run = ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            local_task_id: "task-9".into(),
            local_run_id: "run-9".into(),
            issue_id: Some("iss-9".into()),
            title: Some("In flight".into()),
            started_at: "2026-08-07T03:00:00Z".into(),
            issue_kind: Some("test".into()),
            run_mode: "direct".into(),
            dpms_required: false,
            claim_system_story_id: None,
            confirmed_dpms_report: None,
            rejected_dpms_report: None,
        };
        let vm = RemoteTaskVm::from_active_run("remote-9", &run, "proj-1");
        assert_eq!(vm.id, "remote-9");
        assert_eq!(vm.issue_ref.as_deref(), Some("iss-9"));
        assert_eq!(vm.status, "running"); // 进行中固定标识
        assert_eq!(vm.workspace_id, "ws-1");
        assert_eq!(vm.title, "In flight");
        // started_at → last_activity_at（在飞任务的「最近活动」即启动时刻）。
        assert_eq!(vm.last_activity_at.as_deref(), Some("2026-08-07T03:00:00Z"));
        assert!(vm.requirement.is_none()); // 在飞任务不回填正文。
        // 本地 run 链接齐备（前端 onSelectRun(projectId, taskId, runId) 直达进行中会话）。
        assert_eq!(vm.local_task_id.as_deref(), Some("task-9"));
        assert_eq!(vm.run_id.as_deref(), Some("run-9"));
        assert_eq!(vm.project_id.as_deref(), Some("proj-1"));
        // story 拆分：类型取 ActiveRemoteRun 快照（claim 时落盘）；已领取执行中无就绪语义 → 恒 None。
        assert_eq!(vm.kind.as_deref(), Some("test"));
        assert!(vm.readiness.is_none());
        // 本 run 不涉及 DPMS（dpms_required=false 快照）→ 无「待回传 DPMS」徽标。
        assert!(!vm.dpms_link_pending);

        // title 空/纯空白 → remote_task_id 兜底（不留空标签，与其它构造器一致）。
        let blank = ActiveRemoteRun {
            title: None,
            ..run.clone()
        };
        assert_eq!(
            RemoteTaskVm::from_active_run("remote-9", &blank, "proj-1").title,
            "remote-9"
        );
        let ws = ActiveRemoteRun {
            title: Some("   ".into()),
            ..run.clone()
        };
        assert_eq!(
            RemoteTaskVm::from_active_run("remote-9", &ws, "proj-1").title,
            "remote-9"
        );
    }

    #[test]
    fn dpms_link_pending_truth_table_across_three_sources() {
        // 「待回传 DPMS」徽标（M5-cn 后 UI 投影）：三源各自合成，语义统一为
        // 「要求创建 DPMS 需求且 story 关联尚未回传」，与 bridge 回写守卫同源。
        //
        // pending/detail 行：wire dpms_required + system_story_id（issue 已预链接 = 无需提醒）。
        let wire = RemoteTask {
            id: "t-1".into(),
            ..RemoteTask::default()
        };
        assert!(
            !RemoteTaskVm::from_pending(&wire, "ws-1").dpms_link_pending,
            "不涉及 DPMS（缺键）→ 无徽标"
        );
        let required = RemoteTask {
            dpms_required: Some(true),
            system_story_id: None,
            ..wire.clone()
        };
        assert!(RemoteTaskVm::from_pending(&required, "ws-1").dpms_link_pending);
        let prelinked = RemoteTask {
            system_story_id: Some(889001),
            ..required.clone()
        };
        assert!(
            !RemoteTaskVm::from_pending(&prelinked, "ws-1").dpms_link_pending,
            "issue 已链接 story（rerun 场景）→ 无徽标"
        );
        let not_required = RemoteTask {
            dpms_required: Some(false),
            ..required.clone()
        };
        assert!(!RemoteTaskVm::from_pending(&not_required, "ws-1").dpms_link_pending);

        // active 行：claim 快照三条件（要求 + 未预链接 + 本 run 未成功回传）。
        let mut run = ActiveRemoteRun {
            transcript_delivery: Default::default(),
            workspace_id: "ws-1".into(),
            local_project_id: "proj-1".into(),
            local_task_id: "task-9".into(),
            local_run_id: "run-9".into(),
            issue_id: Some("iss-9".into()),
            title: Some("In flight".into()),
            started_at: "2026-08-07T03:00:00Z".into(),
            issue_kind: None,
            run_mode: "direct".into(),
            dpms_required: true,
            claim_system_story_id: None,
            confirmed_dpms_report: None,
            rejected_dpms_report: None,
        };
        assert!(RemoteTaskVm::from_active_run("remote-9", &run, "proj-1").dpms_link_pending);
        run.confirmed_dpms_report = Some(ReportDpmsStoryRequest {
            dpms_story_id: 889001,
            dpms_product_id: None,
        });
        assert!(
            !RemoteTaskVm::from_active_run("remote-9", &run, "proj-1").dpms_link_pending,
            "回传成功后徽标即消"
        );
        run.confirmed_dpms_report = None;
        run.claim_system_story_id = Some(889001);
        assert!(
            !RemoteTaskVm::from_active_run("remote-9", &run, "proj-1").dpms_link_pending,
            "claim 时已链接 → 无徽标"
        );
    }
}

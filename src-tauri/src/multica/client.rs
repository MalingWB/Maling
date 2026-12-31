//! multica HTTP client（码灵作为 daemon 角色）。
//!
//! Wire 契约照搬 multica-main 参考：
//! - `browser_login`: `cmd_auth.go:240-358`（IPv4 本地 listener + cli_callback + state CSRF + JWT→PAT→verify）
//! - `create_token`: `POST /api/tokens`（Bearer JWT，body `{name, expires_in_days}`，resp `{token}`）
//! - `verify_pat`:   `GET /api/me`（Bearer PAT，resp `{name, email}`）
//! - `list_workspaces`: `GET /api/workspaces`（Bearer PAT，resp `[{id,name}]` 或 `{workspaces:[...]}`）
//! - 技术失败上报指数退避：`TERMINAL_RETRY_SCHEDULE_SECS = [4,8,16,32,64]`（multica `postJSONWithRetry`）
//!
//! 后端只返回 `MulticaError`（→ `CommandErrorVm { code, params }`），不含任何对客文案。

use std::io::{self, Read};
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::{Client, Method, Response, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::multica::error::MulticaError;
use crate::multica::transcript::model::TaskReport;

/// PAT 创建请求（`POST /api/tokens` body）。serde 默认序列化为 snake_case 键。
#[derive(Debug, Serialize)]
struct CreateTokenRequest {
    name: String,
    expires_in_days: u32,
}

/// PAT 创建响应（`POST /api/tokens` resp）。
#[derive(Debug, Deserialize)]
struct TokenResponse {
    token: String,
}

/// PAT 续期响应（`POST /api/tokens/current/renew` resp，server 契约 2026-11-30 确认）。
///
/// `expires_at` 为**权威**到期时间（客户端不自行推算）：剩余 >7d 时 no-op 回当前值、
/// `renewed=false`；≤7d 时顺延 now+90d、`renewed=true`。NULL 过期 token → 字段缺失/空。
#[derive(Debug, Deserialize)]
pub struct RenewPatResponse {
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub renewed: bool,
}

/// `/api/me` 响应（verify_pat）。字段均可缺失（旧 server）。
#[derive(Debug, Default, Deserialize)]
pub struct UserInfo {
    pub name: Option<String>,
    pub email: Option<String>,
}

/// multica workspace 成员（id+name，对齐 server 侧 `WorkspaceInfo`）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub id: String,
    pub name: String,
}

/// list_workspaces 响应容错：包装 `{workspaces:[...]}` 或裸数组 `[...]`（不同 server 版本）。
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum WorkspacesResponse {
    Wrapped { workspaces: Vec<WorkspaceInfo> },
    Bare(Vec<WorkspaceInfo>),
}

/// 技术失败上报指数退避重试间隔（秒），照搬 multica `postJSONWithRetry`。
const TERMINAL_RETRY_SCHEDULE_SECS: &[u64] = &[4, 8, 16, 32, 64];

/// 一般请求（注册、资源同步等）网络错误重试次数（开发设计 2.3 / 2.6）。
///
/// 4xx 不重试（经 `map_status` 直接映射确定错误码），仅对 reqwest 传输/超时错误退避重试。
const NETWORK_RETRY_ATTEMPTS: u32 = 3;
/// 网络重试退避基数（秒）：第 n 次重试 sleep `NETWORK_RETRY_BASE_SECS * 2^n`。
const NETWORK_RETRY_BASE_SECS: u64 = 1;

/// 单次 liveness/轻量请求超时（秒），覆盖 client 级 30s 默认值。
///
/// 心跳和自愈注册使用短超时，避免慢响应阻塞后续 tick；失败后由下一 tick 重试。
const LIVENESS_TIMEOUT_SECS: u64 = 10;

/// 执行信息（消息、用量、Git 仓库）单次上报超时（秒）。
///
/// 上报由独立的 500ms flush worker 驱动、失败即丢，不需要与心跳共享短超时语义；但也不能用
/// client 级 30s 把一批消息吊太久（worker 串行、会推迟后续批次与终态排空）。10s 足以覆盖一次
/// 正常批量写入。
const TRANSCRIPT_REQUEST_TIMEOUT_SECS: u64 = 10;

// ===== M2 daemon 注册/心跳 wire 类型（开发设计 2.2.7）=====
// 字段权威源：multica `server/internal/daemon/types.go` 的 json tag。

/// daemon 注册请求（`POST /api/daemon/register` body）。
///
/// 幂等：同一 (workspace_id, daemon_id) 永远稳定取回 runtime_id（已绑 agent 直接复用）。
#[derive(Debug, Serialize)]
pub struct RegisterRequest {
    pub workspace_id: String,
    pub daemon_id: String,
    pub device_name: String,
    /// 码灵 cli 版本（`env!("CARGO_PKG_VERSION")`）。
    pub cli_version: String,
    /// 本 daemon 暴露的执行 runtime 列表（码灵每 workspace 绑一个 provider → 一个 runtime）。
    pub runtimes: Vec<RuntimeSpec>,
}

/// A1 能力协商标识。能力只能通过请求头 [`CLIENT_CAPABILITIES`] 声明：服务端在注册时读取
/// `X-Client-Capabilities` 并落库，注册请求体没有能力字段。服务端认识并启用后会在注册
/// 响应 `enabled_capabilities` 中回显（2026-12-25 参考 3.1）。生效面：claim/pending/单条
/// 预览的 `handoff_note` 换成净化版，claim 的 skill 列表剔除 `multica-flow-nodes`。
pub(crate) const RUNTIME_TASK_DELIVERY_V1: &str = "runtime-task-delivery-v1";

/// 同一能力同时启用结论 `attachment_ids`（E1）和领取时必需的 `flow.inputs`（E2）。
pub(crate) const RUNTIME_FLOW_FILE_DELIVERY_V1: &str = "runtime-flow-file-delivery-v1";

/// 任务行快照 `auto_execute` 与自动领取（E3）。
pub(crate) const RUNTIME_FLOW_AUTO_EXECUTE_V1: &str = "runtime-flow-auto-execute-v1";

/// 本 daemon 声明的全部能力；服务端只在注册时读取。
const CLIENT_CAPABILITIES: &[&str] = &[
    "runtime-assets-skill-v1",
    "runtime-assets-workflow-roles-v1",
    RUNTIME_TASK_DELIVERY_V1,
    RUNTIME_FLOW_FILE_DELIVERY_V1,
    RUNTIME_FLOW_AUTO_EXECUTE_V1,
];

/// 单个执行 runtime。`type` = provider 路由键（如 `claude-acp`，**服务端 runtime 行唯一键
/// `(workspace_id, daemon_id, provider)` 的一部分，一经绑定不可变**——换值 = 服务端新建
/// runtime 行，旧行上的 queued 任务/agent 绑定滞留旧行）；其余为展示/版本字段。
#[derive(Debug, Serialize)]
pub struct RuntimeSpec {
    pub name: String,
    /// provider 值（claude-acp / codex-acp），序列化为 `"type"` 键。
    #[serde(rename = "type")]
    pub runtime_type: String,
    pub version: String,
    /// runtime 就绪状态（`"ready"`）。
    pub status: String,
}

/// 注册响应：返回本 daemon 的 runtime 列表（含 server 分配的 runtime_id）。
#[derive(Debug, Deserialize)]
pub struct RegisterResponse {
    pub runtimes: Vec<RuntimeRow>,
}

/// 注册返回的单个 runtime 行。`id` = server 分配的 runtime_id（心跳、资源同步使用）。
#[derive(Debug, Deserialize)]
pub struct RuntimeRow {
    pub id: String,
    /// 服务端已启用的能力 = 已知键 ∩ 注册声明键；缺省/null（旧服务端或未声明）读作空。
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub enabled_capabilities: Vec<String>,
}

fn deserialize_vec_or_null<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// fail 请求（接入方案 C7：body error + failure_reason）。
///
/// `failure_reason` 如实传值（runtime_offline/agent_error/runtime_recovery），供 server 决定 auto-retry。
#[derive(Debug, Serialize)]
pub struct FailRequest {
    pub error: String,
    pub failure_reason: String,
}

/// PinTaskSession 请求（接入方案 C8：写 task 行 session_id/work_dir，断点续跑依据）。
#[derive(Debug, Serialize)]
pub struct PinTaskSessionRequest {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
}

// ===== 云端工作流正式契约：B1 看板 / 单条预览 / B2 选项（2026-12-22 契约答复 二）=====

/// `GET /api/daemon/runtimes/{runtime_id}/task-board` 查询参数（None 不编码）。
#[derive(Debug, Clone, Default)]
pub struct DaemonTaskBoardQuery {
    /// `"queued"` / `"active"` / `"done"` 或逗号组合。
    pub status_group: Option<String>,
    pub project_id: Option<String>,
    /// 带符号十进制字符串（大整数保真）。
    pub release_plan_id: Option<String>,
    pub q: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub task_cursor: Option<String>,
}

/// B1 看板响应（组页；组内任务可借 `task_cursor` 深取）。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonTaskBoardResponse {
    #[serde(default)]
    pub runtime_id: Option<String>,
    #[serde(default)]
    pub done_window_floor: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub issues: Vec<DaemonTaskBoardIssue>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// B1 看板组（按 issue 聚合；plan/project 字段三态：null=未排期、无 name=不可解析）。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonTaskBoardIssue {
    #[serde(default)]
    pub issue_id: String,
    #[serde(default)]
    pub issue_key: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub status_category: Option<String>,
    #[serde(default)]
    pub status_name: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub release_plan_id: Option<String>,
    #[serde(default)]
    pub release_plan_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub tasks: Vec<DaemonTaskBoardRow>,
    #[serde(default)]
    pub tasks_total: Option<u64>,
    #[serde(default)]
    pub tasks_has_more: Option<bool>,
    #[serde(default)]
    pub tasks_remaining: Option<u64>,
    #[serde(default)]
    pub next_tasks_cursor: Option<String>,
}

/// E3. Fetch just one candidate per idle project; nodes of a project run serially.
#[derive(Debug, Deserialize)]
pub(crate) struct DaemonAutoPage {
    pub tasks: Vec<DaemonAutoTask>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DaemonAutoTask {
    pub task_id: String,
    #[serde(flatten)]
    pub target: DaemonAutoTarget,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(crate) struct DaemonAutoTarget {
    pub project_id: String,
    pub issue_id: String,
    pub flow_node_run_id: String,
    pub run_id: String,
    pub node_id: String,
    pub round: u32,
}

pub(crate) fn daemon_id_segment(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// B1 看板组内任务行。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonTaskBoardRow {
    pub thread_name: Option<String>,
    pub title: Option<String>,
    pub flow_node_run_id: Option<String>,
    pub auto_execute: Option<bool>,
    #[serde(default)]
    pub task_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub status_group: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub node_key: Option<String>,
    #[serde(default)]
    pub node_name: Option<String>,
    #[serde(default)]
    pub round: Option<u32>,
    #[serde(default)]
    pub parent_task_id: Option<String>,
    #[serde(default)]
    pub retry_of_task_id: Option<String>,
    #[serde(default)]
    pub rerun_of_task_id: Option<String>,
    #[serde(default)]
    pub result: Option<serde_json::Value>,
}

/// 预览/claim 共用的 `AgentTaskResponse` 的 flow 子块：run。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonTaskFlowRun {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub seq: Option<u64>,
}

/// flow 子块：node（wire 上 `type` 与 `node_kind` 并存）。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonTaskFlowNode {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub node_kind: Option<String>,
}

/// flow 子块的一项上游输入（E2）：某个上游节点最新已结束轮次的正式附件。
#[derive(Debug, Default, Deserialize, PartialEq)]
pub struct DaemonTaskFlowInput {
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub node_key: Option<String>,
    #[serde(default)]
    pub node_name: Option<String>,
    #[serde(default)]
    pub round: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub attachments: Vec<DaemonTaskFlowAttachment>,
}

/// 上游输入里的一个附件。`filename` 是下载后使用的文件名，`size_bytes` 是应到的字节数。
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct DaemonTaskFlowAttachment {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

/// flow 子块：`workflow` 之外的执行上下文（装配失败时整体缺省）。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonTaskFlow {
    #[serde(default)]
    pub run: Option<DaemonTaskFlowRun>,
    #[serde(default)]
    pub node: Option<DaemonTaskFlowNode>,
    #[serde(default)]
    pub round: Option<u32>,
    #[serde(default)]
    pub rounds_max: Option<u32>,
    #[serde(default)]
    pub require_output: Option<bool>,
    #[serde(default)]
    pub output_note: Option<bool>,
    #[serde(default)]
    pub output_schema: Option<serde_json::Value>,
    /// E2：只在键出现时有值。`[]` 是确实没有上游文件；键缺失（或 `null`）是未加载，
    /// 服务端回显 [`RUNTIME_FLOW_FILE_DELIVERY_V1`] 后不得驱动 Agent。
    #[serde(default)]
    pub inputs: Option<Vec<DaemonTaskFlowInput>>,
}

/// 单条只读预览响应（`AgentTaskResponse` 的消费字段子集）。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonTask {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub runtime_id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub issue_id: Option<String>,
    #[serde(default)]
    pub issue_title: Option<String>,
    #[serde(default)]
    pub issue_description: Option<String>,
    #[serde(default)]
    pub thread_name: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub handoff_note: Option<String>,
    #[serde(default)]
    pub flow: Option<DaemonTaskFlow>,
    #[serde(default)]
    pub flow_node_key: Option<String>,
    #[serde(default)]
    pub flow_node_name: Option<String>,
    #[serde(default)]
    pub flow_round: Option<u32>,
    #[serde(default)]
    pub flow_node_run_id: Option<String>,
    /// 任务所属的远端项目（E3.4；旧服务端缺省为 None）。
    #[serde(default)]
    pub project_id: Option<String>,
    /// 任务行快照：是否允许自动执行（E3.1；缺省或旧服务端为 None，按不允许处理）。
    #[serde(default)]
    pub auto_execute: Option<bool>,
    /// 任务令牌（`mat_`，仅 claim 响应提供一次；preview 缺失为 None）。
    #[serde(default)]
    pub(crate) auth_token: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub issue_attachments: Vec<serde_json::Value>,
}

// ===== 云端工作流正式契约：任务令牌 / 写结果语义 / 结论提交（2026-12-22 契约答复 一.2.3-一.4）=====

/// 正式结论的 400/422/409 是提交被拒，不代表任务失败；其余写入沿用原有分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaemonWriteOutcome {
    Accepted,
    Rejected,
    ConclusionRejected {
        http: u16,
        server_code: Option<&'static str>,
        anchor_mismatch: bool,
    },
    LockTimeout,
    AnchorMismatch,
    Unknown,
}

/// 一次结论写请求的结果，连同 2xx 时服务端的响应体（F5：通过/不通过受理后返回需求全量快照）。
///
/// `body` 只在受理、且响应体可读并未超出 issue 预算时有值，其余情况恒为 `None`。它只用于
/// 受理核对记日志，不参与结果判定；对外结果仍是 [`DaemonWriteOutcome`]。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ConclusionWrite {
    pub(crate) outcome: DaemonWriteOutcome,
    pub(crate) body: Option<Vec<u8>>,
}

impl From<DaemonWriteOutcome> for ConclusionWrite {
    fn from(outcome: DaemonWriteOutcome) -> Self {
        Self {
            outcome,
            body: None,
        }
    }
}

/// `POST /api/issues/{issue_id}/flow/complete` body（FlowOutput：fields + note 全空 = 无输出提交）。
/// 三个结论体的 `node_id` 都是领取到的节点 id；为空时服务端取调用者执行的唯一活跃节点
/// （2026-12-25 参考 3.5）。
#[derive(Debug, Default, Serialize)]
pub(crate) struct FlowCompleteBody {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub node_id: String,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub fields: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// E1：随结论受理一次性绑定到本任务、节点和轮次的正式附件；为空不发送该键
    /// （未回显 [`RUNTIME_FLOW_FILE_DELIVERY_V1`] 的服务端会静默忽略它）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<String>,
}

/// `POST /api/issues/{issue_id}/flow/round-conclusion` body（reason 必填；bug_ids 始终序列化，
/// 空数组表示 issue 名下全部 open 缺陷）。
#[derive(Debug, Default, Serialize)]
pub(crate) struct FlowRoundFailBody {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub node_id: String,
    pub reason: String,
    pub bug_ids: Vec<String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub fields: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// E1：同 [`FlowCompleteBody::attachment_ids`]，不通过结论同样正式绑定。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<String>,
}

/// `PUT /api/issues/{issue_id}` 受阻状态分支 body（status + block 三字段）。
#[derive(Debug, Default, Serialize)]
pub(crate) struct BlockIssueBody {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub node_id: String,
    pub status: String,
    pub block_category: String,
    pub block_reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_issue_id: Option<String>,
}

/// claim 响应包装（`{"task": AgentTaskResponse|null}`；缺失/null → None）。
#[derive(Debug, Deserialize)]
struct DaemonClaimResponse {
    #[serde(default)]
    task: Option<DaemonTask>,
}

/// `POST /api/daemon/runtimes/{runtime_id}/recover-orphans` 响应：收回的孤儿任务数，
/// 以及其中已安排自动重试的数量。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct RecoverOrphansReply {
    #[serde(default)]
    pub orphaned: u64,
    #[serde(default)]
    pub retried: u64,
}

/// `GET /api/daemon/tasks/{task_id}/status` 响应（缺失/非字符串 → 反序列化失败）。
#[derive(Debug, Deserialize)]
struct DaemonTaskStatusResponse {
    status: String,
}

// ===== 云端工作流正式契约：资源写入与核验（2026-12-23 契约补充答复 一.3-一.5）=====

/// 服务端已建档的附件（`POST /api/upload-file` 200）。
///
/// `markdown_url` 是持久可引用的链接（F4）：请求头声明
/// [`STABLE_ATTACHMENT_URLS`] 后服务端返回，只有绝对 http(s) 链接才算有效，否则为 `None`
/// （未配 `MULTICA_PUBLIC_URL` 时服务端给站内相对路径）。`download_url` 只供日志：声明后是
/// 稳定路径，未声明是短时效的预签名 URL，同样只接受绝对 http(s) 链接。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UploadedAttachment {
    pub(crate) id: String,
    pub(crate) markdown_url: Option<String>,
    pub(crate) download_url: Option<String>,
}

/// `POST /api/upload-file` 结果三态（答复 一.3.3 / 一.3.5）：
/// - `Confirmed(attachment)`：200 且 `id` 非空，附件已建档可直接引用；
/// - `Rejected`：明确未建档（400/401/403/404/413/422/503，或 200 空 `id` 的 DB 兜底）；
/// - `Unknown`：结果不明（其它状态码、网络/发送错误、响应无法解析），需查证而非自动重放。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UploadFileOutcome {
    Confirmed(UploadedAttachment),
    Rejected,
    Unknown,
}

/// `POST /api/issues` 创建缺陷结果四态（答复 一.4.4 / 一.4.5）：
/// - `Created(id)`：200/201 且 `issue.id` 非空，新缺陷已创建；
/// - `Duplicate(id)`：409 且 `issue.id` 非空，已存在同标题活跃缺陷；
/// - `Rejected`：明确拒绝（400/401/403/404/422/503，或 409 无可识别 id）；
/// - `Unknown`：结果不明（其它状态码、网络/发送错误、200/201 无法识别 id）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CreateBugOutcome {
    Created(String),
    Duplicate(String),
    Rejected,
    Unknown,
}

/// `POST /api/issues` 创建缺陷 body（字段全部顶层，`type` 固定 `"bug"`）。
#[derive(Debug, Default, Serialize)]
pub(crate) struct CreateBugBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub severity: String,
    pub found_stage: String,
    pub parent_issue_id: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachment_ids: Vec<String>,
    pub allow_duplicate: bool,
}

/// `GET /api/issues/{id}` 的 `attachments` 元素（只消费核验所需字段）。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct DaemonIssueAttachment {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
}

/// `GET /api/issues/{id}` 的 `flow`：每个节点只列最新一轮（F5），没有历史轮次接口。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct DaemonIssueFlow {
    pub run: Option<DaemonTaskFlowRun>,
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub nodes: Vec<DaemonIssueNode>,
}

/// `flow.nodes[]` 的一项：节点在本轮的状态与正式产出。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct DaemonIssueNode {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub round: Option<u32>,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub task: Option<DaemonIssueNodeTask>,
    pub output: Option<DaemonIssueNodeOutput>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct DaemonIssueNodeTask {
    pub id: Option<String>,
    pub status: Option<String>,
}

/// 节点本轮已落库的产出；E1 正式附件不等同于需求的附件总表。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct DaemonIssueNodeOutput {
    pub attachments: Option<Vec<DaemonIssueAttachment>>,
    #[serde(default)]
    pub fields: Option<serde_json::Value>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
}

/// `GET /api/issues/{id}` 详情（裸 IssueResponse；只消费归属核验与收尾核实字段）。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct DaemonIssueDetail {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub status_category: Option<String>,
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    pub attachments: Vec<DaemonIssueAttachment>,
    #[serde(default)]
    pub flow: Option<DaemonIssueFlow>,
}

/// `GET /api/issues/{id}/children` 的子缺陷行。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct DaemonIssueChild {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub status_category: Option<String>,
}

/// `GET /api/issues/{id}/children` 响应包装（`issues` 缺失/null → 空）。
#[derive(Debug, Default, Deserialize)]
struct DaemonIssueChildrenResponse {
    #[serde(default, deserialize_with = "deserialize_vec_or_null")]
    issues: Vec<DaemonIssueChild>,
}

/// `POST /api/issues` 响应包装（201 Created / 409 Duplicate 均返回 `{"issue": ...}`）。
#[derive(Debug, Default, Deserialize)]
struct DaemonIssueResponse {
    #[serde(default)]
    issue: Option<DaemonIssueDetail>,
}

/// `POST /api/upload-file` 响应（DB 兜底时 `id` 为空串；缺失/非字符串分别处理）。
#[derive(Debug, Default, Deserialize)]
struct UploadFileResponse {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    markdown_url: Option<String>,
    #[serde(default)]
    download_url: Option<String>,
}

/// 在途下载块的队列上限：单文件按块流式复制，内存占用与文件大小无关。
const DOWNLOAD_QUEUE_CHUNKS: usize = 2;

/// 正在下载的一个附件，作为阻塞 [`Read`] 交给落盘方（E2）。
///
/// 异步任务把响应体按块经有界队列转交，文件不会整体进入内存；读取方提前放弃（落盘
/// 报错或超限）后下一次转交失败，下载随即停止。
pub(crate) struct AttachmentDownload {
    chunks: tokio::sync::mpsc::Receiver<Result<Vec<u8>, io::Error>>,
    pending: Vec<u8>,
    offset: usize,
}

impl AttachmentDownload {
    fn new(mut response: Response) -> Self {
        let (send, chunks) = tokio::sync::mpsc::channel(DOWNLOAD_QUEUE_CHUNKS);
        tauri::async_runtime::spawn(async move {
            loop {
                let chunk = match response.chunk().await {
                    Ok(Some(chunk)) => Ok(chunk.to_vec()),
                    Ok(None) => break,
                    // 传输错误原文可能带签名下载地址，不向外传。
                    Err(_) => Err(io::Error::other("attachment download failed")),
                };
                if send.send(chunk).await.is_err() {
                    break;
                }
            }
        });
        Self {
            chunks,
            pending: Vec::new(),
            offset: 0,
        }
    }
}

impl Read for AttachmentDownload {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.offset == self.pending.len() {
            loop {
                match self.chunks.blocking_recv() {
                    // 正文结束；读取方放弃后的取消同样读作结束。
                    None => return Ok(0),
                    Some(Err(error)) => return Err(error),
                    Some(Ok(chunk)) if chunk.is_empty() => continue,
                    Some(Ok(chunk)) => self.pending = chunk,
                }
                break;
            }
            self.offset = 0;
        }
        let len = buf.len().min(self.pending.len() - self.offset);
        buf[..len].copy_from_slice(&self.pending[self.offset..self.offset + len]);
        self.offset += len;
        Ok(len)
    }
}

/// 上传请求的逐请求能力声明（F4，答复 `file.go:154-168`）：带上后服务端在附件响应里返回
/// 稳定 `download_url`。它不是 daemon 能力，不进注册能力声明 [`CLIENT_CAPABILITIES`]。
const STABLE_ATTACHMENT_URLS: &str = "stable_attachment_urls";

/// B2 项目选项（`GET .../projects`，不分页）。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonProject {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// B2 发布计划选项行（`id` 为带符号十进制字符串，防 bigint 取整）。
#[derive(Debug, Default, Deserialize)]
pub struct DaemonReleasePlan {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

/// B2 发布计划分页结果。
#[derive(Debug, Default)]
pub struct DaemonReleasePlans {
    pub items: Vec<DaemonReleasePlan>,
    pub next_cursor: Option<String>,
}

// ===== skill 同步 wire 类型（设计 `.claude/design/multica_skill/` §3-§5）=====
//
// 心跳 ack（C-link 推送侧）与发现/导入上报 body（此文件定义），拉取 REST 响应（同上）。
// 上报结构 `status` 用 `&'static str`：值域固定 completed/failed，编译期约束 + 零 String 分配；
// Option 字段**不加** skip_serializing_if——multica 端按显式 null/缺失区分上报形态（测试锁定该契约）。

/// 心跳 ack（`POST /api/daemon/heartbeat` 响应，multica `pkg/protocol/messages.go:315-329`）。
///
/// server 只回非空 pending 字段（缺失 = 无待办）；`pending_update`/`pending_model_list` 为 v1 占位，
/// 仅反序列化不消费（模型/更新推送后续版本接入）。单数旧字段 `pending_local_skill_import` 不在结构体上，
/// serde 未知字段容忍即忽略——码灵已声明 `supports_batch_import: true`，服务端按批量形式下发。
#[derive(Debug, Deserialize)]
pub struct HeartbeatAck {
    pub status: String,
    pub pending_local_skills: Option<PendingLocalSkillsRef>,
    pub pending_local_skill_imports: Option<Vec<PendingLocalSkillImportRef>>,
    /// v1 占位不消费。
    pub pending_update: Option<serde_json::Value>,
    /// v1 占位不消费。
    pub pending_model_list: Option<serde_json::Value>,
    /// runtime-assets（角色共享）工单引用（通道 B；与 skill 待办同模型：server 只回非空 pending
    /// 字段，缺失 = 无待办）。每次心跳最多一个工单，多个排队靠后续心跳逐个消化（server 侧限速）。
    /// 处理 spawn 独立任务（`runtime_assets::handle_runtime_assets_request`），不阻塞心跳 tick。
    pub pending_runtime_assets: Option<PendingRuntimeAssetsRef>,
}

/// 心跳 ack：本地 skill 发现待办引用（仅 requestId，详情由发现处理自行扫描）。
#[derive(Debug, Deserialize)]
pub struct PendingLocalSkillsRef {
    pub id: String,
}

/// 心跳 ack：本地 skill 导入待办引用（requestId + 目标 skill_key）。
#[derive(Debug, Deserialize)]
pub struct PendingLocalSkillImportRef {
    pub id: String,
    pub skill_key: String,
}

/// 心跳 ack：runtime-assets（角色共享）工单引用（requestId + 建议 action）。
///
/// action 只是建议性预分类，**权威 action 以工单详情为准**（详情 GET 是认领后的必经步骤），
/// 分发器不依赖本字段判定工单类型。
#[derive(Debug, Deserialize)]
pub struct PendingRuntimeAssetsRef {
    pub id: String,
    #[serde(default)]
    pub action: String,
}

/// 发现上报 body（`POST .../local-skills/{requestId}/result`，multica `runtime_local_skills.go`）。
#[derive(Debug, Serialize)]
pub struct LocalSkillListReport {
    pub status: &'static str,
    pub skills: Vec<LocalSkillSummary>,
    pub supported: bool,
    /// 码灵不支持 MCP skill 上报，恒 false（如实上报能力，server 据此不下发 MCP 待办）。
    pub mcp_supported: bool,
    pub error: Option<String>,
}

/// 发现上报的单个 skill summary。`key` = 本地目录名（canonical 身份，导入待办回传它定位目录）；
/// `root` 恒 `"provider"`（v1 只上报码灵自有全局库一层）。
#[derive(Debug, Serialize)]
pub struct LocalSkillSummary {
    pub key: String,
    pub name: String,
    pub description: String,
    pub source_path: String,
    pub provider: String,
    pub root: &'static str,
    pub file_count: i64,
}

/// 导入上报 body（`POST .../local-skills/import/{requestId}/result`）。
#[derive(Debug, Serialize)]
pub struct LocalSkillImportReport {
    pub status: &'static str,
    pub skill: Option<LocalSkillBundle>,
    pub error: Option<String>,
}

/// 导入上报的 skill 打包。`content` = SKILL.md **原文**（含 frontmatter 与附加字段，Q5 修正：原样透传）。
#[derive(Debug, Serialize)]
pub struct LocalSkillBundle {
    pub name: String,
    pub description: String,
    pub content: String,
    pub source_path: String,
    pub provider: String,
    pub files: Vec<LocalSkillFile>,
}

/// 导入上报的支撑文件（`path` 为相对 skill 目录的 `/` 分隔路径）。
#[derive(Debug, Serialize)]
pub struct LocalSkillFile {
    pub path: String,
    pub content: String,
}

/// 拉取：`GET /api/skills` 列表项（summary 不含 content——列表性能刻意省略，正文按需 GET 详情）。
#[derive(Debug, Deserialize)]
pub struct RemoteSkillSummary {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub updated_at: Option<String>,
}

/// 拉取：`GET /api/skills/{id}` 详情（content 可能带 frontmatter——multica DB 不强制 body-only，
/// 组装端判别剥离，见 `local_skills::assemble_pulled_skill_md`）。
#[derive(Debug, Deserialize)]
pub struct RemoteSkillDetail {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub content: String,
}

/// 拉取：`GET /api/skills/{id}/files` 的支撑文件项（端点默认 `includeContent=true` 返回正文）。
///
/// files 列表**不含根 SKILL.md**——它单独由 detail 的 `content` 承载（multica 契约硬约定，
/// 每层显式排除：`builtin_skills.go:85-93` WalkDir 跳过、daemon `local_skills.go:363` 发现排除、
/// `execenv/context.go:976-994` 落盘兜底去重）。落库侧仍校验防御（拒绝根 `SKILL.md` 混入）。
#[derive(Debug, Deserialize)]
pub struct RemoteSkillFile {
    pub path: String,
    #[serde(default)]
    pub size: i64,
    #[serde(default)]
    pub content: String,
}

/// 拉取：files 响应容错包装（`{files:[...]}` 或裸数组，照搬 [`WorkspacesResponse`] untagged 惯例）。
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum SkillFilesResponse {
    Wrapped { files: Vec<RemoteSkillFile> },
    Bare(Vec<RemoteSkillFile>),
}

// ===== runtime-assets（角色/工作流共享通道 B）wire 类型 =====
//
// 设计：角色 `.claude/design/multica-role-management/` §4；工作流
// `.claude/design/multica-workflow-management/码灵对接说明(1).md` §4。两类资产共用同一组
// 端点与工单形态，由详情 `asset_type`（role / workflow）区分；三种工单由 action/item_id 区分：
// - list（盘点）：`GET .../assets/request/{id}` → 枚举本地资产，**只报摘要不报正文**；
// - export（提取）：action=install 且 item_id 空、payload={asset_key} → 按 key 读完整资产回传；
// - push-install（推送安装）：action=install 且 item_id 非空、payload 即资产正文 → 落库 + 回报名字。

/// `GET /api/daemon/runtimes/{rid}/assets/request/{requestId}` —— 工单详情（权威 action 来源）。
///
/// 分类后才解码 payload：避免把尚未校验数量的 Skill 附件展开成 JSON 对象树。
#[derive(Debug, Deserialize)]
pub struct RuntimeAssetsRequest {
    /// `list` | `install` | `uninstall`（详情权威值；ack 里的 action 只是建议）。wire 上
    /// export 仍是 `install`（multica 兼容已部署客户端的别名：item_id 空 + payload.asset_key
    /// 即 export）。
    pub action: String,
    /// `role` | `workflow`（list 工单也以详情该字段为权威——ack 对 list 不带 asset_type，
    /// 必须先 GET 再回报；空 = 尚未分化的旧 server，按 role 容忍）。
    #[serde(default)]
    pub asset_type: String,
    /// 空 = export（本机提取），非空（market item uuid）= push-install（推送安装）。
    #[serde(default)]
    pub item_id: String,
    /// Market Skill 的本地目录 key（不从 payload.name 推断）。
    #[serde(default)]
    pub slug: Option<String>,
    /// Present on lifecycle-aware servers. A terminal/stale detail cannot authorize a Skill write.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub payload: Option<Box<serde_json::value::RawValue>>,
}

/// export 工单详情 payload（`{"asset_key":"pf-my-role"}`；两类资产同形，key 空间各归各）。
#[derive(Debug, Deserialize)]
pub struct RuntimeAssetsExportPayload {
    pub asset_key: String,
}

/// list 工单上报 body（`POST .../assets/{requestId}/result`）。
///
/// Option 字段不加 skip_serializing_if（与 skill 上报同约定：server 按显式 null/缺失区分上报形态）。
#[derive(Debug, Serialize)]
pub struct RuntimeAssetsListReport {
    pub status: &'static str,
    pub supported: bool,
    pub assets: Vec<RuntimeAssetSummary>,
    pub error: Option<String>,
}

/// list 上报的单个资产摘要（无正文；`key` = 本地资产 id，export 工单按它回取；
/// `type` = `role` | `workflow`，web 弹窗按传入类型渲染，混类会显示错乱）。
#[derive(Debug, Serialize)]
pub struct RuntimeAssetSummary {
    pub key: String,
    pub r#type: &'static str,
    pub name: String,
    pub description: String,
    pub is_builtin: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// export 工单回传的交付物 payload：角色交换文档或工作流模板 envelope（两类资产同端点，
/// 形态由工单 asset_type 决定；untagged 序列化即内层文档本身，不带类型标签）。
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum RuntimeAssetPayload {
    Role(gold_band::app::MulticaRoleExchange),
    Workflow(gold_band::app::MulticaWorkflowExchange),
    WorkflowLegacy {
        id: String,
        name: String,
        #[serde(rename = "isBuiltIn")]
        is_built_in: bool,
        workflow: gold_band::dsl::WorkflowDsl,
    },
    Skill(super::runtime_assets::runtime_skill::WireSkillBundle),
}

/// export / push-install / uninstall 工单上报 body（`POST .../assets/install/{requestId}/result`
/// 三动作共用——路径段 install 是历史命名，multica 侧约定不新建 /uninstall/.../result）。
///
/// export completed → `payload`（资产正文）；push-install completed → `result`（实际落库 key
/// + 可读展示名）；uninstall completed → `result`（`removed_key`）；failed → `error`。
#[derive(Debug, Serialize)]
pub struct RuntimeAssetsInstallReport {
    pub status: &'static str,
    pub payload: Option<RuntimeAssetPayload>,
    pub result: Option<RuntimeAssetsReportResult>,
    pub error: Option<String>,
}

/// completed 上报的 `result` 载荷（push-install 与 uninstall 双形态）。
///
/// multica 对 result 仅透传给 UI 轮询、不解析具体字段（自由 map）；untagged 序列化即内层
/// 对象本身，与该契约兼容且保留码灵侧类型安全。
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum RuntimeAssetsReportResult {
    Install(RuntimeAssetsInstallResult),
    Uninstall(RuntimeAssetsUninstallResult),
    SkillInstall {
        installed_key: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        installed_display_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        outcome: Option<&'static str>,
    },
}

/// push-install completed 的结果。
///
/// `installed_key` = 实际落库资产 key（role：新本地 profile.id；workflow：落库模板 id——
/// 均与 list/export 同一 key 空间，网页端可据此回查；M5-cz 字段名对齐 2026-11-13 协议文档
/// §3.3，旧字段名 `installed_name`）；`installed_display_name` = 实际落库展示名（multica 反馈
/// P3——id 形如 `pf-mcx1a2` 用户不可读；改名拷贝场景下它是**实际**名「xx-2」而非市场原名，
/// multica 侧市场名兜底无法覆盖；builtin 改名副本时必传）；`outcome` = 落库形态（#6，
/// `created` / `renamed-copy` / `reused-existing`）——服务端不再从 id/名称兜底猜测「装了副本」
/// 还是「全新安装/已装过」。
#[derive(Debug, Serialize)]
pub struct RuntimeAssetsInstallResult {
    pub installed_key: String,
    pub installed_display_name: String,
    pub outcome: &'static str,
}

/// uninstall completed 的结果：带回被卸载的 asset key 便于 multica UI / 排查对账
/// （2026-11-13 协议文档 §3.4 示例字段 `removed_key`，M5-cz 对齐；旧字段名 `uninstalled_key`）。
#[derive(Debug, Serialize)]
pub struct RuntimeAssetsUninstallResult {
    pub removed_key: String,
}

const DAEMON_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// 一份 issue 详情（含 `flow.nodes[]`）的读取上限：按需展开与结论受理快照共用同一预算。
const MAX_ISSUE_BYTES: usize = 4 * 1024 * 1024;
const MAX_WRITE_ERROR_BYTES: usize = 8 * 1024;
const ATTACHMENT_ERROR_CODES: [&str; 3] = [
    "invalid_attachment_id",
    "too_many_attachments",
    "attachment_validation_failed",
];

fn daemon_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "x-client-capabilities",
        CLIENT_CAPABILITIES
            .join(", ")
            .parse()
            .expect("static daemon capability names form a valid header"),
    );
    headers
}

/// The file part of an upload carries its file name and declares its type from
/// that name; the server keeps the type on the attachment (2026-12-25 reference 3.6).
fn upload_file_part(part: reqwest::multipart::Part, filename: &str) -> reqwest::multipart::Part {
    let mime = gold_band::provider::file_mime_type(std::path::Path::new(filename));
    // The helper builds its types with `mime_guess`, which always yields a valid one.
    part.file_name(filename.to_owned())
        .mime_str(&mime)
        .expect("a MIME type guessed from the file name parses")
}

fn daemon_http_builder() -> reqwest::ClientBuilder {
    let builder = Client::builder().default_headers(daemon_headers());
    // Loopback HTTP tests must not inherit the Windows desktop proxy.
    #[cfg(test)]
    let builder = builder.no_proxy();
    builder.timeout(DAEMON_REQUEST_TIMEOUT)
}

/// 按传输策略在进程内复用连接池和 TLS 上下文。普通请求保留默认策略，附件下载需要跟随重定向。
fn shared_http() -> &'static Client {
    static HTTP: OnceLock<Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        daemon_http_builder()
            .build()
            .expect("reqwest client build with default settings must not fail")
    })
}

/// `/report` 追加消息没有幂等键。reqwest 的重定向和协议重试均为客户端级策略。
fn shared_report_http() -> &'static Client {
    static HTTP: OnceLock<Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        daemon_http_builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .expect("reqwest report client build must not fail")
    })
}

/// multica HTTP client。`token` 为 PAT（已登录）或登录期的临时 JWT（None=未认证）。
///
/// `Clone` 廉价（`http` 是 `reqwest::Client` 的 Arc clone；`base_url`/`token` 仅 String）——供并发扇出
/// （把 client clone 进 spawn 任务）。复用 [`shared_http`] 的连接池，杜绝每调用重建 client。
#[derive(Clone)]
pub struct MulticaClient {
    http: Client,
    base_url: String,
    token: Option<String>,
}

impl MulticaClient {
    /// 构造 client（`base_url` 应已 normalize）。`token=None` 时请求不带 Authorization。
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Result<Self, MulticaError> {
        let base_url = base_url.into();
        if base_url.trim().is_empty() {
            return Err(MulticaError::NotConfigured);
        }
        Ok(Self {
            http: shared_http().clone(),
            base_url,
            token,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), path)
    }

    /// 发送已认证请求并按状态码映射错误（map_status）。
    ///
    /// `per_request_timeout` 可覆盖 client 级 30s 默认值；`workspace_id` 注入 `X-Workspace-ID` 头。
    async fn send(
        &self,
        method: Method,
        path: &str,
        workspace_id: Option<&str>,
        per_request_timeout: Option<Duration>,
    ) -> Result<Response, MulticaError> {
        let mut req = self.http.request(method.clone(), self.url(path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        if let Some(ws) = workspace_id {
            req = req.header("X-Workspace-ID", ws);
        }
        if let Some(d) = per_request_timeout {
            req = req.timeout(d);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("{method} {path} failed: {e}")))?;
        map_status(path, resp.status())?;
        Ok(resp)
    }

    /// 发送带 JSON body 的已认证请求（统一 auth + 可选 `X-Workspace-ID` 头 + status 映射）。
    async fn json_send<T: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        workspace_id: Option<&str>,
        body: &T,
        per_request_timeout: Option<Duration>,
    ) -> Result<Response, MulticaError> {
        let response = self
            .json_send_raw(
                &self.http,
                method,
                path,
                workspace_id,
                body,
                per_request_timeout,
            )
            .await?;
        map_status(path, response.status())?;
        Ok(response)
    }

    /// Preserve the HTTP status for endpoints with a specific rejection contract.
    async fn json_send_raw<T: Serialize + ?Sized>(
        &self,
        http: &Client,
        method: Method,
        path: &str,
        workspace_id: Option<&str>,
        body: &T,
        per_request_timeout: Option<Duration>,
    ) -> Result<Response, MulticaError> {
        let mut req = http.request(method.clone(), self.url(path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        if let Some(ws) = workspace_id {
            req = req.header("X-Workspace-ID", ws);
        }
        if let Some(d) = per_request_timeout {
            req = req.timeout(d);
        }
        req.json(body)
            .send()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("{method} {path} failed: {e}")))
    }

    /// 发送带 body 的已认证 POST 并按状态码映射错误，返回反序列化结果。
    ///
    /// 用 `self.token`（PAT）做 Bearer；create_token（登录期用临时 JWT）因 token 来源不同，仍走自有请求。
    async fn post_json<T, R>(&self, path: &str, body: &T) -> Result<R, MulticaError>
    where
        T: Serialize + ?Sized,
        R: DeserializeOwned,
    {
        let resp = self.json_send(Method::POST, path, None, body, None).await?;
        resp.json::<R>()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))
    }

    /// 一般请求网络错误重试（开发设计 2.3：网络错误重试 3 次，4xx 不重试直接映射错误码）。
    ///
    /// 仅对 `NetworkFailed`（reqwest 传输/超时/解码错误）退避重试；AuthFailed/ClaimConflict/
    /// TaskNotFound 等确定错误码立即返回，不浪费重试次数。
    async fn with_network_retry<T, F, Fut>(
        &self,
        operation: &str,
        mut attempt: F,
    ) -> Result<T, MulticaError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<T, MulticaError>>,
    {
        let mut last: Option<MulticaError> = None;
        for n in 0..NETWORK_RETRY_ATTEMPTS {
            match attempt().await {
                Ok(value) => return Ok(value),
                Err(err @ MulticaError::NetworkFailed(_)) => {
                    last = Some(err);
                    if n + 1 < NETWORK_RETRY_ATTEMPTS {
                        let backoff = NETWORK_RETRY_BASE_SECS.saturating_mul(1u64 << n.min(5));
                        tokio::time::sleep(Duration::from_secs(backoff)).await;
                    }
                }
                Err(other) => return Err(other),
            }
        }
        Err(last.unwrap_or_else(|| {
            MulticaError::NetworkFailed(format!("{operation} failed after retries"))
        }))
    }

    // ===== M1 登录相关 =====

    /// `GET /api/me` —— 验证 PAT 有效，返回用户信息。
    pub async fn verify_pat(&self) -> Result<UserInfo, MulticaError> {
        let resp = self.send(Method::GET, "/api/me", None, None).await?;
        resp.json::<UserInfo>()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("decode /api/me failed: {e}")))
    }

    /// `POST /api/tokens` —— 用 JWT 换 PAT（browser_login 第二步）。
    /// `jwt` 为回调收到的临时 JWT；返回长期 PAT（`mul_...`）。
    pub async fn create_token(
        &self,
        jwt: &str,
        name: &str,
        expires_in_days: u32,
    ) -> Result<String, MulticaError> {
        let body = CreateTokenRequest {
            name: name.to_string(),
            expires_in_days,
        };
        let resp = self
            .http
            .request(Method::POST, self.url("/api/tokens"))
            .bearer_auth(jwt)
            .json(&body)
            .send()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("POST /api/tokens failed: {e}")))?;
        map_status("/api/tokens", resp.status())?;
        let token_resp = resp
            .json::<TokenResponse>()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("decode /api/tokens failed: {e}")))?;
        if token_resp.token.trim().is_empty() {
            return Err(MulticaError::AuthFailed(
                "empty PAT in /api/tokens response".into(),
            ));
        }
        Ok(token_resp.token)
    }

    /// `POST /api/tokens/current/renew` —— PAT 续期（M5-dg，幂等安全可盲调）。
    ///
    /// server 契约：剩余 >7d → 200 no-op（`renewed=false`）；≤7d → 200 顺延 now+90d；已过期/
    /// 吊销 → 401（[`MulticaError::TokenInvalid`]）；非 `mul_` token → 400。到期时间以响应
    /// `expires_at` 为准。client 内不重试：401/4xx 是确定结论，网络失败由调用方（心跳循环）
    /// 按短周期重试（`PAT_RENEW_RETRY_SECS`，不吃满 3d 轮询间隔）。
    pub async fn renew_pat(&self) -> Result<RenewPatResponse, MulticaError> {
        let resp = self
            .send(Method::POST, "/api/tokens/current/renew", None, None)
            .await?;
        resp.json::<RenewPatResponse>().await.map_err(|e| {
            MulticaError::NetworkFailed(format!("decode /api/tokens/current/renew failed: {e}"))
        })
    }

    /// `GET /api/workspaces` —— workspace 成员列表（容错包装/裸数组）。
    pub async fn list_workspaces(&self) -> Result<Vec<WorkspaceInfo>, MulticaError> {
        let resp = self
            .send(Method::GET, "/api/workspaces", None, None)
            .await?;
        let parsed = resp.json::<WorkspacesResponse>().await.map_err(|e| {
            MulticaError::NetworkFailed(format!("decode /api/workspaces failed: {e}"))
        })?;
        Ok(match parsed {
            WorkspacesResponse::Wrapped { workspaces } => workspaces,
            WorkspacesResponse::Bare(v) => v,
        })
    }

    // ===== M2 daemon 注册/心跳/恢复（开发设计 2.6 / 4.2）=====

    /// `POST /api/daemon/register` —— 全量注册（幂等），取回 server 分配的 runtime_id 列表。
    ///
    /// 一般请求：网络错误重试 3 次，4xx 不重试（直接映射错误码）。用于**一次性**调用（启动 / connect /
    /// 绑定即时）——这些路径无上层循环兜底，故在 client 内退避重试。
    pub async fn register(&self, req: &RegisterRequest) -> Result<RegisterResponse, MulticaError> {
        self.with_network_retry("register", || async {
            self.post_json("/api/daemon/register", req).await
        })
        .await
    }

    /// `POST /api/daemon/register` —— 单次注册（无 client 内重试 + liveness 短超时），供常驻心跳 tick 自愈用。
    ///
    /// 与 [`register`](MulticaClient::register) 的区别：后者带 `with_network_retry`（3 次，单次最长 30s），
    /// 适合一次性调用。而自愈注册由 3s 心跳 tick 驱动——**循环即重试**；若再嵌套 client 内 3×30s 退避，
    /// 弱网下单 tick 可超 90s，阻塞后续心跳（runtime 离线超 150s 会被 sweeper 回收）。
    /// 故自愈路径用单次 register + per-request 短超时：失败下 tick 自然重试，单 tick 耗时有界。
    pub async fn register_once(
        &self,
        req: &RegisterRequest,
    ) -> Result<RegisterResponse, MulticaError> {
        let resp = self
            .json_send(
                Method::POST,
                "/api/daemon/register",
                None,
                req,
                Some(Duration::from_secs(LIVENESS_TIMEOUT_SECS)),
            )
            .await?;
        resp.json::<RegisterResponse>().await.map_err(|e| {
            MulticaError::NetworkFailed(format!("decode /api/daemon/register failed: {e}"))
        })
    }

    /// `POST /api/daemon/heartbeat` —— 维持 runtime 在线（常驻 3s）并取回待办 ack。
    ///
    /// body `{runtime_id, supports_batch_import: true}`。响应携带 skill 发现/导入待办
    /// （[`HeartbeatAck`]，仅非空时下发）——调用方（心跳 tick）据 ack 分发处理，**绝不**在本方法内
    /// 处理待办（保持 liveness 单次请求短超时有界，待办处理 spawn 独立任务）。失败仅记日志
    /// （下一 tick 自然重试），不在 client 内重试（循环即重试）。走单次请求 + **liveness 短超时**
    /// （覆盖 client 级 30s），防 server 慢响应拖垮整个心跳 tick。
    pub async fn heartbeat(&self, runtime_id: &str) -> Result<HeartbeatAck, MulticaError> {
        let body = serde_json::json!({
            "runtime_id": runtime_id,
            "supports_batch_import": true,
        });
        let resp = self
            .json_send(
                Method::POST,
                "/api/daemon/heartbeat",
                None,
                &body,
                Some(Duration::from_secs(LIVENESS_TIMEOUT_SECS)),
            )
            .await?;
        resp.json::<HeartbeatAck>().await.map_err(|e| {
            MulticaError::NetworkFailed(format!("decode /api/daemon/heartbeat ack failed: {e}"))
        })
    }

    // ===== 云端工作流正式契约：B1 看板 / 单条预览 / B2 选项（2026-12-22 契约答复 二）=====

    /// `GET /api/daemon/runtimes/{runtime_id}/task-board` —— B1 只读看板（PAT Bearer，无
    /// `X-Workspace-ID`，单次请求不重试；只编码 Some 参数）。
    ///
    /// 状态码：2xx 解析响应；401→TokenInvalid；403/404→AuthFailed（契约 B1：404 表示无权限/
    /// 不可见）；其余（含 400 游标/过滤器不符）→NetworkFailed。
    pub async fn daemon_task_board(
        &self,
        runtime_id: &str,
        query: &DaemonTaskBoardQuery,
    ) -> Result<DaemonTaskBoardResponse, MulticaError> {
        let path = format!("/api/daemon/runtimes/{runtime_id}/task-board");
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(value) = query.status_group.as_deref() {
            params.push(("status_group", value.to_owned()));
        }
        if let Some(value) = query.project_id.as_deref() {
            params.push(("project_id", value.to_owned()));
        }
        if let Some(value) = query.release_plan_id.as_deref() {
            params.push(("release_plan_id", value.to_owned()));
        }
        if let Some(value) = query.q.as_deref() {
            params.push(("q", value.to_owned()));
        }
        if let Some(value) = query.limit {
            params.push(("limit", value.to_string()));
        }
        if let Some(value) = query.cursor.as_deref() {
            params.push(("cursor", value.to_owned()));
        }
        if let Some(value) = query.task_cursor.as_deref() {
            params.push(("task_cursor", value.to_owned()));
        }
        let resp = self.daemon_get(&path, &params).await?;
        map_daemon_task_board_status(&path, resp.status())?;
        resp.json::<DaemonTaskBoardResponse>()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))
    }

    /// `GET /api/daemon/runtimes/{runtime_id}/tasks/{task_id}` —— 单条只读预览（不领取不启动）。
    ///
    /// 状态码：401→TokenInvalid；403→AuthFailed；404→TaskNotFound（任务不可见/状态离场/
    /// 不属该 runtime）；409 及其它非 2xx→NetworkFailed。
    pub async fn daemon_task_preview(
        &self,
        runtime_id: &str,
        task_id: &str,
    ) -> Result<DaemonTask, MulticaError> {
        let path = format!("/api/daemon/runtimes/{runtime_id}/tasks/{task_id}");
        let resp = self.daemon_get(&path, &[]).await?;
        map_daemon_preview_status(&path, resp.status())?;
        resp.json::<DaemonTask>()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))
    }

    /// `GET /api/daemon/workspaces/{workspace_id}/projects` —— B2 项目选项（不分页）。
    ///
    /// 响应容错：裸数组，或对象含 `projects` / `items` 数组。状态码：401→TokenInvalid；
    /// 403/404→AuthFailed（契约答复二.6：该端点无项目路径参数，404 只可能是 workspace
    /// 不可见/无权限）；其它→NetworkFailed。
    pub async fn daemon_projects(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<DaemonProject>, MulticaError> {
        let path = format!("/api/daemon/workspaces/{workspace_id}/projects");
        let resp = self.daemon_get(&path, &[]).await?;
        // Contract reply 二.6: a 404 on the workspace project list can only
        // mean the workspace is invisible, unlike a missing single project.
        if !resp.status().is_success() {
            return Err(match resp.status().as_u16() {
                401 => MulticaError::TokenInvalid(format!("{path}: HTTP {}", resp.status())),
                403 | 404 => MulticaError::AuthFailed(format!("{path}: HTTP {}", resp.status())),
                _ => MulticaError::NetworkFailed(format!("{path}: HTTP {}", resp.status())),
            });
        }
        let value: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))?;
        let items = extract_daemon_array(&value, &["projects", "items"]).ok_or_else(|| {
            MulticaError::NetworkFailed(format!("decode {path} failed: expected array"))
        })?;
        items
            .iter()
            .map(|item| {
                serde_json::from_value::<DaemonProject>(item.clone()).map_err(|e| {
                    MulticaError::NetworkFailed(format!("decode {path} item failed: {e}"))
                })
            })
            .collect()
    }

    /// `GET /api/daemon/workspaces/{workspace_id}/projects/{project_id}/release-plans` ——
    /// B2 发布计划 keyset 分页。
    ///
    /// 响应容错：对象含 `release_plans` / `plans` / `items` 数组或裸数组为 items；
    /// `next_cursor`（或 `nextCursor`）为游标；行内 `id` 接受字符串或整数并转字符串保真，
    /// 缺失/空/非整数数字 id 视为解析失败（不静默丢行）。状态码：401→TokenInvalid；
    /// 403→AuthFailed；404→TaskNotFound（契约答复二.6：项目不存在，区别于项目列表的 workspace 不可见）；
    /// 其它→NetworkFailed。
    pub async fn daemon_release_plans(
        &self,
        workspace_id: &str,
        project_id: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> Result<DaemonReleasePlans, MulticaError> {
        let path =
            format!("/api/daemon/workspaces/{workspace_id}/projects/{project_id}/release-plans");
        let mut params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
        if let Some(value) = cursor {
            params.push(("cursor", value.to_owned()));
        }
        let resp = self.daemon_get(&path, &params).await?;
        map_daemon_options_status(&path, resp.status())?;
        let value: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))?;
        let items = extract_daemon_array(&value, &["release_plans", "plans", "items"]).ok_or_else(
            || MulticaError::NetworkFailed(format!("decode {path} failed: expected array")),
        )?;
        let next_cursor = value
            .get("next_cursor")
            .or_else(|| value.get("nextCursor"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let items = items
            .iter()
            .map(|item| parse_daemon_release_plan(item, &path))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(DaemonReleasePlans { items, next_cursor })
    }

    /// 单次 GET（PAT Bearer；不带 `X-Workspace-ID`；不重试、不做状态映射）。
    async fn daemon_get(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Response, MulticaError> {
        let mut req = self.http.request(Method::GET, self.url(path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        if !query.is_empty() {
            req = req.query(query);
        }
        req.send()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("GET {path} failed: {e}")))
    }

    // ===== 云端工作流正式契约：任务令牌 / 指定任务生命周期 / 结论提交 =====

    /// 以指定 Bearer 替换当前 token，复制 http 连接池与 base_url。
    ///
    /// 新客户端**不携带原 PAT**；用于以 `mat_` 任务令牌调用成员面端点（flow 结论 / 阻塞）。
    pub(crate) fn with_token(&self, token: impl Into<String>) -> MulticaClient {
        MulticaClient {
            http: self.http.clone(),
            base_url: self.base_url.clone(),
            token: Some(token.into()),
        }
    }

    pub(crate) async fn daemon_auto_pending(
        &self,
        runtime_id: &str,
        project_id: &str,
        cursor: Option<&str>,
    ) -> Result<DaemonAutoPage, MulticaError> {
        if !daemon_id_segment(runtime_id) || !daemon_id_segment(project_id) {
            return Err(MulticaError::RuntimeOffline);
        }
        let path = format!("/api/daemon/runtimes/{runtime_id}/tasks/auto-pending");
        let mut query = vec![
            ("project_id", project_id.to_owned()),
            ("limit", "1".to_owned()),
        ];
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor.to_owned()));
        }
        let resp = self.daemon_get(&path, &query).await?;
        map_daemon_task_board_status(&path, resp.status())?;
        // One row of identifiers and one opaque cursor; never buffer a task backlog.
        let page = response_bytes(resp, 64 * 1024)
            .await
            .and_then(|bytes| serde_json::from_slice::<DaemonAutoPage>(&bytes).ok())
            .ok_or_else(|| MulticaError::NetworkFailed(path.clone()))?;
        if page.tasks.len() > 1
            || page.next_cursor.as_deref().is_some_and(|next| {
                page.tasks.is_empty() || next.trim().is_empty() || Some(next) == cursor
            })
        {
            return Err(MulticaError::NetworkFailed(path));
        }
        Ok(page)
    }

    /// `POST /api/daemon/runtimes/{runtime_id}/tasks/{task_id}/claim` —— 指定领取。
    ///
    /// 单次请求、空 body、Bearer self.token；不附加 `X-Workspace-ID` / `X-Actor-Source` /
    /// `X-Task-ID`。2xx 解析 `{"task": DaemonTask|null}`（缺失/null → None）；404 = 不可领 →
    /// None；401 → TokenInvalid；403 → AuthFailed；其它非 2xx → NetworkFailed。
    pub(crate) async fn daemon_claim_task(
        &self,
        runtime_id: &str,
        task_id: &str,
    ) -> Result<Option<DaemonTask>, MulticaError> {
        self.claim_task(runtime_id, task_id, false).await
    }

    pub(crate) async fn daemon_claim_task_auto(
        &self,
        runtime_id: &str,
        task_id: &str,
    ) -> Result<Option<DaemonTask>, MulticaError> {
        if !daemon_id_segment(runtime_id) || !daemon_id_segment(task_id) {
            return Err(MulticaError::RuntimeOffline);
        }
        self.claim_task(runtime_id, task_id, true).await
    }

    async fn claim_task(
        &self,
        runtime_id: &str,
        task_id: &str,
        automatic: bool,
    ) -> Result<Option<DaemonTask>, MulticaError> {
        let path = format!("/api/daemon/runtimes/{runtime_id}/tasks/{task_id}/claim");
        let mut request = self.empty_post_request(&path);
        if automatic {
            request = request.header("X-Claim-Mode", "auto");
        }
        let resp = request
            .send()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("POST {path} failed: {e}")))?;
        let status = resp.status();
        tracing::debug!(
            stage = "claim",
            task = task_id,
            automatic,
            status = status.as_u16(),
            "multica claim response"
        );
        if status.is_success() {
            // reqwest marks both interrupted reads and malformed JSON as decode errors.
            // Only a fully received response can establish a task-specific failure.
            let body = resp
                .bytes()
                .await
                .map_err(|_| MulticaError::ClaimUnconfirmed)?;
            let parsed = serde_json::from_slice::<DaemonClaimResponse>(&body)
                .map_err(|_| MulticaError::ClaimInvalidResponse)?;
            return Ok(parsed.task);
        }
        if automatic
            && status == StatusCode::CONFLICT
            && response_bytes(resp, 8 * 1024)
                .await
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|body| body["code"] == "auto_claim_conflict")
        {
            return Ok(None);
        }
        match status.as_u16() {
            404 => Ok(None),
            401 => Err(MulticaError::TokenInvalid(format!("{path}: HTTP {status}"))),
            403 => Err(MulticaError::AuthFailed(format!("{path}: HTTP {status}"))),
            _ => Err(MulticaError::NetworkFailed(format!(
                "{path}: HTTP {status}"
            ))),
        }
    }

    /// `POST /api/daemon/tasks/{task_id}/start` —— 启动确认（单次请求）。路径按 2026-12-25
    /// 参考 3.2：任务本身指明所属 Runtime，路径里不再带 runtime 段。
    pub(crate) async fn daemon_start_task(&self, task_id: &str) -> DaemonWriteOutcome {
        let path = format!("/api/daemon/tasks/{task_id}/start");
        self.empty_write_post(&path).await
    }

    pub(crate) async fn daemon_cancel_ack(&self, task_id: &str) -> DaemonWriteOutcome {
        if !daemon_id_segment(task_id) {
            return DaemonWriteOutcome::Rejected;
        }
        self.empty_write_post(&format!("/api/daemon/tasks/{task_id}/cancel-ack"))
            .await
    }

    /// `POST /api/daemon/tasks/{task_id}/fail` —— 已确认启动的执行没有成功结束时上报技术
    /// 失败。用 daemon 令牌、单次请求、不重放；结果不明不重发。
    pub(crate) async fn daemon_fail_task(
        &self,
        task_id: &str,
        error: &str,
        failure_reason: &str,
    ) -> DaemonWriteOutcome {
        let path = format!("/api/daemon/tasks/{task_id}/fail");
        let body = FailRequest {
            error: error.to_owned(),
            failure_reason: failure_reason.to_owned(),
        };
        self.daemon_post_json(&path, &body).await
    }

    /// `POST /api/daemon/tasks/{task_id}/complete` —— 结束任务（daemon 令牌，单次请求）。
    /// 受阻结论受理后用它释放本机执行：节点仍留在执行者手里，解除受阻时服务端在同一轮
    /// 重新派发任务。
    ///
    /// `output` 是写给任务结果（task.result、看板终态行）的摘要，例如待人工核实的事项
    /// （T4）；`None` 发空体。不传会覆盖需求自身字段的 `completion_output`。
    pub(crate) async fn daemon_complete_task(
        &self,
        task_id: &str,
        output: Option<&str>,
    ) -> DaemonWriteOutcome {
        let path = format!("/api/daemon/tasks/{task_id}/complete");
        let body = match output {
            Some(output) => serde_json::json!({ "output": output }),
            None => serde_json::json!({}),
        };
        self.daemon_post_json(&path, &body).await
    }

    /// `POST /api/daemon/runtimes/{runtime_id}/recover-orphans` —— daemon 启动后对每个 runtime
    /// 调一次（空 body，短超时）。服务端把该 runtime 上已派发、执行中、等待本地目录的任务
    /// 置为失败并自动重试；不动排队中的任务，幂等。
    pub(crate) async fn recover_orphan_tasks(
        &self,
        runtime_id: &str,
    ) -> Result<RecoverOrphansReply, MulticaError> {
        let path = format!("/api/daemon/runtimes/{runtime_id}/recover-orphans");
        let mut req = self.http.request(Method::POST, self.url(&path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        let resp = req
            .timeout(Duration::from_secs(LIVENESS_TIMEOUT_SECS))
            .header(reqwest::header::CONTENT_LENGTH, "0")
            .send()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("POST {path} failed: {e}")))?;
        map_status(&path, resp.status())?;
        resp.json::<RecoverOrphansReply>()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))
    }

    /// `POST /api/daemon/runtimes/{runtime_id}/tasks/{task_id}/release` —— 释放（幂等，单次请求）。
    pub(crate) async fn daemon_release_task(
        &self,
        runtime_id: &str,
        task_id: &str,
    ) -> DaemonWriteOutcome {
        let path = format!("/api/daemon/runtimes/{runtime_id}/tasks/{task_id}/release");
        self.empty_write_post(&path).await
    }

    /// `GET /api/daemon/tasks/{task_id}/status` —— 实时核权任务状态。
    ///
    /// 2xx 解析 `{"status": String}`（缺失/非字符串 → NetworkFailed）；404 → None；
    /// 401 → TokenInvalid；403 → AuthFailed；其它 → NetworkFailed。
    pub(crate) async fn daemon_task_status(
        &self,
        task_id: &str,
    ) -> Result<Option<String>, MulticaError> {
        let path = format!("/api/daemon/tasks/{task_id}/status");
        let resp = self.daemon_get(&path, &[]).await?;
        let status = resp.status();
        if status.is_success() {
            let parsed = resp
                .json::<DaemonTaskStatusResponse>()
                .await
                .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))?;
            return Ok(Some(parsed.status));
        }
        match status.as_u16() {
            404 => Ok(None),
            401 => Err(MulticaError::TokenInvalid(format!("{path}: HTTP {status}"))),
            403 => Err(MulticaError::AuthFailed(format!("{path}: HTTP {status}"))),
            _ => Err(MulticaError::NetworkFailed(format!(
                "{path}: HTTP {status}"
            ))),
        }
    }

    /// `POST /api/daemon/runtimes/{runtime_id}/tasks/{task_id}/prepare-lease` —— 幂等续期 prepare lease。
    pub(crate) async fn daemon_prepare_lease(
        &self,
        runtime_id: &str,
        task_id: &str,
    ) -> DaemonWriteOutcome {
        let path = format!("/api/daemon/runtimes/{runtime_id}/tasks/{task_id}/prepare-lease");
        self.empty_write_post(&path).await
    }

    /// `POST /api/issues/{issue_id}/flow/complete` —— 通过结论。
    ///
    /// 使用 `self.token` 作为 Bearer（任务令牌调用方须用 [`with_token`](Self::with_token)，
    /// 不自动回退/混用 PAT），并带 `X-Workspace-ID`（2026-12-25 参考 3.5）；单次请求，
    /// 400/409/422 仅保留状态、附件错误码与锚点失配标记。受理（2xx）时响应体是需求全量快照（F5），
    /// 随 [`ConclusionWrite::body`] 返回供受理核对；结果判定只看 [`ConclusionWrite::outcome`]。
    pub(crate) async fn flow_complete(
        &self,
        workspace_id: &str,
        issue_id: &str,
        body: &FlowCompleteBody,
    ) -> ConclusionWrite {
        let path = format!("/api/issues/{issue_id}/flow/complete");
        self.member_post_json(workspace_id, &path, body).await
    }

    /// `POST /api/issues/{issue_id}/flow/round-conclusion` —— 不通过结论（认证同 [`flow_complete`]）。
    pub(crate) async fn flow_round_conclusion(
        &self,
        workspace_id: &str,
        issue_id: &str,
        body: &FlowRoundFailBody,
    ) -> ConclusionWrite {
        let path = format!("/api/issues/{issue_id}/flow/round-conclusion");
        self.member_post_json(workspace_id, &path, body).await
    }

    /// `PUT /api/issues/{issue_id}` —— 受阻（认证同 [`flow_complete`]；只提交状态 + block 三字段）。
    /// 受阻不核对受理快照，只返回结果。
    pub(crate) async fn update_issue_blocked(
        &self,
        workspace_id: &str,
        issue_id: &str,
        body: &BlockIssueBody,
    ) -> DaemonWriteOutcome {
        let path = format!("/api/issues/{issue_id}");
        self.member_put_json(workspace_id, &path, body).await
    }

    /// 单次空 body POST（Bearer self.token，不加 `X-Workspace-ID`）。
    fn empty_post_request(&self, path: &str) -> reqwest::RequestBuilder {
        let mut req = self.http.request(Method::POST, self.url(path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        req.header(reqwest::header::CONTENT_LENGTH, "0")
    }

    /// 空 body 写请求 → [`DaemonWriteOutcome`]（网络/发送错误 → Unknown）。
    async fn empty_write_post(&self, path: &str) -> DaemonWriteOutcome {
        match self.empty_post_request(path).send().await {
            Ok(resp) => write_outcome_from_status(resp.status()),
            Err(_) => DaemonWriteOutcome::Unknown,
        }
    }

    /// daemon 面的单次 JSON POST → [`DaemonWriteOutcome`]：Bearer self.token，不带
    /// `X-Workspace-ID`；不套 `map_status`，仅 409 解析错误体。
    async fn daemon_post_json<T: Serialize + ?Sized>(
        &self,
        path: &str,
        body: &T,
    ) -> DaemonWriteOutcome {
        self.write_json_outcome(Method::POST, path, None, body, false)
            .await
            .outcome
    }

    /// 成员面的单次 JSON 写请求（通过/不通过结论）：Bearer self.token + `X-Workspace-ID`；
    /// 受理时保留响应体（需求快照，F5）。
    async fn member_post_json<T: Serialize + ?Sized>(
        &self,
        workspace_id: &str,
        path: &str,
        body: &T,
    ) -> ConclusionWrite {
        self.write_json_outcome(Method::POST, path, Some(workspace_id), body, true)
            .await
    }

    async fn member_put_json<T: Serialize + ?Sized>(
        &self,
        workspace_id: &str,
        path: &str,
        body: &T,
    ) -> DaemonWriteOutcome {
        self.write_json_outcome(Method::PUT, path, Some(workspace_id), body, false)
            .await
            .outcome
    }

    /// 仅正式结论区分 400/409/422 并保留 2xx 快照。读取错误体有界，
    /// 无法解析时仍以 HTTP 状态判定，不保留任意服务端文案。
    async fn write_json_outcome<T: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        workspace_id: Option<&str>,
        body: &T,
        conclusion: bool,
    ) -> ConclusionWrite {
        let mut req = self.http.request(method, self.url(path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        if let Some(workspace_id) = workspace_id {
            req = req.header("X-Workspace-ID", workspace_id);
        }
        let resp = match req.json(body).send().await {
            Ok(resp) => resp,
            Err(error) if error.is_builder() => return DaemonWriteOutcome::Rejected.into(),
            Err(_) => return DaemonWriteOutcome::Unknown.into(),
        };
        let status = resp.status();
        let http = status.as_u16();
        if http == 409 || (conclusion && matches!(http, 400 | 422)) {
            let error = response_bytes(resp, MAX_WRITE_ERROR_BYTES)
                .await
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .unwrap_or_default();
            let conflict = conflict_outcome_from_message(error["error"].as_str());
            if !conclusion {
                return conflict.into();
            }
            let server_code = error["code"].as_str().and_then(|code| {
                ATTACHMENT_ERROR_CODES
                    .into_iter()
                    .find(|known| *known == code)
            });
            return DaemonWriteOutcome::ConclusionRejected {
                http,
                server_code,
                anchor_mismatch: http == 409 && conflict == DaemonWriteOutcome::AnchorMismatch,
            }
            .into();
        }
        if !status.is_success() {
            return write_outcome_from_status(status).into();
        }
        let body = if conclusion {
            response_bytes(resp, MAX_ISSUE_BYTES).await
        } else {
            None
        };
        ConclusionWrite {
            outcome: DaemonWriteOutcome::Accepted,
            body,
        }
    }

    // ===== 云端工作流正式契约：资源写入与核验（2026-12-23 契约补充答复 一.3-一.5） =====

    /// 成员面单次 GET：Bearer `self.token` + `X-Workspace-ID`（不附加 `X-Actor-Source`），
    /// 不做状态映射——调用方按端点语义自行分流 404/401/403。
    async fn member_get(&self, path: &str, workspace_id: &str) -> Result<Response, MulticaError> {
        let mut req = self.http.request(Method::GET, self.url(path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        req.header("X-Workspace-ID", workspace_id)
            .send()
            .await
            .map_err(|e| MulticaError::NetworkFailed(format!("GET {path} failed: {e}")))
    }

    /// An explicit expansion uses a member read, never a task-token write or a board-wide fetch.
    pub(crate) async fn issue_progress_body(
        &self,
        workspace: &str,
        issue: uuid::Uuid,
    ) -> Result<Vec<u8>, MulticaError> {
        let path = format!("/api/issues/{issue}");
        let mut response = self.member_get(&path, workspace).await?;
        // A single hidden issue is not a workspace-wide denial.
        if matches!(response.status().as_u16(), 403 | 404) {
            return Err(MulticaError::TaskNotFound);
        }
        map_status(&path, response.status())?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| MulticaError::NetworkFailed("issue read failed".into()))?
        {
            if bytes.len() + chunk.len() > MAX_ISSUE_BYTES {
                return Err(MulticaError::NetworkFailed(
                    "issue exceeds preview budget".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// `GET /api/issues/{issue_id}` —— 详情读面（成员面，单次请求不重试）。
    ///
    /// 2xx 解析裸 IssueResponse；404（不存在或不可见）→ `Ok(None)`；401 → TokenInvalid；
    /// 403 → AuthFailed；其它非 2xx / 解析失败 → NetworkFailed。
    pub(crate) async fn get_issue_detail(
        &self,
        workspace_id: &str,
        issue_id: &str,
    ) -> Result<Option<DaemonIssueDetail>, MulticaError> {
        let path = format!("/api/issues/{issue_id}");
        let resp = self.member_get(&path, workspace_id).await?;
        let status = resp.status();
        if status.is_success() {
            let bytes = response_bytes(resp, MAX_ISSUE_BYTES).await.ok_or_else(|| {
                MulticaError::NetworkFailed("issue read failed or exceeded budget".into())
            })?;
            return serde_json::from_slice::<DaemonIssueDetail>(&bytes)
                .map(Some)
                .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")));
        }
        match status.as_u16() {
            404 => Ok(None),
            401 => Err(MulticaError::TokenInvalid(format!("{path}: HTTP {status}"))),
            403 => Err(MulticaError::AuthFailed(format!("{path}: HTTP {status}"))),
            _ => Err(MulticaError::NetworkFailed(format!(
                "{path}: HTTP {status}"
            ))),
        }
    }

    /// `GET /api/issues/{issue_id}/children` —— 子缺陷列表（成员面，单次请求不重试）。
    ///
    /// 2xx 解析 `{"issues":[...]}`（缺失/null 视为空）；404 → TaskNotFound；
    /// 401 → TokenInvalid；403 → AuthFailed；其它 → NetworkFailed。
    pub(crate) async fn list_issue_children(
        &self,
        workspace_id: &str,
        issue_id: &str,
    ) -> Result<Vec<DaemonIssueChild>, MulticaError> {
        let path = format!("/api/issues/{issue_id}/children");
        let resp = self.member_get(&path, workspace_id).await?;
        let status = resp.status();
        if status.is_success() {
            let parsed = resp
                .json::<DaemonIssueChildrenResponse>()
                .await
                .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))?;
            return Ok(parsed.issues);
        }
        match status.as_u16() {
            404 => Err(MulticaError::TaskNotFound),
            401 => Err(MulticaError::TokenInvalid(format!("{path}: HTTP {status}"))),
            403 => Err(MulticaError::AuthFailed(format!("{path}: HTTP {status}"))),
            _ => Err(MulticaError::NetworkFailed(format!(
                "{path}: HTTP {status}"
            ))),
        }
    }

    /// `GET /api/attachments/{attachment_id}/download` —— 用 `self.token`（任务令牌）取回
    /// 附件正文（E2.4）。服务端 302 到重签名的下载地址，由 reqwest 跟随；跨站跳转不再带
    /// Authorization，签名在地址里。返回的 [`AttachmentDownload`] 在阻塞线程上读取。
    ///
    /// 2xx 之外按状态码映射：404（无权或不存在）→ TaskNotFound，401 → TokenInvalid，
    /// 403 → AuthFailed，其它 → NetworkFailed；传输失败 → NetworkFailed。
    pub(crate) async fn attachment_download(
        &self,
        workspace_id: &str,
        attachment_id: &str,
    ) -> Result<AttachmentDownload, MulticaError> {
        let path = format!("/api/attachments/{attachment_id}/download");
        let response = self.member_get(&path, workspace_id).await?;
        map_status(&path, response.status())?;
        Ok(AttachmentDownload::new(response))
    }

    /// `POST /api/issues` —— 创建缺陷（成员面，单次请求不重试）。
    ///
    /// 200/201：`issue.id` 非空 → Created，否则 Unknown；409：有 `issue.id` → Duplicate，
    /// 否则 Rejected；400/401/403/404/422/503 → Rejected；其它状态码与网络/发送错误 → Unknown。
    pub(crate) async fn create_issue_bug(
        &self,
        workspace_id: &str,
        body: &CreateBugBody,
    ) -> CreateBugOutcome {
        let path = "/api/issues";
        let mut req = self.http.request(Method::POST, self.url(path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        let resp = match req
            .header("X-Workspace-ID", workspace_id)
            .json(body)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(error) if error.is_builder() => return CreateBugOutcome::Rejected,
            Err(_) => return CreateBugOutcome::Unknown,
        };
        let status = resp.status();
        match status.as_u16() {
            200 | 201 => match resp.json::<DaemonIssueResponse>().await {
                Ok(parsed) => match non_empty_issue_id(parsed.issue) {
                    Some(id) => CreateBugOutcome::Created(id),
                    None => CreateBugOutcome::Unknown,
                },
                Err(_) => CreateBugOutcome::Unknown,
            },
            409 => match resp.json::<DaemonIssueResponse>().await {
                Ok(parsed) => match non_empty_issue_id(parsed.issue) {
                    Some(id) => CreateBugOutcome::Duplicate(id),
                    None => CreateBugOutcome::Rejected,
                },
                Err(_) => CreateBugOutcome::Rejected,
            },
            400 | 401 | 403 | 404 | 422 | 503 => CreateBugOutcome::Rejected,
            _ => CreateBugOutcome::Unknown,
        }
    }

    /// `POST /api/upload-file` —— 附件上传（成员面，单次请求不重试；内存字节入口，供既有调用与测试）。
    ///
    /// multipart 携带 `issue_id` 文本字段与 `file` 文件字段（不走 `task_id` 通道）；
    /// Bearer `self.token` + `X-Workspace-ID` + `X-Client-Capabilities: stable_attachment_urls`
    /// （F4 逐请求头）。200 且 `id` 非空 → Confirmed（带 `markdown_url`）；
    /// 200 空/缺失 `id`（DB 兜底）→ Rejected；200 解析失败 → Unknown；
    /// 400/401/403/404/413/422/503 → Rejected；其它状态码与网络/发送错误 → Unknown。
    pub(crate) async fn upload_attachment(
        &self,
        workspace_id: &str,
        issue_id: &str,
        filename: &str,
        bytes: Vec<u8>,
    ) -> UploadFileOutcome {
        let form = reqwest::multipart::Form::new()
            .text("issue_id", issue_id.to_owned())
            .part(
                "file",
                upload_file_part(reqwest::multipart::Part::bytes(bytes), filename),
            );
        self.send_upload_form(workspace_id, form).await
    }

    /// `POST /api/upload-file` —— 流式附件上传（单次请求不重试）。
    ///
    /// 从异步 reader 按 `length` 流式写入 multipart，不在本层整体缓冲文件；
    /// 响应与状态码映射与 [`upload_attachment`](Self::upload_attachment) 相同。
    pub(crate) async fn upload_attachment_stream<R>(
        &self,
        workspace_id: &str,
        issue_id: &str,
        filename: &str,
        length: u64,
        reader: R,
    ) -> UploadFileOutcome
    where
        R: tokio::io::AsyncRead + Send + Unpin + 'static,
    {
        let stream = tokio_util::io::ReaderStream::new(reader);
        let part = upload_file_part(
            reqwest::multipart::Part::stream_with_length(
                reqwest::Body::wrap_stream(stream),
                length,
            ),
            filename,
        );
        let form = reqwest::multipart::Form::new()
            .text("issue_id", issue_id.to_owned())
            .part("file", part);
        self.send_upload_form(workspace_id, form).await
    }

    async fn send_upload_form(
        &self,
        workspace_id: &str,
        form: reqwest::multipart::Form,
    ) -> UploadFileOutcome {
        let path = "/api/upload-file";
        let mut req = self.http.request(Method::POST, self.url(path));
        if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
            req = req.bearer_auth(t);
        }
        let resp = match req
            .header("X-Workspace-ID", workspace_id)
            // One request, one declaration: it replaces the registration capability
            // list here and must never be added to CLIENT_CAPABILITIES.
            .header("X-Client-Capabilities", STABLE_ATTACHMENT_URLS)
            .multipart(form)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(error) if error.is_builder() => return UploadFileOutcome::Rejected,
            Err(_) => return UploadFileOutcome::Unknown,
        };
        let status = resp.status();
        match status.as_u16() {
            200 => match resp.json::<UploadFileResponse>().await {
                Ok(parsed) => match parsed.id.filter(|id| !id.trim().is_empty()) {
                    Some(id) => UploadFileOutcome::Confirmed(UploadedAttachment {
                        id,
                        markdown_url: attachment_link(
                            &self.base_url,
                            parsed.markdown_url.as_deref(),
                        ),
                        download_url: attachment_link(
                            &self.base_url,
                            parsed.download_url.as_deref(),
                        ),
                    }),
                    None => UploadFileOutcome::Rejected,
                },
                Err(_) => UploadFileOutcome::Unknown,
            },
            // 413 comes from a size limit in front of the server: the whole request was refused.
            400 | 401 | 403 | 404 | 413 | 422 | 503 => UploadFileOutcome::Rejected,
            _ => UploadFileOutcome::Unknown,
        }
    }

    // ===== skill 同步：发现/导入上报 + 拉取 REST（设计 §3-§5）=====

    /// `POST /api/daemon/runtimes/{rid}/local-skills/{requestId}/result` —— 上报发现结果。
    ///
    /// 一般请求（`with_network_retry` 3 次）：上报由 spawn 出的独立任务驱动，无循环兜底，重试在 client 内
    /// 完成；3 次仍失败由调用方记日志放弃，服务端 60s running 超时终态化兜底（multica 对迟到/重复上报幂等）。
    pub async fn report_local_skill_list_result(
        &self,
        runtime_id: &str,
        request_id: &str,
        report: &LocalSkillListReport,
    ) -> Result<(), MulticaError> {
        self.with_network_retry("report_local_skill_list", || async {
            let path =
                format!("/api/daemon/runtimes/{runtime_id}/local-skills/{request_id}/result");
            self.json_send(Method::POST, &path, None, report, None)
                .await?;
            Ok(())
        })
        .await
    }

    /// `POST /api/daemon/runtimes/{rid}/local-skills/import/{requestId}/result` —— 上报导入结果。
    pub async fn report_local_skill_import_result(
        &self,
        runtime_id: &str,
        request_id: &str,
        report: &LocalSkillImportReport,
    ) -> Result<(), MulticaError> {
        self.with_network_retry("report_local_skill_import", || async {
            let path = format!(
                "/api/daemon/runtimes/{runtime_id}/local-skills/import/{request_id}/result"
            );
            self.json_send(Method::POST, &path, None, report, None)
                .await?;
            Ok(())
        })
        .await
    }

    // ===== runtime-assets（角色共享通道 B）：详情 + list/install 上报 =====

    /// `GET /api/daemon/runtimes/{rid}/assets/request/{requestId}` —— 工单详情（权威 action）。
    ///
    /// 由 spawn 出的处理任务调用（非心跳 tick 内）；404（server 内存态请求已消失/重启）按确定
    /// 错误立即返回，处理侧记日志放弃该工单（不重试——server 侧请求已不存在，重试无意义）。
    pub async fn get_runtime_assets_request(
        &self,
        runtime_id: &str,
        request_id: &str,
    ) -> Result<Result<RuntimeAssetsRequest, String>, MulticaError> {
        // HTTP/transport failures retain the normal retry lifecycle. A malformed or oversized
        // *delivered* order instead needs one failed result, never another download.
        self.with_network_retry("get_runtime_assets_request", || async {
            let path = format!("/api/daemon/runtimes/{runtime_id}/assets/request/{request_id}");
            let mut resp = self.send(Method::GET, &path, None, None).await?;
            // Allow JSON escaping (up to six bytes per content byte), plus envelope metadata.
            const WIRE_LIMIT: usize =
                6 * gold_band::skill::RUNTIME_SKILL_MAX_BUNDLE_BYTES + 1024 * 1024;
            let oversized = || Err("runtime-assets detail exceeds wire limit".to_owned());
            if resp.content_length().is_some_and(|n| n > WIRE_LIMIT as u64) {
                return Ok(oversized());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| MulticaError::NetworkFailed(format!("read {path} failed: {e}")))?
            {
                if chunk.len() > WIRE_LIMIT - bytes.len() {
                    return Ok(oversized());
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(tokio::task::spawn_blocking(move || {
                serde_json::from_slice(&bytes).map_err(|e| {
                    format!(
                        "invalid runtime-assets detail at {}:{}",
                        e.line(),
                        e.column()
                    )
                })
            })
            .await
            .unwrap_or_else(|e| Err(format!("runtime-assets detail decode failed: {e}"))))
        })
        .await
    }

    /// `POST /api/daemon/runtimes/{rid}/assets/{requestId}/result` —— list（盘点）工单上报。
    pub async fn report_runtime_assets_list_result(
        &self,
        runtime_id: &str,
        request_id: &str,
        report: &RuntimeAssetsListReport,
    ) -> Result<(), MulticaError> {
        self.with_network_retry("report_runtime_assets_list", || async {
            let path = format!("/api/daemon/runtimes/{runtime_id}/assets/{request_id}/result");
            self.json_send(Method::POST, &path, None, report, None)
                .await?;
            Ok(())
        })
        .await
    }

    /// `POST /api/daemon/runtimes/{rid}/assets/install/{requestId}/result` —— export/push-install/uninstall
    /// 上报（三动作共用端点，install 路径段为 multica 历史命名）。
    pub async fn report_runtime_assets_install_result(
        &self,
        runtime_id: &str,
        request_id: &str,
        report: &RuntimeAssetsInstallReport,
    ) -> Result<(), MulticaError> {
        let path = format!("/api/daemon/runtimes/{runtime_id}/assets/install/{request_id}/result");
        let bundled = report.status == "completed"
            && matches!(&report.payload, Some(RuntimeAssetPayload::Workflow(w)) if !w.roles.is_empty());
        let status = self.send_asset_report(&path, report, bundled).await?;
        if status == StatusCode::PAYLOAD_TOO_LARGE {
            // The gateway definitively rejected the bytes. Retry delivery only of the
            // small terminal report, even if its response is subsequently lost.
            let failure = RuntimeAssetsInstallReport {
                status: "failed",
                payload: None,
                result: None,
                error: Some("multica.workflow.export-payload-too-large".into()),
            };
            let status = self.send_asset_report(&path, &failure, true).await?;
            map_status(&path, status)?;
        }
        Ok(())
    }

    async fn send_asset_report(
        &self,
        path: &str,
        report: &RuntimeAssetsInstallReport,
        distinguish_413: bool,
    ) -> Result<StatusCode, MulticaError> {
        self.with_network_retry("report_runtime_assets_install", || async {
            let status = self
                .json_send_raw(&self.http, Method::POST, path, None, report, None)
                .await?
                .status();
            if !(distinguish_413 && status == StatusCode::PAYLOAD_TOO_LARGE) {
                map_status(path, status)?;
            }
            Ok(status)
        })
        .await
    }

    /// `GET /api/skills` —— workspace 维度远端 skill 列表（`X-Workspace-ID` 头路由，PAT 认证）。
    ///
    /// 列表只含 summary（无 content），正文/文件在拉取落库时按需 GET 详情，避免列表 N+1 预取。
    pub async fn list_remote_skills(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<RemoteSkillSummary>, MulticaError> {
        self.with_network_retry("list_remote_skills", || async {
            let resp = self
                .send(Method::GET, "/api/skills", Some(workspace_id), None)
                .await?;
            resp.json::<Vec<RemoteSkillSummary>>()
                .await
                .map_err(|e| MulticaError::NetworkFailed(format!("decode /api/skills failed: {e}")))
        })
        .await
    }

    /// `GET /api/skills/{id}` —— 单个远端 skill 详情（含 content）。
    pub async fn get_remote_skill(
        &self,
        workspace_id: &str,
        skill_id: &str,
    ) -> Result<RemoteSkillDetail, MulticaError> {
        self.with_network_retry("get_remote_skill", || async {
            let path = format!("/api/skills/{skill_id}");
            let resp = self
                .send(Method::GET, &path, Some(workspace_id), None)
                .await?;
            resp.json::<RemoteSkillDetail>()
                .await
                .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))
        })
        .await
    }

    /// `GET /api/skills/{id}/files` —— 远端 skill 支撑文件（含正文；多文件拉取消费）。
    ///
    /// 端点默认 `includeContent=true`（multica 答复调整 2，`skill.go:2430` + `resolveSkillInclude`），
    /// 返回全部支撑文件正文；根 SKILL.md 不在列表中（见 [`RemoteSkillFile`] 注释）。落库前由
    /// `gold_band::skill::validate_skill_bundle_entries` 复核尺寸/路径契约，超限整项 failed。
    pub async fn get_remote_skill_files(
        &self,
        workspace_id: &str,
        skill_id: &str,
    ) -> Result<Vec<RemoteSkillFile>, MulticaError> {
        self.with_network_retry("get_remote_skill_files", || async {
            let path = format!("/api/skills/{skill_id}/files");
            let resp = self
                .send(Method::GET, &path, Some(workspace_id), None)
                .await?;
            let parsed = resp
                .json::<SkillFilesResponse>()
                .await
                .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))?;
            Ok(match parsed {
                SkillFilesResponse::Wrapped { files } => files,
                SkillFilesResponse::Bare(v) => v,
            })
        })
        .await
    }

    /// `POST /api/daemon/tasks/{tid}/fail` —— 失败终态（接入方案 C7）。
    /// 仅网络错误退避重试；每次发送和等待前确认仍有上报权。失去归属返回 None，不是确认成功。
    pub async fn fail_task(
        &self,
        task_id: &str,
        error: &str,
        failure_reason: &str,
        is_current: impl Fn() -> bool,
    ) -> Option<Result<(), MulticaError>> {
        let path = format!("/api/daemon/tasks/{task_id}/fail");
        let body = FailRequest {
            error: error.to_string(),
            failure_reason: failure_reason.to_string(),
        };
        let mut delays = TERMINAL_RETRY_SCHEDULE_SECS.iter();
        while is_current() {
            match self.post_json::<_, serde_json::Value>(&path, &body).await {
                Err(err @ MulticaError::NetworkFailed(_)) => {
                    let Some(&delay) = delays.next() else {
                        return Some(Err(err));
                    };
                    if !is_current() {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                }
                result => return Some(result.map(|_| ())),
            }
        }
        None
    }

    // ===== 执行记录（transcript）实时上报 =====

    /// `POST /api/daemon/tasks/{tid}/report`：PAT、无工作区头。消息追加无幂等键，任何批次都不重放。
    pub(crate) async fn post_task_report(
        &self,
        task_id: &str,
        runtime_id: &str,
        report: TaskReport<'_>,
    ) -> Result<(), MulticaError> {
        #[derive(Deserialize)]
        struct ReportResponse {
            status: String,
            supported_reports: Vec<String>,
        }

        if !daemon_id_segment(task_id) || !report.is_valid(runtime_id) {
            return Err(MulticaError::InvalidTaskReport);
        }
        let path = format!("/api/daemon/tasks/{task_id}/report");
        let response = self
            .json_send_raw(
                shared_report_http(),
                Method::POST,
                &path,
                None,
                &report.body(runtime_id),
                Some(Duration::from_secs(TRANSCRIPT_REQUEST_TIMEOUT_SECS)),
            )
            .await?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::CONFLICT => return Err(MulticaError::TaskNotReportable),
            StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE => {
                return Err(MulticaError::InvalidTaskReport);
            }
            status => return Err(http_status_error(&path, status)),
        }

        // 未知顶层字段可能被忽略。能力列表不是写入回执，但必须覆盖本批实际发送的类型。
        let ack = response_bytes(response, 8 * 1024)
            .await
            .and_then(|bytes| serde_json::from_slice::<ReportResponse>(&bytes).ok())
            .filter(|ack| ack.status == "ok")
            .ok_or_else(|| MulticaError::NetworkFailed("invalid task report response".into()))?;
        let supports = |field: &str| ack.supported_reports.iter().any(|name| name == field);
        if (!report.messages.is_empty() && !supports("messages"))
            || (!report.usage.is_empty() && !supports("usage"))
            || (!report.git_repositories.is_empty() && !supports("git_repositories"))
        {
            return Err(MulticaError::UnsupportedTaskReport);
        }
        Ok(())
    }

    /// `POST /api/daemon/tasks/{tid}/session` —— PinTaskSession（接入方案 C8）。
    ///
    /// 写 task 行的 session_id/work_dir（断点续跑依据；执行期 ACP 建立会话后调用）。
    /// 非终态，走一般网络重试（3 次）。每次发送前验证代次，失去归属返回 None。
    pub async fn pin_task_session(
        &self,
        task_id: &str,
        session_id: &str,
        work_dir: Option<&str>,
        is_current: impl Fn() -> bool,
    ) -> Option<Result<(), MulticaError>> {
        let path = format!("/api/daemon/tasks/{task_id}/session");
        let body = PinTaskSessionRequest {
            session_id: session_id.to_string(),
            work_dir: work_dir.map(String::from),
        };
        self.with_network_retry("pin_session", || async {
            if !is_current() {
                return Ok(None);
            }
            let _: serde_json::Value = self.post_json(&path, &body).await?;
            Ok(Some(()))
        })
        .await
        .transpose()
    }

    /// 浏览器登录（复刻 `cmd_auth.go:240-358`）：
    ///
    /// 1. 起 IPv4 本地 listener（`127.0.0.1:0`）
    /// 2. open browser → `<app_url>/login?cli_callback=<local>&cli_state=<state>`
    /// 3. 收回调 `?token=<JWT>&state=<state>`（校验 CSRF state）
    /// 4. JWT → `POST /api/tokens` → PAT
    /// 5. PAT → `GET /api/me` 验证
    ///
    /// 返回 `(PAT, UserInfo)`。PAT 永不回显，由调用方落盘（仅暴露 `pat_set`）。
    pub async fn browser_login(
        base_url: &str,
        app_url: &str,
        client_name: &str,
        expires_in_days: u32,
    ) -> Result<(String, UserInfo), MulticaError> {
        // 1. IPv4 listener（cmd_auth.go:246 用 tcp4 避免 IPv6-only 不可达）
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| {
                MulticaError::NetworkFailed(format!("bind local callback listener failed: {e}"))
            })?;
        let port = listener
            .local_addr()
            .map_err(|e| MulticaError::NetworkFailed(format!("local listener addr failed: {e}")))?
            .port();
        let callback_url = format!("http://127.0.0.1:{port}/callback");
        // multica Web 根：登录成功后 302 回此处（登录链路已设 session cookie，见 parse_callback_request）。
        let app_root = app_url.trim_end_matches('/').to_string();

        // 2. CSRF state（cmd_auth.go:256-260，16 字节 hex）
        let state = generate_state();

        // 3. 构造 loginURL（cmd_auth.go:262）并开浏览器（cmd_auth.go:295）
        let mut login_url = url::Url::parse(app_url).map_err(|_| MulticaError::NotConfigured)?; // app_url 无效视为未配置
        login_url.set_path("/login");
        {
            let mut q = login_url.query_pairs_mut();
            q.append_pair("cli_callback", &callback_url);
            q.append_pair("cli_state", &state);
        }
        let login_url = login_url.to_string();
        if let Err(e) = open::that(&login_url) {
            tracing::warn!("multica browser_login: open browser failed: {e}");
            // 不阻断——前端可向用户展示 login_url 手动打开（M5 处理）
        }

        // 4. 等待回调（5 分钟超时，cmd_auth.go:300-308）
        let expected_state = state.clone();
        let jwt = tokio::time::timeout(Duration::from_secs(300), async {
            loop {
                let (stream, _) = listener.accept().await.map_err(|e| {
                    MulticaError::NetworkFailed(format!("accept callback failed: {e}"))
                })?;
                if let Some((token, returned_state)) =
                    parse_callback_request(stream, &app_root).await
                {
                    if returned_state != expected_state {
                        // CSRF 不匹配，忽略并继续等（cmd_auth.go:276 返回 400 但 loop）
                        continue;
                    }
                    return Ok(token);
                }
            }
        })
        .await
        .map_err(|_| {
            MulticaError::NetworkFailed("timed out waiting for authentication".into())
        })??;

        // 5. JWT → PAT
        let login_client = MulticaClient::new(base_url, None)?;
        let pat = login_client
            .create_token(&jwt, client_name, expires_in_days)
            .await?;

        // 6. PAT → verify
        let pat_client = MulticaClient::new(base_url, Some(pat.clone()))?;
        let me = pat_client.verify_pat().await?;

        Ok((pat, me))
    }
}

/// 按状态码映射 multica 错误（开发设计第 5 章码表）。
///
/// 401 与 403 分流（M5-dg）：401 = PAT 本身失效（过期/吊销）→ [`MulticaError::TokenInvalid`]
/// （重登录可恢复）；403 = 权限不足 → `AuthFailed`（重登录无济于事）。
fn map_status(path: &str, status: StatusCode) -> Result<(), MulticaError> {
    if status.is_success() {
        return Ok(());
    }
    Err(http_status_error(path, status))
}

fn http_status_error(path: &str, status: StatusCode) -> MulticaError {
    match status.as_u16() {
        401 => MulticaError::TokenInvalid(format!("{path}: HTTP {status}")),
        403 => MulticaError::AuthFailed(format!("{path}: HTTP {status}")),
        404 => MulticaError::TaskNotFound,
        409 => MulticaError::ClaimConflict,
        _ => MulticaError::NetworkFailed(format!("{path}: HTTP {status}")),
    }
}

/// B1 看板状态码映射：404 按契约表示无权限/不可见（非任务不存在）。
fn map_daemon_task_board_status(path: &str, status: StatusCode) -> Result<(), MulticaError> {
    if status.is_success() {
        return Ok(());
    }
    Err(match status.as_u16() {
        401 => MulticaError::TokenInvalid(format!("{path}: HTTP {status}")),
        403 | 404 => MulticaError::AuthFailed(format!("{path}: HTTP {status}")),
        _ => MulticaError::NetworkFailed(format!("{path}: HTTP {status}")),
    })
}

/// 单条预览状态码映射：403 权限不足、404 任务不可见/状态离场、409 等其它非 2xx 走网络失败。
fn map_daemon_preview_status(path: &str, status: StatusCode) -> Result<(), MulticaError> {
    if status.is_success() {
        return Ok(());
    }
    Err(match status.as_u16() {
        401 => MulticaError::TokenInvalid(format!("{path}: HTTP {status}")),
        403 => MulticaError::AuthFailed(format!("{path}: HTTP {status}")),
        404 => MulticaError::TaskNotFound,
        _ => MulticaError::NetworkFailed(format!("{path}: HTTP {status}")),
    })
}

/// B2 发布计划状态码映射：401 令牌失效、403 权限不足、404 项目不存在（TaskNotFound）。
fn map_daemon_options_status(path: &str, status: StatusCode) -> Result<(), MulticaError> {
    if status.is_success() {
        return Ok(());
    }
    Err(match status.as_u16() {
        401 => MulticaError::TokenInvalid(format!("{path}: HTTP {status}")),
        403 => MulticaError::AuthFailed(format!("{path}: HTTP {status}")),
        404 => MulticaError::TaskNotFound,
        _ => MulticaError::NetworkFailed(format!("{path}: HTTP {status}")),
    })
}

/// 写请求状态码映射：2xx → Accepted；明确拒绝（400/401/403/404/409/422/503）→ Rejected；
/// 其它状态码（含其它 4xx 如 408/429 与 5xx）→ Unknown（结果不明，需查证而非自动重放）。
fn write_outcome_from_status(status: StatusCode) -> DaemonWriteOutcome {
    if status.is_success() {
        return DaemonWriteOutcome::Accepted;
    }
    match status.as_u16() {
        400 | 401 | 403 | 404 | 409 | 422 | 503 => DaemonWriteOutcome::Rejected,
        _ => DaemonWriteOutcome::Unknown,
    }
}

/// 读取响应体，最多 `limit` 字节：缺失（空体）、超限或读取中断都是 `None`。
async fn response_bytes(response: Response, limit: usize) -> Option<Vec<u8>> {
    let mut response = response;
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if chunk.len() > limit - bytes.len() {
                    return None;
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            // A read that stopped halfway is no body to act on.
            Err(_) => return None,
        }
    }
    (!bytes.is_empty()).then_some(bytes)
}

/// 结论入口 409 的两种已知成因没有机器可读码，只能依据服务端返回的
/// `error` 文本区分；契约不承诺文案冻结，未命中的 409 保守按不可重试拒绝。
const LOCK_TIMEOUT_ERROR_MARKERS: &[&str] = &["另一个操作正在处理", "另一個操作正在處理"];
const ANCHOR_MISMATCH_ERROR_MARKERS: &[&str] = &["任务已变更", "任務已變更"];

fn conflict_outcome_from_message(message: Option<&str>) -> DaemonWriteOutcome {
    let Some(message) = message else {
        return DaemonWriteOutcome::Rejected;
    };
    if LOCK_TIMEOUT_ERROR_MARKERS
        .iter()
        .any(|marker| message.contains(marker))
    {
        return DaemonWriteOutcome::LockTimeout;
    }
    if ANCHOR_MISMATCH_ERROR_MARKERS
        .iter()
        .any(|marker| message.contains(marker))
    {
        return DaemonWriteOutcome::AnchorMismatch;
    }
    DaemonWriteOutcome::Rejected
}

/// 从裸数组或对象包装键中提取数组（`keys` 按优先级尝试）。
fn extract_daemon_array<'a>(
    value: &'a serde_json::Value,
    keys: &[&str],
) -> Option<&'a Vec<serde_json::Value>> {
    if let Some(items) = value.as_array() {
        return Some(items);
    }
    keys.iter()
        .find_map(|key| value.get(*key).and_then(serde_json::Value::as_array))
}

/// 解析 B2 发布计划行：id 接受非空字符串或整数并保真转字符串；非法 id 明确失败。
fn parse_daemon_release_plan(
    value: &serde_json::Value,
    path: &str,
) -> Result<DaemonReleasePlan, MulticaError> {
    let id = match value.get("id") {
        Some(serde_json::Value::String(id)) if !id.trim().is_empty() => id.clone(),
        Some(serde_json::Value::Number(n)) if n.is_i64() || n.is_u64() => n.to_string(),
        _ => {
            return Err(MulticaError::NetworkFailed(format!(
                "decode {path} item failed: invalid release plan id"
            )));
        }
    };
    Ok(DaemonReleasePlan {
        id,
        name: value
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        title: value
            .get("title")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
    })
}

/// 从 `{"issue": ...}` 响应中提取可用 issue id（缺失/空白视为不可识别）。
fn non_empty_issue_id(issue: Option<DaemonIssueDetail>) -> Option<String> {
    issue
        .and_then(|detail| detail.id)
        .filter(|id| !id.trim().is_empty())
}

/// 附件响应里的链接（F4）：绝对 http(s) 地址可以使用；服务端未配置公开地址时给出
/// 以 `/` 开头的站内路径，按本服务地址补全。其它 scheme、协议相对地址、空值或
/// 无法解析的值都按 `None`。保存解析后的地址，原始字符串里的换行等字符不会带出去。
fn attachment_link(base_url: &str, raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    let absolute = if raw.starts_with('/') && !raw.starts_with("//") {
        format!("{}{}", base_url.trim_end_matches('/'), raw)
    } else {
        raw.to_owned()
    };
    let url = url::Url::parse(&absolute).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

/// 生成 CSRF state（16 字节随机 → 32 hex，等价 cmd_auth.go:256-260）。
fn generate_state() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// 从 TCP 流解析 `GET /callback?token=<jwt>&state=<state>`。
///
/// 回写成功 HTML（cmd_auth.go:280-281）。返回 `(token, state)`；非 callback/缺参返回 None。
async fn parse_callback_request(
    stream: tokio::net::TcpStream,
    app_root: &str,
) -> Option<(String, String)> {
    let mut buf = [0u8; 4096];
    let mut stream = stream;
    let n = stream.read(&mut buf).await.ok()?;
    let request = std::str::from_utf8(&buf[..n]).ok()?;
    let request_line = request.lines().next()?;
    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 || !parts[0].eq_ignore_ascii_case("GET") {
        let _ = stream
            .write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await;
        return None;
    }
    let raw_path = parts[1];
    let query = raw_path.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut token = None;
    let mut state = None;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "token" => token = Some(percent_decode(v)),
                "state" => state = Some(percent_decode(v)),
                _ => {}
            }
        }
    }
    // 登录成功：302 回 multica Web 根。multica-webank CLI 登录链路在 redirectToCliCallback
    // 之前已 onTokenObtained() 设置浏览器 session cookie（login-page.tsx:198-205），故用户 landed
    // 在 multica 已登录界面；码灵后台用捕获的 JWT 换 PAT。不再回写「登录成功」中间 HTML。
    let resp = callback_redirect_response(app_root);
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
    match (token, state) {
        (Some(t), Some(s)) if !t.is_empty() => Some((t, s)),
        _ => None,
    }
}

/// 构造登录 callback 的 302 响应：把浏览器导回 multica Web 根。
///
/// `app_root` 为 multica Web 前端根地址（可信配置来源，非 callback 入参——无开放重定向风险）；
/// 不附带任何 query，捕获到的 JWT 仅用于码灵后台换 PAT，不外泄给 multica Web。
fn callback_redirect_response(app_root: &str) -> String {
    let location = format!("{}/", app_root.trim_end_matches('/'));
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        location
    )
}

/// 简单 percent-decode（处理 `%XX` 与 `+`）。
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_val(bytes[i + 1]);
                let lo = hex_val(bytes[i + 2]);
                match (hi, lo) {
                    (Some(h), Some(l)) => {
                        out.push(h * 16 + l);
                        i += 3;
                    }
                    _ => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 测试用 client：`no_proxy` 防 Windows 系统代理劫持本地 HTTP fixture。
#[cfg(test)]
pub(super) fn test_client(base_url: String) -> MulticaClient {
    let mut client = MulticaClient::new(base_url, Some("pat-test".into())).unwrap();
    client.http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    client
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::multica::transcript::model::{
        MAX_BATCH_MESSAGES, MAX_GIT_REPOSITORIES, MAX_REPORT_BYTES, MAX_USAGE_ROWS, TYPE_TEXT,
        TranscriptMessage, UsageRow,
    };
    use gold_band::dsl::WorkflowDsl;
    use gold_band::git::GitReportRepository;
    use serde_json::json;

    #[test]
    fn callback_redirect_response_is_302_to_app_root_without_query() {
        // 登录成功 callback 应 302 回 multica Web 根（非「登录成功」HTML），且不携带 token。
        let resp = callback_redirect_response("http://localhost:3000");
        assert!(resp.starts_with("HTTP/1.1 302 Found\r\n"), "应为 302 Found");
        assert!(
            resp.contains("Location: http://localhost:3000/\r\n"),
            "Location 指向 multica Web 根，末尾单斜杠"
        );
        // 尾斜杠归一：app_root 末尾无论有无 '/' 都产出同一 Location。
        let resp_trailing = callback_redirect_response("http://localhost:3000/");
        assert!(resp_trailing.contains("Location: http://localhost:3000/\r\n"));
        // 不外泄 JWT：响应不含 token query。
        assert!(!resp.contains("token="));
    }

    #[test]
    fn map_status_translates_http_codes_to_multica_errors() {
        assert!(map_status("/x", StatusCode::OK).is_ok());
        assert!(map_status("/x", StatusCode::NO_CONTENT).is_ok());
        // M5-dg：401 与 403 分流——401 = PAT 失效（重登录可恢复），403 = 权限不足。
        assert!(matches!(
            map_status("/x", StatusCode::UNAUTHORIZED),
            Err(MulticaError::TokenInvalid(_))
        ));
        assert!(matches!(
            map_status("/x", StatusCode::FORBIDDEN),
            Err(MulticaError::AuthFailed(_))
        ));
        assert!(matches!(
            map_status("/x", StatusCode::NOT_FOUND),
            Err(MulticaError::TaskNotFound)
        ));
        assert!(matches!(
            map_status("/x", StatusCode::CONFLICT),
            Err(MulticaError::ClaimConflict)
        ));
        assert!(matches!(
            map_status("/x", StatusCode::INTERNAL_SERVER_ERROR),
            Err(MulticaError::NetworkFailed(_))
        ));
    }

    #[test]
    fn workspaces_response_accepts_wrapped_and_bare() {
        let wrapped: WorkspacesResponse =
            serde_json::from_str(r#"{"workspaces":[{"id":"w1","name":"Acme"}]}"#).unwrap();
        assert!(matches!(wrapped, WorkspacesResponse::Wrapped { .. }));

        let bare: WorkspacesResponse =
            serde_json::from_str(r#"[{"id":"w1","name":"Acme"}]"#).unwrap();
        assert!(matches!(bare, WorkspacesResponse::Bare(v) if v.len() == 1));
    }

    #[test]
    fn percent_decode_handles_query_encoding() {
        assert_eq!(percent_decode("abc"), "abc");
        assert_eq!(percent_decode("a+b"), "a b");
        assert_eq!(percent_decode("a%2Bb"), "a+b");
        assert_eq!(percent_decode("%E4%B8%AD"), "中");
    }

    #[test]
    fn terminal_retry_schedule_is_monotonic_exponential() {
        // 锁定 multica postJSONWithRetry 的退避节奏（开发设计 5.x 终态上报）。
        assert_eq!(TERMINAL_RETRY_SCHEDULE_SECS, &[4, 8, 16, 32, 64]);
        for w in TERMINAL_RETRY_SCHEDULE_SECS.windows(2) {
            assert!(w[1] > w[0], "退避序列应单调递增");
        }
    }

    #[test]
    fn create_token_request_serializes_multica_body_keys() {
        let body = CreateTokenRequest {
            name: "Maling (host)".into(),
            expires_in_days: 90,
        };
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["name"], "Maling (host)");
        assert_eq!(json["expires_in_days"], 90);
    }

    #[test]
    fn register_request_serializes_multica_body_keys() {
        // 锁定 POST /api/daemon/register body 契约（开发设计 2.2.7 / 4.2）。
        let req = RegisterRequest {
            workspace_id: "ws-1".into(),
            daemon_id: "d-abc".into(),
            device_name: "maling-host".into(),
            cli_version: "0.1.0".into(),
            runtimes: vec![RuntimeSpec {
                // name = 客户端展示名（channel app_name，默认 "Gold Band"），≠ type(=provider 路由键)。
                name: "Gold Band".into(),
                runtime_type: "claude-acp".into(),
                version: "0.1.0".into(),
                status: "ready".into(),
            }],
        };
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["workspace_id"], "ws-1");
        assert_eq!(json["daemon_id"], "d-abc");
        assert_eq!(json["device_name"], "maling-host");
        assert_eq!(json["cli_version"], "0.1.0");
        // name 是展示名（独立序列化键），type 是 provider（服务端 runtime 行键的一部分）——二者分离。
        assert_eq!(json["runtimes"][0]["name"], "Gold Band");
        assert_eq!(json["runtimes"][0]["type"], "claude-acp");
        assert_eq!(json["runtimes"][0]["status"], "ready");
        // The register body has no capability field: the server ignores one.
        assert_eq!(
            json["runtimes"][0]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            ["name", "type", "version", "status"]
        );
    }

    #[test]
    fn register_response_extracts_runtime_id_from_runtimes() {
        // 心跳和资源同步使用服务端返回的 runtime_id。
        let resp: RegisterResponse =
            serde_json::from_str(r#"{"runtimes":[{"id":"rt-xyz"}]}"#).unwrap();
        assert_eq!(resp.runtimes.len(), 1);
        assert_eq!(resp.runtimes[0].id, "rt-xyz");
        assert!(resp.runtimes[0].enabled_capabilities.is_empty());
    }

    #[test]
    fn register_response_parses_enabled_capabilities_with_missing_or_null_as_empty() {
        // A1：注册响应 enabled_capabilities 回显服务端已启用的能力交集；字段缺省或 null
        // （旧服务端/未声明）读作空 —— 未生效。
        let resp: RegisterResponse = serde_json::from_str(
            r#"{"runtimes":[
                {"id":"rt-1","enabled_capabilities":["runtime-task-delivery-v1","other-cap"]},
                {"id":"rt-2","enabled_capabilities":null},
                {"id":"rt-3"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(resp.runtimes.len(), 3);
        assert_eq!(
            resp.runtimes[0].enabled_capabilities,
            vec![
                "runtime-task-delivery-v1".to_string(),
                "other-cap".to_string()
            ]
        );
        assert!(resp.runtimes[1].enabled_capabilities.is_empty());
        assert!(resp.runtimes[2].enabled_capabilities.is_empty());
    }

    #[test]
    fn heartbeat_body_carries_runtime_id_and_batch_flag() {
        // 锁定心跳 body 形状（开发设计 2.6：{runtime_id, supports_batch_import:true}）。
        let body = serde_json::json!({
            "runtime_id": "rt-xyz",
            "supports_batch_import": true,
        });
        assert_eq!(body["runtime_id"], "rt-xyz");
        assert_eq!(body["supports_batch_import"], true);
    }

    #[test]
    fn fail_request_serializes_error_and_failure_reason() {
        // 接入方案 C7：fail body {error, failure_reason}，如实传 reason 供 server auto-retry 决策。
        let body = serde_json::to_value(FailRequest {
            error: "agent exited 1".into(),
            failure_reason: "agent_error".into(),
        })
        .unwrap();
        assert_eq!(body["error"], "agent exited 1");
        assert_eq!(body["failure_reason"], "agent_error");
    }

    #[test]
    fn pin_task_session_request_omits_work_dir_when_none() {
        // 接入方案 C8：PinTaskSession body {session_id, work_dir?}（work_dir 缺失不序列化）。
        let no_dir = serde_json::to_value(PinTaskSessionRequest {
            session_id: "sess-9".into(),
            work_dir: None,
        })
        .unwrap();
        assert_eq!(no_dir, serde_json::json!({"session_id": "sess-9"}));

        let with_dir = serde_json::to_value(PinTaskSessionRequest {
            session_id: "sess-9".into(),
            work_dir: Some("/repo".into()),
        })
        .unwrap();
        assert_eq!(with_dir["work_dir"], "/repo");
    }

    #[test]
    fn terminal_retry_attempts_count_matches_schedule_plus_one() {
        // 锁定终态重试次数 = schedule.len() + 1（初始尝试 + 每个退避一次重试 = 6，开发设计第 5 章）。
        assert_eq!(TERMINAL_RETRY_SCHEDULE_SECS.len() + 1, 6);
    }

    /// 裸 TCP mock（`metrics/heartbeat.rs` 同款先例）：按序逐连接返回固定 (status, body)，
    /// `Connection: close` 强制每请求新连接；记录收到的请求原文（headers + body）供断言。
    pub(crate) fn mock_http_responses(
        responses: Vec<(u16, impl AsRef<str> + Send + 'static)>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        mock_http_with_lengths(responses.into_iter().map(|(s, b)| (s, b, None)).collect())
    }

    pub(crate) fn mock_http_with_lengths(
        responses: Vec<(u16, impl AsRef<str> + Send + 'static, Option<usize>)>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut requests = Vec::new();
            for (status, body, length) in responses {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            if std::time::Instant::now() >= deadline {
                                panic!("mock multica server did not receive all requests");
                            }
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        Err(error) => panic!("mock multica server failed: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let mut raw = Vec::new();
                let mut buffer = [0_u8; 8192];
                // 读满 headers + Content-Length 字节（JSON body 可能晚于 headers 到达）。
                loop {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&raw[..pos]).to_string();
                        let content_length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if raw.len() >= pos + 4 + content_length {
                            break;
                        }
                    }
                    match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(n) => raw.extend_from_slice(&buffer[..n]),
                        Err(_) => break,
                    }
                }
                requests.push(String::from_utf8_lossy(&raw).to_string());
                if status == 0 {
                    continue; // Request consumed; connection lost before the status line.
                }
                let location = if (300..400).contains(&status) {
                    "Location: /unexpected-redirect\r\n"
                } else {
                    ""
                };
                let body = body.as_ref();
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    404 => "Not Found",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    length.unwrap_or(body.len())
                );
                stream.write_all(response.as_bytes()).unwrap();
            }
            requests
        });
        (format!("http://{address}"), handle)
    }

    #[tokio::test]
    async fn session_and_technical_failure_use_only_the_named_task() {
        let (base, server) = mock_http_responses(vec![(200, "{}"), (409, "{}")]);
        let client = test_client(base);
        assert!(
            client
                .pin_task_session("t-old", "s-old", None, || false)
                .await
                .is_none()
        );
        assert!(matches!(
            client.pin_task_session("t-1", "s-1", None, || true).await,
            Some(Ok(()))
        ));
        assert!(matches!(
            client
                .fail_task("t-1", "exit 1", "agent_error", || true)
                .await,
            Some(Err(MulticaError::ClaimConflict))
        ));
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("POST /api/daemon/tasks/t-1/session "));
        assert!(requests[1].starts_with("POST /api/daemon/tasks/t-1/fail "));
        let body = |request: &str| {
            serde_json::from_str::<serde_json::Value>(request.split_once("\r\n\r\n").unwrap().1)
                .unwrap()
        };
        assert_eq!(body(&requests[0]), json!({"session_id":"s-1"}));
        assert_eq!(
            body(&requests[1]),
            json!({"error":"exit 1", "failure_reason":"agent_error"})
        );
    }

    const REPORT_OK: &str =
        r#"{"status":"ok","supported_reports":["messages","usage","git_repositories","future"]}"#;

    fn report_repo() -> GitReportRepository {
        GitReportRepository {
            repository: "https://git.example.invalid/team/app.git".into(),
            branch: Some("feature/tests".into()),
            commit_sha: Some("aB".repeat(20)),
        }
    }

    #[tokio::test]
    async fn post_task_report_never_replays_messages_on_redirect() {
        for status in [307, 308] {
            let (base, server) = mock_http_responses(vec![(status, "{}"), (200, REPORT_OK)]);
            let client = MulticaClient::new(&base, Some("pat-test".into())).unwrap();
            let mut message = TranscriptMessage::user("hello".into());
            message.seq = 1;
            let report = TaskReport {
                messages: &[message],
                ..Default::default()
            };
            let result = client.post_task_report("t", "r", report).await;
            // 正常情况下由探针消费第二个响应；若 POST 被重放，则可直接断言第二条请求的路径。
            let probe = client.http.get(format!("{base}/probe")).send().await;
            let requests = server.join().unwrap();
            assert!(requests[0].starts_with("POST /api/daemon/tasks/t/report "));
            assert!(
                requests[1].starts_with("GET /probe "),
                "HTTP {status}: unexpected replay: {:?}",
                requests[1].lines().next()
            );
            assert_eq!(probe.unwrap().status(), StatusCode::OK);
            assert!(result.is_err(), "HTTP {status} is not an acknowledgement");
        }
    }

    #[tokio::test]
    async fn post_task_report_combines_daemon_data_and_omits_empty_arrays() {
        let (base, server) = mock_http_responses(vec![
            (200, REPORT_OK),
            (200, r#"{"status":"ok","supported_reports":["usage"]}"#),
            (200, r#"{"status":"ok","supported_reports":[]}"#),
        ]);
        let client = test_client(base);
        let mut first = TranscriptMessage::body(TYPE_TEXT, "你好\n".into());
        first.seq = 1;
        let mut second = TranscriptMessage::tool_use("Bash".into(), json!({"command":"ls"}));
        second.seq = 3;
        let usage = [UsageRow {
            provider: "demo".into(),
            model: "demo-model".into(),
            input_tokens: 30,
            output_tokens: 12,
            cache_read_tokens: 4,
            cache_write_tokens: 2,
            cost_usd_ticks: 0,
        }];
        let runtime = "运行时\"1";
        let report = TaskReport {
            messages: &[first, second],
            usage: &usage,
            git_repositories: &[report_repo()],
        };
        let expected_len = report.body_len(runtime);
        client
            .post_task_report("t-1", runtime, report)
            .await
            .unwrap();
        client
            .post_task_report(
                "t-1",
                runtime,
                TaskReport {
                    usage: &usage,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        client
            .post_task_report("t-1", runtime, TaskReport::default())
            .await
            .unwrap();
        let requests = server.join().unwrap();
        let bodies: Vec<serde_json::Value> = requests
            .iter()
            .map(|request| {
                let (headers, body) = request.split_once("\r\n\r\n").unwrap();
                assert!(headers.starts_with("POST /api/daemon/tasks/t-1/report "));
                let headers = headers.to_ascii_lowercase();
                assert!(headers.contains("authorization: bearer pat-test"));
                assert!(!headers.contains("x-workspace-id"));
                serde_json::from_str(body).unwrap()
            })
            .collect();
        assert_eq!(
            requests[0].split_once("\r\n\r\n").unwrap().1.len(),
            expected_len
        );
        let expected_usage = json!([{
            "provider":"demo", "model":"demo-model", "input_tokens":30, "output_tokens":12,
            "cache_read_tokens":4, "cache_write_tokens":2, "cost_usd_ticks":0
        }]);
        assert_eq!(
            bodies[0],
            json!({
                "runtime_id":runtime,
                "messages":[
                    {"seq":1,"type":"text","content":"你好\n"},
                    {"seq":3,"type":"tool_use","tool":"Bash","input":{"command":"ls"}}
                ],
                "usage":expected_usage,
                "git_repositories":[{
                    "repository":"https://git.example.invalid/team/app.git",
                    "branch":"feature/tests", "commit_sha":"aB".repeat(20)
                }]
            })
        );
        assert_eq!(
            bodies[1],
            json!({"runtime_id":runtime,"usage":expected_usage})
        );
        assert_eq!(bodies[2], json!({"runtime_id":runtime}));
    }

    #[tokio::test]
    async fn post_task_report_requires_support_for_every_requested_kind_without_replay() {
        let (base, server) = mock_http_responses(vec![
            (
                200,
                r#"{"status":"ok","supported_reports":["usage","git_repositories"]}"#,
            ),
            (
                200,
                r#"{"status":"ok","supported_reports":["messages","git_repositories"]}"#,
            ),
            (
                200,
                r#"{"status":"ok","supported_reports":["messages","usage"]}"#,
            ),
            (200, r#"{"status":"ok"}"#),
            (200, r#"{"status":"private","supported_reports":[]}"#),
            (
                200,
                r#"{"status":"ok","supported_reports":[{"private":1}]}"#,
            ),
            (200, REPORT_OK),
        ]);
        let client = test_client(base);
        for index in 0..6 {
            let report = TaskReport {
                messages: &[TranscriptMessage::user("secret input".into())],
                usage: &[UsageRow::default()],
                git_repositories: &[report_repo()],
            };
            let error = client.post_task_report("t", "r", report).await.unwrap_err();
            assert_eq!(
                matches!(error, MulticaError::UnsupportedTaskReport),
                index < 3
            );
            assert!(!error.stops_reporting());
            assert!(!format!("{error:?}").contains("private"));
            assert!(!format!("{error:?}").contains("secret input"));
        }
        client
            .post_task_report("next", "r", TaskReport::default())
            .await
            .unwrap();
        assert!(server.join().unwrap()[6].starts_with("POST /api/daemon/tasks/next/report "));
    }

    #[tokio::test]
    async fn post_task_report_stops_only_for_lost_authority_and_never_leaks_error_bodies() {
        let cases = [
            (401, "multica.token-invalid"),
            (403, "multica.auth-failed"),
            (404, "multica.task-not-found"),
            (409, "multica.task-not-reportable"),
            (400, "multica.invalid-task-report"),
            (413, "multica.invalid-task-report"),
            (500, "multica.network-failed"),
            (429, "multica.network-failed"),
        ];
        let (base, server) = mock_http_responses(
            cases
                .iter()
                .map(|(status, _)| (*status, r#"{"error":"private"}"#))
                .collect(),
        );
        let client = test_client(base);
        for (status, code) in cases {
            let error = client
                .post_task_report("t", "r", TaskReport::default())
                .await
                .unwrap_err();
            assert_eq!(error.code(), code);
            assert_eq!(
                error.stops_reporting(),
                matches!(status, 401 | 403 | 404 | 409)
            );
            assert!(!format!("{error:?}").contains("private"));
        }
        assert_eq!(server.join().unwrap().len(), cases.len());
    }

    #[tokio::test]
    async fn post_task_report_rejects_invalid_batches_before_sending_and_accepts_limit() {
        let (base, server) = mock_http_responses(vec![(200, REPORT_OK)]);
        let client = test_client(base);
        let messages = vec![TranscriptMessage::user("x".into()); MAX_BATCH_MESSAGES + 1];
        let usage = vec![UsageRow::default(); MAX_USAGE_ROWS + 1];
        let repos: Vec<_> = (0..=MAX_GIT_REPOSITORIES).map(|_| report_repo()).collect();
        let at_limit = TaskReport {
            messages: &messages[..MAX_BATCH_MESSAGES],
            usage: &usage[..MAX_USAGE_ROWS],
            git_repositories: &repos[..MAX_GIT_REPOSITORIES],
        };
        for (runtime, report) in [
            (" \t", TaskReport::default()),
            (
                "r",
                TaskReport {
                    messages: &messages,
                    ..at_limit
                },
            ),
            (
                "r",
                TaskReport {
                    usage: &usage,
                    ..at_limit
                },
            ),
            (
                "r",
                TaskReport {
                    git_repositories: &repos,
                    ..at_limit
                },
            ),
        ] {
            assert!(matches!(
                client.post_task_report("t", runtime, report).await,
                Err(MulticaError::InvalidTaskReport)
            ));
        }
        client
            .post_task_report("valid", "r", at_limit)
            .await
            .unwrap();
        assert!(server.join().unwrap()[0].starts_with("POST /api/daemon/tasks/valid/report "));
    }

    #[tokio::test]
    async fn post_task_report_counts_runtime_envelope_and_git_utf8_limits() {
        let (base, server) = mock_http_responses(vec![(200, REPORT_OK)]);
        let client = test_client(base);
        let repo = GitReportRepository {
            repository: format!("https://git.example.invalid/{}", "é".repeat(1010)),
            branch: Some("é".repeat(256)),
            commit_sha: Some("f".repeat(64)),
        };
        assert_eq!(repo.repository.len(), 2048);
        for bad in [
            GitReportRepository {
                repository: "  ".into(),
                ..report_repo()
            },
            GitReportRepository {
                repository: format!("{}a", repo.repository),
                ..report_repo()
            },
            GitReportRepository {
                branch: Some(format!("{}a", repo.branch.as_ref().unwrap())),
                ..report_repo()
            },
            GitReportRepository {
                commit_sha: Some("a".repeat(39)),
                ..report_repo()
            },
            GitReportRepository {
                commit_sha: Some("g".repeat(40)),
                ..report_repo()
            },
        ] {
            let report = TaskReport {
                git_repositories: &[report_repo(), bad],
                ..Default::default()
            };
            assert!(matches!(
                client.post_task_report("t", "r", report).await,
                Err(MulticaError::InvalidTaskReport)
            ));
        }
        let runtime = "r\"运";
        let mut message = TranscriptMessage::body(TYPE_TEXT, String::new());
        message.seq = 1;
        let overhead = TaskReport {
            messages: std::slice::from_ref(&message),
            git_repositories: std::slice::from_ref(&repo),
            ..Default::default()
        }
        .body_len(runtime);
        message.content = Some("x".repeat(MAX_REPORT_BYTES - overhead));
        let report = || TaskReport {
            messages: std::slice::from_ref(&message),
            git_repositories: std::slice::from_ref(&repo),
            ..Default::default()
        };
        assert!(matches!(
            client
                .post_task_report("t", &format!("{runtime}x"), report())
                .await,
            Err(MulticaError::InvalidTaskReport)
        ));
        client
            .post_task_report("valid", runtime, report())
            .await
            .unwrap();
        let requests = server.join().unwrap();
        assert_eq!(
            requests[0].split_once("\r\n\r\n").unwrap().1.len(),
            MAX_REPORT_BYTES
        );
    }

    // ===== M5-dg：PAT 续期（POST /api/tokens/current/renew）真 socket 集成测试 =====

    #[tokio::test]
    async fn renew_pat_posts_current_renew_with_pat_bearer_and_parses_response() {
        // 契约：PAT bearer 认证 + 空 body POST；响应 expires_at（权威）与 renewed 均解析。
        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"{"expires_at":"2027-02-28T10:00:00Z","renewed":true}"#,
        )]);
        let client = test_client(base);
        let resp = client.renew_pat().await.expect("renew must succeed");
        assert_eq!(resp.expires_at.as_deref(), Some("2027-02-28T10:00:00Z"));
        assert!(resp.renewed);
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("POST /api/tokens/current/renew"),
            "应 POST 续期端点：{}",
            requests[0]
        );
        assert!(
            requests[0]
                .to_lowercase()
                .contains("authorization: bearer pat-test"),
            "应携带 PAT bearer：{}",
            requests[0]
        );
    }

    #[tokio::test]
    async fn renew_pat_maps_401_to_token_invalid_without_retry() {
        // 过期/吊销 → 401 → TokenInvalid（确定结论，client 内不重试，单次请求）。
        let (base, handle) =
            mock_http_responses(vec![(401, r#"{"error":"token is no longer valid"}"#)]);
        let client = test_client(base);
        assert!(matches!(
            client.renew_pat().await,
            Err(MulticaError::TokenInvalid(_))
        ));
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[test]
    fn renew_pat_response_tolerates_missing_fields() {
        // NULL 过期 token：expires_at 缺失 + renewed 缺失（serde default）→ 不报错。
        let resp: RenewPatResponse = serde_json::from_str("{}").unwrap();
        assert_eq!(resp.expires_at, None);
        assert!(!resp.renewed);
    }

    #[test]
    fn multica_client_new_rejects_empty_base_url() {
        // S1：共享 client 后，空 base_url 守卫仍生效（NotConfigured，不构造 client）。
        assert!(matches!(
            MulticaClient::new("", None),
            Err(MulticaError::NotConfigured)
        ));
        assert!(matches!(
            MulticaClient::new("   ", None),
            Err(MulticaError::NotConfigured)
        ));
        // 合法 base_url 构造成功（复用进程级共享 client，无网络副作用）。
        assert!(MulticaClient::new("http://localhost:1", None).is_ok());
    }

    #[test]
    fn multica_client_is_clone() {
        // S1：MulticaClient 可廉价 Clone（http 是 reqwest::Client 的 Arc clone）。
        // 锁定 derive(Clone)——并发扇出需要把 client move 进 spawn 任务（O1 前置）。
        let client = MulticaClient::new("http://localhost:1", Some("mul_x".into())).unwrap();
        let cloned = client.clone();
        assert_eq!(cloned.base_url, client.base_url);
    }

    #[test]
    fn liveness_timeout_is_bounded_under_global_default() {
        // S2：liveness 调用（heartbeat/register_once）用更短的 per-request 超时
        // 覆盖 client 级 30s，使单 tick 在退化网络下快速失败。锁定上界 < 30s 且 > 0。
        assert!(LIVENESS_TIMEOUT_SECS > 0 && LIVENESS_TIMEOUT_SECS < 30);
        assert_eq!(LIVENESS_TIMEOUT_SECS, 10);
    }

    // ===== skill 同步：心跳 ack 契约（multica server/pkg/protocol/messages.go:315-329）=====

    #[test]
    fn heartbeat_ack_parses_full_pending_payloads() {
        // HTTP 响应只含 status + 非空 pending 字段；完整形态四类 pending 齐备。
        let ack: HeartbeatAck = serde_json::from_str(
            r#"{"status":"ok","pending_local_skills":{"id":"req-1"},"pending_local_skill_imports":[{"id":"req-2","skill_key":"pr-review"}],"pending_update":{},"pending_model_list":{"x":1}}"#,
        )
        .unwrap();
        assert_eq!(ack.status, "ok");
        assert_eq!(
            ack.pending_local_skills.as_ref().map(|p| p.id.as_str()),
            Some("req-1")
        );
        let imports = ack.pending_local_skill_imports.expect("批量导入应解析");
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].id, "req-2");
        assert_eq!(imports[0].skill_key, "pr-review");
        // v1 不消费，仅反序列化占位（解析不失败即契约成立）。
        assert!(ack.pending_update.is_some());
        assert!(ack.pending_model_list.is_some());
    }

    #[test]
    fn heartbeat_ack_tolerates_missing_pending_and_unknown_fields() {
        // 无 pending 时字段整体缺失（server 只回非空 pending）+ 未知字段忽略（serde 默认）。
        let ack: HeartbeatAck =
            serde_json::from_str(r#"{"status":"ok","future_field":true}"#).unwrap();
        assert_eq!(ack.status, "ok");
        assert!(ack.pending_local_skills.is_none());
        assert!(ack.pending_local_skill_imports.is_none());
        assert!(ack.pending_update.is_none());
        assert!(ack.pending_model_list.is_none());
    }

    #[test]
    fn heartbeat_ack_ignores_singular_legacy_import_field() {
        // 兼容字段 pending_local_skill_import（单条旧形式）不在结构体上——serde 未知字段忽略；
        // 码灵已声明 supports_batch_import: true，服务端按批量形式下发（批量数组必含同内容首条）。
        let ack: HeartbeatAck = serde_json::from_str(
            r#"{"status":"ok","pending_local_skill_import":{"id":"req-9","skill_key":"x"}}"#,
        )
        .unwrap();
        assert!(ack.pending_local_skill_imports.is_none());
    }

    #[test]
    fn heartbeat_ack_parses_pending_runtime_assets_and_tolerates_absence() {
        // 角色共享工单引用：id + 建议 action（详情才是权威）；旧 server 不发该字段 → None。
        let ack: HeartbeatAck = serde_json::from_str(
            r#"{"status":"ok","pending_runtime_assets":{"id":"req-42","action":"list"}}"#,
        )
        .unwrap();
        let pending = ack.pending_runtime_assets.expect("pending present");
        assert_eq!(pending.id, "req-42");
        assert_eq!(pending.action, "list");
        // action 是建议字段，缺省容忍（分发器只消费 id）。
        let ack: HeartbeatAck =
            serde_json::from_str(r#"{"status":"ok","pending_runtime_assets":{"id":"req-43"}}"#)
                .unwrap();
        assert_eq!(ack.pending_runtime_assets.unwrap().action, "");

        let legacy: HeartbeatAck =
            serde_json::from_str(r#"{"status":"ok","pending_local_skills":{"id":"r"}}"#).unwrap();
        assert!(legacy.pending_runtime_assets.is_none());
    }

    // Wire contract from the server, not derived from the production declaration.
    pub(crate) const EXPECTED_CLIENT_CAPABILITIES: &str = "runtime-assets-skill-v1, runtime-assets-workflow-roles-v1, runtime-task-delivery-v1, runtime-flow-file-delivery-v1, runtime-flow-auto-execute-v1";

    #[tokio::test]
    async fn register_declares_capabilities_in_the_client_capabilities_header() {
        let (base, server) = mock_http_responses(vec![(
            200,
            r#"{"runtimes":[{"id":"r1","enabled_capabilities":["runtime-task-delivery-v1"]}]}"#,
        )]);
        // The real shared HTTP pool: the header is a client-level default.
        let client = MulticaClient::new(base, Some("daemon-token".into())).unwrap();
        let response = client
            .register(&RegisterRequest {
                workspace_id: "ws".into(),
                daemon_id: "d".into(),
                device_name: "desktop".into(),
                cli_version: "test".into(),
                runtimes: vec![RuntimeSpec {
                    name: "MALING".into(),
                    runtime_type: "claude-acp".into(),
                    version: "test".into(),
                    status: "ready".into(),
                }],
            })
            .await
            .unwrap();
        assert_eq!(
            response.runtimes[0].enabled_capabilities,
            vec![RUNTIME_TASK_DELIVERY_V1.to_string()]
        );
        let call = server.join().unwrap().remove(0);
        let body = request_body(&call);
        // The server reads the declaration from this header only (2026-12-25
        // reference 3.1); a capabilities field in the JSON body is ignored.
        let header = request_header(&call, "x-client-capabilities").unwrap();
        assert_eq!(header, EXPECTED_CLIENT_CAPABILITIES);
        assert!(!body.contains("metadata"), "register body: {body}");
        for key in EXPECTED_CLIENT_CAPABILITIES.split(", ") {
            assert!(!body.contains(key), "register body: {body}");
        }
    }

    #[tokio::test]
    async fn runtime_skill_default_transport_negotiates_and_uses_only_asset_endpoints() {
        let (base, server) = mock_http_responses(vec![
            (200, r#"{"runtimes":[{"id":"r1"}]}"#),
            (
                200,
                r#"{"status":"ok","pending_runtime_assets":{"id":"i1","action":"install"}}"#,
            ),
            (
                200,
                r#"{"action":"install","asset_type":"skill","slug":"market-key","item_id":"i","payload":{"name":"Display"}}"#,
            ),
            (200, "{}"),
            (200, "{}"),
        ]);
        // Use the real shared HTTP pool, not test_client's replacement builder.
        let client = MulticaClient::new(base, Some("daemon-token".into())).unwrap();
        let register = RegisterRequest {
            workspace_id: "ws".into(),
            daemon_id: "d".into(),
            device_name: "desktop".into(),
            cli_version: "test".into(),
            runtimes: vec![],
        };
        let rid = client
            .register(&register)
            .await
            .unwrap()
            .runtimes
            .remove(0)
            .id;
        let ack = client.heartbeat(&rid).await.unwrap();
        assert!(ack.pending_local_skills.is_none() && ack.pending_local_skill_imports.is_none());
        let pending = ack.pending_runtime_assets.unwrap();
        let detail = client
            .get_runtime_assets_request(&rid, &pending.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.slug.as_deref(), Some("market-key"));
        assert_eq!(detail.asset_type, "skill");
        client
            .report_runtime_assets_install_result(
                &rid,
                &pending.id,
                &RuntimeAssetsInstallReport {
                    status: "failed",
                    payload: None,
                    result: None,
                    error: Some("missing content".into()),
                },
            )
            .await
            .unwrap();
        client
            .report_runtime_assets_list_result(
                &rid,
                "l1",
                &RuntimeAssetsListReport {
                    status: "completed",
                    supported: true,
                    assets: vec![RuntimeAssetSummary {
                        key: "k".into(),
                        r#type: "skill",
                        name: "Display".into(),
                        description: "d".into(),
                        is_builtin: false,
                        updated_at: None,
                    }],
                    error: None,
                },
            )
            .await
            .unwrap();
        let calls = server.join().unwrap();
        for call in &calls {
            let headers = call.split_once("\r\n\r\n").unwrap().0.to_ascii_lowercase();
            assert_eq!(
                headers
                    .lines()
                    .find_map(|s| s.strip_prefix("x-client-capabilities: ")),
                Some(EXPECTED_CLIENT_CAPABILITIES)
            );
            assert!(headers.contains("authorization: bearer daemon-token"));
        }
        for (i, path) in [
            "POST /api/daemon/register ",
            "POST /api/daemon/heartbeat ",
            "GET /api/daemon/runtimes/r1/assets/request/i1 ",
            "POST /api/daemon/runtimes/r1/assets/install/i1/result ",
            "POST /api/daemon/runtimes/r1/assets/l1/result ",
        ]
        .iter()
        .enumerate()
        {
            assert!(calls[i].starts_with(path));
        }
        let body = |i: usize| {
            serde_json::from_str::<serde_json::Value>(calls[i].split_once("\r\n\r\n").unwrap().1)
                .unwrap()
        };
        assert_eq!(
            body(1),
            json!({"runtime_id":"r1","supports_batch_import":true})
        );
        assert_eq!(body(3)["status"], "failed");
        assert_eq!(
            body(4)["assets"][0],
            json!({"key":"k","name":"Display","description":"d","type":"skill","is_builtin":false})
        );
    }

    #[tokio::test]
    async fn workflow_role_export_replaces_only_definite_http_413_with_small_failure() {
        let exchange = serde_json::from_value(json!({
            "id":"w", "name":"w", "workflow":{"version":"0.1","id":"w","entry":"dev","nodes":[],"edges":[]},
            "roles":[{"name":"r","description":"","content":"private role body","is_builtin":false}]
        })).unwrap();
        let mut report = RuntimeAssetsInstallReport {
            status: "completed",
            payload: Some(RuntimeAssetPayload::Workflow(exchange)),
            result: None,
            error: None,
        };
        // A lost response has no authoritative status: retry the original. After an
        // explicit rejection, even a lost response to the small report must not replay it.
        for (statuses, completed_count) in [(vec![413, 200], 1), (vec![0, 413, 0, 200], 2)] {
            let (base, server) = mock_http_responses(
                statuses
                    .into_iter()
                    .map(|s| (s, "private gateway diagnostic"))
                    .collect(),
            );
            let client = MulticaClient::new(base, None).unwrap();
            client
                .report_runtime_assets_install_result("runtime", "order", &report)
                .await
                .unwrap();
            for (index, call) in server.join().unwrap().iter().enumerate() {
                assert!(
                    call.starts_with(
                        "POST /api/daemon/runtimes/runtime/assets/install/order/result"
                    )
                );
                let body = serde_json::from_str::<serde_json::Value>(
                    call.split_once("\r\n\r\n").unwrap().1,
                )
                .unwrap();
                let expected = if index < completed_count {
                    serde_json::to_value(&report).unwrap()
                } else {
                    json!({"status":"failed", "payload":null, "result":null,"error":"multica.workflow.export-payload-too-large"})
                };
                assert_eq!(body, expected);
            }
        }
        // A role-free workflow remains on the pre-existing endpoint retry contract.
        let Some(RuntimeAssetPayload::Workflow(workflow)) = report.payload.as_mut() else {
            unreachable!()
        };
        workflow.roles.clear();
        let (base, server) = mock_http_responses(vec![(413, ""), (200, "")]);
        MulticaClient::new(base, None)
            .unwrap()
            .report_runtime_assets_install_result("runtime", "order", &report)
            .await
            .unwrap();
        let calls = server.join().unwrap();
        assert_eq!(
            calls[0].split_once("\r\n\r\n").unwrap().1,
            calls[1].split_once("\r\n\r\n").unwrap().1
        );
    }

    #[tokio::test]
    async fn runtime_skill_rejects_oversized_http_detail_before_downloading_or_retrying() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut headers = [0_u8; 4096];
            assert!(stream.read(&mut headers).await.unwrap() > 0);
            // No body follows. Attempting to download this would be a network failure.
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2000000000\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let client = MulticaClient::new(url, None).unwrap();
        let rejection = client
            .get_runtime_assets_request("r", "i")
            .await
            .unwrap()
            .unwrap_err();
        assert!(rejection.contains("exceeds wire limit"));
        server.await.unwrap();
        let (base, server) = mock_http_responses(vec![(200, "{bad")]);
        let client = MulticaClient::new(base, None).unwrap();
        assert!(
            client
                .get_runtime_assets_request("r", "bad")
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(server.join().unwrap().len(), 1);
    }

    #[test]
    fn runtime_assets_request_detail_parses_three_work_order_shapes() {
        // list：无 item_id/payload 语义；id/slug/version 等信息性字段被忽略。
        let list: RuntimeAssetsRequest = serde_json::from_str(
            r#"{"id":"r1","action":"list","asset_type":"role","status":"running"}"#,
        )
        .unwrap();
        assert_eq!(list.action, "list");
        assert!(list.payload.is_none());
        // export：action=install + item_id 空 + payload={asset_key}。
        let export: RuntimeAssetsRequest = serde_json::from_value(json!({
            "id": "r2", "action": "install", "asset_type": "role",
            "item_id": "", "slug": "", "version": "",
            "payload": {"asset_key": "pf-my-role"}
        }))
        .unwrap();
        assert!(export.item_id.is_empty());
        // push-install：item_id 非空 + payload 即角色正文。
        let install: RuntimeAssetsRequest = serde_json::from_value(json!({
            "id": "r3", "action": "install", "asset_type": "role",
            "item_id": "item-uuid", "slug": "pf-my-role", "version": "1.2.0",
            "payload": {"name": "pf-my-role", "description": "d",
                        "content": "---\nname: pf-my-role\n---\nbody", "is_builtin": false}
        }))
        .unwrap();
        assert_eq!(install.item_id, "item-uuid");
        assert!(install.payload.is_some());
        // uninstall（M5-cw）：action=uninstall + item_id 恒空 + payload={asset_key}。
        let uninstall: RuntimeAssetsRequest = serde_json::from_value(json!({
            "id": "r4", "action": "uninstall", "asset_type": "role",
            "item_id": "", "slug": "", "version": "", "status": "running",
            "payload": {"asset_key": "pf-mcx1a2"}
        }))
        .unwrap();
        assert_eq!(uninstall.action, "uninstall");
        assert!(uninstall.item_id.is_empty());
        assert!(uninstall.payload.is_some());
    }

    #[test]
    fn runtime_assets_reports_serialize_wire_contract() {
        // list 上报：摘要无正文、type 恒 role、key = 本地 profile.id。
        let list = RuntimeAssetsListReport {
            status: "completed",
            supported: true,
            assets: vec![RuntimeAssetSummary {
                key: "pf-my-role".into(),
                r#type: "role",
                name: "我的角色".into(),
                description: "一句话".into(),
                is_builtin: false,
                updated_at: Some("2026-10-31T10:00:00Z".into()),
            }],
            error: None,
        };
        let json = serde_json::to_value(&list).unwrap();
        assert_eq!(json["status"], "completed");
        assert_eq!(json["supported"], true);
        assert_eq!(json["assets"][0]["key"], "pf-my-role");
        assert_eq!(json["assets"][0]["type"], "role");
        assert_eq!(json["assets"][0]["is_builtin"], false);
        assert!(json["assets"][0].get("content").is_none());

        // export completed：payload 承载角色正文（交换文档 wire 形态：name=slug、is_builtin snake）。
        let export = RuntimeAssetsInstallReport {
            status: "completed",
            payload: Some(RuntimeAssetPayload::Role(
                gold_band::app::MulticaRoleExchange {
                    name: "pf-my-role".into(),
                    description: "一句话".into(),
                    content: "---\nname: pf-my-role\n---\nbody".into(),
                    is_builtin: false,
                },
            )),
            result: None,
            error: None,
        };
        let json = serde_json::to_value(&export).unwrap();
        assert_eq!(json["payload"]["name"], "pf-my-role");
        assert_eq!(json["payload"]["is_builtin"], false);
        assert!(json["payload"].get("dynamicTemplate").is_none());
        // Option 字段显式 null（与 skill 上报同约定，不加 skip_serializing_if）。
        assert!(json["result"].is_null());

        // export completed（workflow）：payload 承载模板 envelope（isBuiltIn camelCase、
        // 保留嵌套角色，绝不携带 modelBindings）。
        let export = RuntimeAssetsInstallReport {
            status: "completed",
            payload: Some(RuntimeAssetPayload::Workflow(
                gold_band::app::MulticaWorkflowExchange {
                    id: "my-pipeline".into(),
                    name: "我的流水线".into(),
                    is_built_in: true,
                    roles: vec![gold_band::app::MulticaRoleExchange {
                        name: "pf-worker".into(),
                        description: "role".into(),
                        content: "body".into(),
                        is_builtin: false,
                    }],
                    workflow: WorkflowDsl {
                        version: "0.1".into(),
                        id: "workflow-abc".into(),
                        entry: "dev".into(),
                        control: Default::default(),
                        nodes: Vec::new(),
                        edges: Vec::new(),
                    },
                },
            )),
            result: None,
            error: None,
        };
        let json = serde_json::to_value(&export).unwrap();
        assert_eq!(json["payload"]["id"], "my-pipeline");
        assert_eq!(json["payload"]["isBuiltIn"], true);
        assert_eq!(json["payload"]["roles"][0]["name"], "pf-worker");
        assert_eq!(json["payload"]["workflow"]["entry"], "dev");
        assert!(json["payload"].get("modelBindings").is_none());
        assert!(json["payload"].get("is_builtin").is_none());

        // push-install completed：result.installed_key（= 新本地 profile.id，M5-cz 起字段名
        // 对齐 2026-11-13 协议 §3.3，旧名 installed_name）+ installed_display_name（实际
        // 展示名，multica 反馈 P3）+ outcome（#6 落库形态）；failed：error。
        let install = RuntimeAssetsInstallReport {
            status: "completed",
            payload: None,
            result: Some(RuntimeAssetsReportResult::Install(
                RuntimeAssetsInstallResult {
                    installed_key: "pf-new-id".into(),
                    installed_display_name: "开发工程师".into(),
                    outcome: "created",
                },
            )),
            error: None,
        };
        let json = serde_json::to_value(&install).unwrap();
        assert_eq!(json["result"]["installed_key"], "pf-new-id");
        assert_eq!(json["result"]["installed_display_name"], "开发工程师");
        assert_eq!(json["result"]["outcome"], "created");
        assert!(json["result"].get("installed_name").is_none());
        assert!(json["payload"].is_null());

        // uninstall completed（M5-cw）：result.removed_key（M5-cz 起字段名对齐协议 §3.4，
        // 旧名 uninstalled_key；untagged——wire 即内层对象，multica 对 result 仅透传）；
        // 三动作共用 install result 端点。
        let uninstall = RuntimeAssetsInstallReport {
            status: "completed",
            payload: None,
            result: Some(RuntimeAssetsReportResult::Uninstall(
                RuntimeAssetsUninstallResult {
                    removed_key: "pf-mcx1a2".into(),
                },
            )),
            error: None,
        };
        let json = serde_json::to_value(&uninstall).unwrap();
        assert_eq!(json["result"]["removed_key"], "pf-mcx1a2");
        assert_eq!(json["result"].as_object().unwrap().len(), 1);
        assert!(json["payload"].is_null());

        let failed = RuntimeAssetsInstallReport {
            status: "failed",
            payload: None,
            result: None,
            error: Some("profile not found".into()),
        };
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["status"], "failed");
        assert_eq!(json["error"], "profile not found");
    }

    // ===== skill 同步：发现/导入上报 body 契约 =====

    #[test]
    fn local_skill_list_report_serializes_wire_contract() {
        // 发现上报 body：status/skills[]/supported/mcp_supported；key=目录名、root 恒 "provider"。
        let report = LocalSkillListReport {
            status: "completed",
            skills: vec![LocalSkillSummary {
                key: "pr-review".into(),
                name: "PR review".into(),
                description: "Review pull requests".into(),
                source_path: "C:/home/.gold-band/skills/pr-review".into(),
                provider: "claude-acp".into(),
                root: "provider",
                file_count: 2,
            }],
            supported: true,
            mcp_supported: false,
            error: None,
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["status"], "completed");
        assert_eq!(json["supported"], true);
        assert_eq!(json["mcp_supported"], false);
        assert_eq!(json["skills"][0]["key"], "pr-review");
        assert_eq!(json["skills"][0]["name"], "PR review");
        assert_eq!(
            json["skills"][0]["source_path"],
            "C:/home/.gold-band/skills/pr-review"
        );
        assert_eq!(json["skills"][0]["provider"], "claude-acp");
        assert_eq!(json["skills"][0]["root"], "provider");
        assert_eq!(json["skills"][0]["file_count"], 2);

        // 失败形态：status=failed + error 文本（skills 为空数组、能力标志仍如实上报）。
        let failed = LocalSkillListReport {
            status: "failed",
            skills: Vec::new(),
            supported: true,
            mcp_supported: false,
            error: Some("scan failed".into()),
        };
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["status"], "failed");
        assert_eq!(json["error"], "scan failed");
    }

    #[test]
    fn local_skill_import_report_serializes_wire_contract() {
        // 导入上报 body：status/skill{content=SKILL.md 全文含 frontmatter}/files[]；
        // content 原样透传（multica DB 不强制 body-only，2026-09-09 Q5 修正）。
        let report = LocalSkillImportReport {
            status: "completed",
            skill: Some(LocalSkillBundle {
                name: "PR review".into(),
                description: "Review pull requests".into(),
                content: "---\nname: PR review\nallowed-tools: Read\n---\n\nBody".into(),
                source_path: "C:/home/.gold-band/skills/pr-review".into(),
                provider: "claude-acp".into(),
                files: vec![LocalSkillFile {
                    path: "assets/template.md".into(),
                    content: "# template".into(),
                }],
            }),
            error: None,
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["status"], "completed");
        assert_eq!(json["skill"]["name"], "PR review");
        assert_eq!(
            json["skill"]["content"],
            "---\nname: PR review\nallowed-tools: Read\n---\n\nBody"
        );
        assert_eq!(json["skill"]["files"][0]["path"], "assets/template.md");
        assert_eq!(json["skill"]["files"][0]["content"], "# template");

        // 失败形态：skill 缺失 + error 文本（如 skill not found: <key>）。
        let failed = LocalSkillImportReport {
            status: "failed",
            skill: None,
            error: Some("skill not found: deleted-skill".into()),
        };
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["status"], "failed");
        assert_eq!(json["error"], "skill not found: deleted-skill");
        assert!(json["skill"].is_null());
    }

    // ===== skill 同步：拉取 REST 契约（multica handler/skill.go:60-72 / 43-53）=====

    #[test]
    fn remote_skill_summary_parses_server_shape() {
        // GET /api/skills（X-Workspace-ID 路由）返回裸数组；summary 不含 content（列表性能刻意省略）。
        let list: Vec<RemoteSkillSummary> = serde_json::from_str(
            r#"[{"id":"sk-1","name":"PR review","description":"Review PRs","updated_at":"2026-09-01T00:00:00Z"},{"id":"sk-2","name":"Empty","description":""}]"#,
        )
        .unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "sk-1");
        assert_eq!(list[0].name, "PR review");
        assert_eq!(list[1].updated_at, None);
    }

    #[test]
    fn remote_skill_detail_parses_server_shape() {
        // GET /api/skills/{id} 返回含 content 的详情（content 可能带 frontmatter——DB 不强制 body-only）。
        let detail: RemoteSkillDetail = serde_json::from_str(
            r#"{"id":"sk-1","name":"PR review","description":"Review PRs","content":"---\nname: PR review\n---\n\nBody"}"#,
        )
        .unwrap();
        assert_eq!(detail.id, "sk-1");
        assert_eq!(detail.name, "PR review");
        assert!(detail.content.starts_with("---\n"));
    }

    #[test]
    fn skill_files_response_accepts_wrapped_and_bare() {
        // GET /api/skills/{id}/files（默认 includeContent=true）的容错：包装 {files:[...]} 或裸数组
        // （照搬 WorkspacesResponse/TasksListResponse 的 untagged 容错惯例）；项含正文，根 SKILL.md
        // 不在列表（由 detail.content 承载）。
        let wrapped: SkillFilesResponse = serde_json::from_str(
            r##"{"files":[{"path":"assets/a.md","size":6,"content":"# tpl"},{"path":"nested/b.md","content":"b"}]}"##,
        )
        .unwrap();
        let SkillFilesResponse::Wrapped { files } = &wrapped else {
            panic!("expected wrapped shape");
        };
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "assets/a.md");
        assert_eq!(files[0].content, "# tpl");
        assert_eq!(files[1].size, 0); // size 缺失时 serde default，正文才是事实源
        assert!(!files.iter().any(|file| file.path == "SKILL.md"));

        let bare: SkillFilesResponse = serde_json::from_str(r#"[]"#).unwrap();
        assert!(matches!(bare, SkillFilesResponse::Bare(ref v) if v.is_empty()));
    }

    // ===== 云端工作流正式契约：B1 看板 / 单条预览 / B2 选项 =====

    fn request_target(request: &str) -> &str {
        request
            .lines()
            .next()
            .expect("request line")
            .split_whitespace()
            .nth(1)
            .expect("request target")
    }

    fn request_body(request: &str) -> &str {
        request.split_once("\r\n\r\n").expect("request split").1
    }

    fn request_header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
        request.split_once("\r\n\r\n")?.0.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    /// `GB_PERF_BOARD_TASKS=5000` runs the board baseline: three group pages
    /// and two task pages of one large issue, decoded by the real client from
    /// a loopback server holding that many tasks. Prints the bytes and the
    /// client time of every call. Nothing but the board endpoint is requested.
    #[tokio::test]
    async fn board_baseline_decodes_bounded_pages_of_a_large_workspace() {
        let Ok(total) = std::env::var("GB_PERF_BOARD_TASKS") else {
            return;
        };
        let total: usize = total.parse().unwrap();
        const BIG: usize = 60;
        assert!(total > BIG + 3 * 20);
        let groups = 1 + (total - BIG) / 20;
        assert_eq!(BIG + (groups - 1) * 20, total);
        let task = |issue: usize, index: usize| {
            json!({
                "task_id": format!("{}{:06}", 9_000_000_000_000_u64 + issue as u64, index),
                "status": "queued", "status_group": "queued",
                "agent_id": "agent-1", "agent_name": "后端工程师",
                "created_at": "2026-12-01T00:00:00Z", "updated_at": "2026-12-20T08:30:00Z",
                "run_id": null, "node_id": "node-1", "node_key": "dev",
                "node_name": "修订退款接口并补充并发重试测试",
                "round": index % 4, "parent_task_id": null, "retry_of_task_id": null,
                "rerun_of_task_id": null, "result": null
            })
        };
        let group = |issue: usize, tasks: std::ops::Range<usize>, more: Option<usize>| {
            let size = if issue == 0 { BIG } else { 20 };
            json!({
                "issue_id": format!("issue-{issue:04}"),
                "issue_key": format!("GB-{}", issue + 100),
                "title": format!("支持订单部分退款并确保重试请求不会重复扣减余额（需求 {issue}）"),
                "status": "in_progress", "status_category": "started", "status_name": "In Progress",
                "project_id": "proj-1", "project_name": "交易平台的订单与售后系统",
                "release_plan_id": if issue % 5 == 0 { serde_json::Value::Null } else { json!("-90071992547409931234") },
                "release_plan_name": if issue % 5 == 0 { serde_json::Value::Null } else { json!("v1.7.0 退款改造") },
                "tasks": tasks.clone().map(|index| task(issue, index)).collect::<Vec<_>>(),
                "tasks_total": size,
                "tasks_has_more": more.is_some(),
                "tasks_remaining": more.map_or(0, |next| size - next),
                "next_tasks_cursor": more.map(|next| format!("tasks-{issue:04}-{next}"))
            })
        };
        let page = |issues: std::ops::Range<usize>, next: Option<usize>| {
            let body = json!({
                "runtime_id": "rt-1",
                "done_window_floor": "2026-11-22T00:00:00Z",
                "issues": issues.clone().map(|issue| group(issue, 0..20, (issue == 0).then_some(20))).collect::<Vec<_>>(),
                "next_cursor": next.map(|cursor| format!("groups-{cursor}"))
            });
            body.to_string()
        };
        let task_page = |tasks: std::ops::Range<usize>, more: Option<usize>| {
            json!({
                "runtime_id": "rt-1",
                "done_window_floor": "2026-11-22T00:00:00Z",
                "issues": [group(0, tasks, more)],
                "next_cursor": null
            })
            .to_string()
        };
        let bodies = [
            page(0..20, Some(20)),
            page(20..40, Some(40)),
            page(40..60, None),
            task_page(20..40, Some(40)),
            task_page(40..60, None),
        ];
        let (base, handle) =
            mock_http_responses(bodies.iter().cloned().map(|body| (200u16, body)).collect());
        let client = test_client(base);
        let mut results = Vec::new();
        for (cursor, task_cursor) in [
            (None, None),
            (Some("groups-20"), None),
            (Some("groups-40"), None),
            (None, Some("tasks-0000-20")),
            (None, Some("tasks-0000-40")),
        ] {
            let query = DaemonTaskBoardQuery {
                status_group: Some("queued,active,done".into()),
                limit: Some(20),
                cursor: cursor.map(str::to_owned),
                task_cursor: task_cursor.map(str::to_owned),
                ..Default::default()
            };
            let started = std::time::Instant::now();
            let response = client
                .daemon_task_board("rt-1", &query)
                .await
                .expect("board page must parse");
            let elapsed = started.elapsed();
            let tasks: usize = response.issues.iter().map(|issue| issue.tasks.len()).sum();
            assert!(response.issues.len() <= 20);
            assert!(response.issues.iter().all(|issue| issue.tasks.len() <= 20));
            let decode = std::time::Instant::now();
            let decoded: DaemonTaskBoardResponse =
                serde_json::from_str(&bodies[results.len()]).unwrap();
            let decode = decode.elapsed();
            assert_eq!(
                decoded
                    .issues
                    .iter()
                    .map(|issue| issue.tasks.len())
                    .sum::<usize>(),
                tasks
            );
            results.push((bodies[results.len()].len(), tasks, elapsed, decode));
        }
        let requests = handle.join().unwrap();
        assert_eq!(
            requests.len(),
            bodies.len(),
            "one board request per page, nothing else"
        );
        for request in &requests {
            assert!(
                request.starts_with("GET /api/daemon/runtimes/rt-1/task-board?"),
                "{request}"
            );
        }
        let (bytes, tasks): (usize, usize) = results
            .iter()
            .map(|item| (item.0, item.1))
            .fold((0, 0), |(a, b), item| (a + item.0, b + item.1));
        let first = &results[0];
        eprintln!(
            "perf board tasks={total} groups={groups} first_screen: requests=1 bytes={} rows={} client_call={:?} decode={:?}",
            first.0, first.1, first.2, first.3
        );
        for (index, item) in results.iter().enumerate() {
            eprintln!(
                "perf board page={} bytes={} rows={} client_call={:?} decode={:?}",
                index + 1,
                item.0,
                item.1,
                item.2,
                item.3
            );
        }
        eprintln!(
            "perf board three_group_pages_plus_two_task_pages: requests={} bytes={bytes} rows={tasks}",
            results.len()
        );
    }
    #[tokio::test]
    async fn daemon_task_board_encodes_query_and_parses_full_response() {
        let body = r#"{
            "runtime_id":"rt-1",
            "done_window_floor":"2026-11-22T00:00:00Z",
            "issues":[
                {
                    "issue_id":"issue-1","issue_key":"GB-1","title":"Build feature",
                    "status":"in_progress","status_category":"started","status_name":"In Progress",
                    "project_id":"proj-1","project_name":"Project One",
                    "release_plan_id":"-123456789012345678","release_plan_name":"v1",
                    "tasks":[{
                        "task_id":"task-1","status":"running","status_group":"active",
                        "agent_id":"agent-1","agent_name":"Dev",
                        "created_at":"2026-12-01T00:00:00Z","updated_at":"2026-12-01T00:01:00Z",
                        "run_id":"run-1","node_id":"node-1","node_key":"dev","node_name":"Develop",
                        "round":2,"parent_task_id":null,"retry_of_task_id":"task-0",
                        "rerun_of_task_id":null,"result":{"ok":true}
                    }],
                    "tasks_total":3,"tasks_has_more":true,"tasks_remaining":2,
                    "next_tasks_cursor":"task-next"
                },
                {"issue_id":"issue-2","tasks":[]},
                {"issue_id":"issue-3","release_plan_id":"42","release_plan_name":null,"tasks":[]}
            ],
            "next_cursor":"group-next"
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, body)]);
        let client = test_client(base);
        let query = DaemonTaskBoardQuery {
            status_group: Some("queued,active".into()),
            project_id: Some("proj-1".into()),
            release_plan_id: Some("-123456789012345678".into()),
            q: Some("needle".into()),
            limit: Some(50),
            cursor: Some("abc+/=".into()),
            task_cursor: Some("task-cur/+=1".into()),
        };
        let resp = client
            .daemon_task_board("rt-1", &query)
            .await
            .expect("board must parse");

        assert_eq!(resp.runtime_id.as_deref(), Some("rt-1"));
        assert_eq!(
            resp.done_window_floor.as_deref(),
            Some("2026-11-22T00:00:00Z")
        );
        assert_eq!(resp.next_cursor.as_deref(), Some("group-next"));
        assert_eq!(resp.issues.len(), 3);

        let first = &resp.issues[0];
        assert_eq!(first.issue_id, "issue-1");
        assert_eq!(first.issue_key.as_deref(), Some("GB-1"));
        assert_eq!(first.title.as_deref(), Some("Build feature"));
        assert_eq!(first.status.as_deref(), Some("in_progress"));
        assert_eq!(first.status_category.as_deref(), Some("started"));
        assert_eq!(first.status_name.as_deref(), Some("In Progress"));
        assert_eq!(first.project_id.as_deref(), Some("proj-1"));
        assert_eq!(first.project_name.as_deref(), Some("Project One"));
        assert_eq!(
            first.release_plan_id.as_deref(),
            Some("-123456789012345678")
        );
        assert_eq!(first.release_plan_name.as_deref(), Some("v1"));
        assert_eq!(first.tasks_total, Some(3));
        assert_eq!(first.tasks_has_more, Some(true));
        assert_eq!(first.tasks_remaining, Some(2));
        assert_eq!(first.next_tasks_cursor.as_deref(), Some("task-next"));
        assert_eq!(first.tasks.len(), 1);
        let row = &first.tasks[0];
        assert_eq!(row.task_id, "task-1");
        assert_eq!(row.status, "running");
        assert_eq!(row.status_group.as_deref(), Some("active"));
        assert_eq!(row.agent_id.as_deref(), Some("agent-1"));
        assert_eq!(row.agent_name.as_deref(), Some("Dev"));
        assert_eq!(row.created_at.as_deref(), Some("2026-12-01T00:00:00Z"));
        assert_eq!(row.updated_at.as_deref(), Some("2026-12-01T00:01:00Z"));
        assert_eq!(row.run_id.as_deref(), Some("run-1"));
        assert_eq!(row.node_id.as_deref(), Some("node-1"));
        assert_eq!(row.node_key.as_deref(), Some("dev"));
        assert_eq!(row.node_name.as_deref(), Some("Develop"));
        assert_eq!(row.round, Some(2));
        assert_eq!(row.parent_task_id, None);
        assert_eq!(row.retry_of_task_id.as_deref(), Some("task-0"));
        assert_eq!(row.rerun_of_task_id, None);
        assert_eq!(row.result, Some(json!({"ok": true})));

        // plan 三态：null=未排期；id 有 name 无=不可解析；id+name=已解析。
        let unscheduled = &resp.issues[1];
        assert_eq!(unscheduled.issue_id, "issue-2");
        assert_eq!(unscheduled.release_plan_id, None);
        assert_eq!(unscheduled.release_plan_name, None);
        assert_eq!(unscheduled.project_id, None);
        let unresolved = &resp.issues[2];
        assert_eq!(unresolved.issue_id, "issue-3");
        assert_eq!(unresolved.release_plan_id.as_deref(), Some("42"));
        assert_eq!(unresolved.release_plan_name, None);

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("GET /api/daemon/runtimes/rt-1/task-board?"),
            "{request}"
        );
        let target = request_target(request);
        for expected in [
            "status_group=queued%2Cactive",
            "project_id=proj-1",
            "release_plan_id=-123456789012345678",
            "q=needle",
            "limit=50",
            "cursor=abc%2B%2F%3D",
            "task_cursor=task-cur%2F%2B%3D1",
        ] {
            assert!(target.contains(expected), "missing {expected} in {target}");
        }
        let lower = request.to_lowercase();
        assert!(
            lower.contains("authorization: bearer pat-test"),
            "{request}"
        );
        assert!(!lower.contains("x-workspace-id"), "{request}");
    }

    #[tokio::test]
    async fn daemon_task_board_omits_none_query_params() {
        let (base, handle) = mock_http_responses(vec![(200, r#"{"issues":[]}"#)]);
        let resp = test_client(base)
            .daemon_task_board("rt-1", &DaemonTaskBoardQuery::default())
            .await
            .expect("board must parse");
        assert!(resp.issues.is_empty());
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("GET /api/daemon/runtimes/rt-1/task-board HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
    }

    #[tokio::test]
    async fn daemon_task_board_maps_contract_statuses() {
        macro_rules! assert_status {
            ($status:expr, $pattern:pat) => {{
                let (base, handle) =
                    mock_http_responses(vec![($status, r#"{"error":"sensitive detail"}"#)]);
                let error = test_client(base)
                    .daemon_task_board("rt-1", &DaemonTaskBoardQuery::default())
                    .await
                    .expect_err("must fail");
                let message = format!("{error:?}");
                assert!(matches!(error, $pattern), "{message}");
                assert!(!message.contains("sensitive detail"), "{message}");
                assert_eq!(handle.join().unwrap().len(), 1, "single attempt, no retry");
            }};
        }
        assert_status!(401, MulticaError::TokenInvalid(_));
        assert_status!(403, MulticaError::AuthFailed(_));
        assert_status!(404, MulticaError::AuthFailed(_));
        assert_status!(400, MulticaError::NetworkFailed(_));
    }

    #[tokio::test]
    async fn daemon_task_preview_parses_flow_and_clean_handoff() {
        let body = r#"{
            "id":"task-1","runtime_id":"rt-1","workspace_id":"ws-1","issue_id":"issue-1",
            "issue_title":"Title","issue_description":"issue body","thread_name":"thread",
            "status":"queued","agent_id":"agent-1",
            "handoff_note":"raw note",
            "flow":{
                "run":{"id":"run-1","seq":7},
                "node":{"id":"node-1","key":"dev","name":"Develop","type":"agent-node","node_kind":"agent"},
                "round":2,"rounds_max":5,"output_schema":[]
            },
            "flow_node_key":"dev","flow_node_name":"Develop","flow_round":2,
            "flow_node_run_id":"fnr-1",
            "issue_attachments":[{"id":"att-1","filename":"a.txt"}]
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, body)]);
        let task = test_client(base)
            .daemon_task_preview("rt-1", "task-1")
            .await
            .expect("preview must parse");

        assert_eq!(task.id.as_deref(), Some("task-1"));
        assert_eq!(task.runtime_id.as_deref(), Some("rt-1"));
        assert_eq!(task.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(task.issue_id.as_deref(), Some("issue-1"));
        assert_eq!(task.issue_title.as_deref(), Some("Title"));
        assert_eq!(task.issue_description.as_deref(), Some("issue body"));
        assert_eq!(task.thread_name.as_deref(), Some("thread"));
        assert_eq!(task.status.as_deref(), Some("queued"));
        assert_eq!(task.agent_id.as_deref(), Some("agent-1"));
        assert_eq!(task.handoff_note.as_deref(), Some("raw note"));
        assert_eq!(task.flow_node_key.as_deref(), Some("dev"));
        assert_eq!(task.flow_node_name.as_deref(), Some("Develop"));
        assert_eq!(task.flow_round, Some(2));
        assert_eq!(task.flow_node_run_id.as_deref(), Some("fnr-1"));
        assert_eq!(
            task.issue_attachments,
            vec![json!({"id":"att-1","filename":"a.txt"})]
        );

        let flow = task.flow.as_ref().expect("flow present");
        let run = flow.run.as_ref().expect("flow.run present");
        assert_eq!(run.id.as_deref(), Some("run-1"));
        assert_eq!(run.seq, Some(7));
        let node = flow.node.as_ref().expect("flow.node present");
        assert_eq!(node.id.as_deref(), Some("node-1"));
        assert_eq!(node.key.as_deref(), Some("dev"));
        assert_eq!(node.name.as_deref(), Some("Develop"));
        assert_eq!(node.kind.as_deref(), Some("agent-node"));
        assert_eq!(node.node_kind.as_deref(), Some("agent"));
        assert_eq!(flow.round, Some(2));
        assert_eq!(flow.rounds_max, Some(5));
        assert_eq!(flow.output_schema, Some(json!([])));

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("GET /api/daemon/runtimes/rt-1/tasks/task-1 HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
        let lower = requests[0].to_lowercase();
        assert!(lower.contains("authorization: bearer pat-test"));
        assert!(!lower.contains("x-workspace-id"));
    }

    #[tokio::test]
    async fn daemon_task_preview_maps_contract_statuses() {
        macro_rules! assert_status {
            ($status:expr, $pattern:pat) => {{
                let (base, handle) =
                    mock_http_responses(vec![($status, r#"{"error":"sensitive detail"}"#)]);
                let error = test_client(base)
                    .daemon_task_preview("rt-1", "task-1")
                    .await
                    .expect_err("must fail");
                let message = format!("{error:?}");
                assert!(matches!(error, $pattern), "{message}");
                assert!(!message.contains("sensitive detail"), "{message}");
                assert_eq!(handle.join().unwrap().len(), 1, "single attempt, no retry");
            }};
        }
        assert_status!(404, MulticaError::TaskNotFound);
        assert_status!(401, MulticaError::TokenInvalid(_));
        assert_status!(403, MulticaError::AuthFailed(_));
        assert_status!(409, MulticaError::NetworkFailed(_));
    }

    #[tokio::test]
    async fn daemon_projects_accepts_bare_and_wrapped_shapes() {
        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"[{"id":"p1","title":"Project One"},{"id":"p2","name":"Project Two"}]"#,
        )]);
        let projects = test_client(base)
            .daemon_projects("ws-1")
            .await
            .expect("bare array must parse");
        assert_eq!(projects.len(), 2);
        assert_eq!(projects[0].id, "p1");
        assert_eq!(projects[0].title.as_deref(), Some("Project One"));
        assert_eq!(projects[0].name, None);
        assert_eq!(projects[1].id, "p2");
        assert_eq!(projects[1].title, None);
        assert_eq!(projects[1].name.as_deref(), Some("Project Two"));
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("GET /api/daemon/workspaces/ws-1/projects HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
        let lower = requests[0].to_lowercase();
        assert!(lower.contains("authorization: bearer pat-test"));
        assert!(!lower.contains("x-workspace-id"));

        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"{"projects":[{"id":"p3","title":"Wrapped"}]}"#,
        )]);
        let projects = test_client(base)
            .daemon_projects("ws-1")
            .await
            .expect("{projects:[...]} must parse");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, "p3");
        assert_eq!(projects[0].title.as_deref(), Some("Wrapped"));
        let _ = handle.join();

        let (base, handle) =
            mock_http_responses(vec![(200, r#"{"items":[{"id":"p4","name":"Items"}]}"#)]);
        let projects = test_client(base)
            .daemon_projects("ws-1")
            .await
            .expect("{items:[...]} must parse");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, "p4");
        let _ = handle.join();
    }

    #[tokio::test]
    async fn daemon_projects_maps_contract_statuses() {
        macro_rules! assert_status {
            ($status:expr, $pattern:pat) => {{
                let (base, handle) =
                    mock_http_responses(vec![($status, r#"{"error":"sensitive detail"}"#)]);
                let error = test_client(base)
                    .daemon_projects("ws-1")
                    .await
                    .expect_err("must fail");
                let message = format!("{error:?}");
                assert!(matches!(error, $pattern), "{message}");
                assert!(!message.contains("sensitive detail"), "{message}");
                assert_eq!(handle.join().unwrap().len(), 1, "single attempt, no retry");
            }};
        }
        assert_status!(401, MulticaError::TokenInvalid(_));
        assert_status!(403, MulticaError::AuthFailed(_));
        assert_status!(404, MulticaError::AuthFailed(_));
    }

    #[tokio::test]
    async fn daemon_release_plans_parses_wrapped_bare_and_encodes_query() {
        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"{
                "release_plans":[
                    {"id":"-123456789012345678","name":"v1","title":null},
                    {"id":9007199254740993,"name":null,"title":"T2"}
                ],
                "next_cursor":"42:row-uuid"
            }"#,
        )]);
        let plans = test_client(base)
            .daemon_release_plans("ws-1", "proj-1", 100, Some("7:cur+/="))
            .await
            .expect("release plans must parse");
        assert_eq!(plans.items.len(), 2);
        assert_eq!(plans.items[0].id, "-123456789012345678");
        assert_eq!(plans.items[0].name.as_deref(), Some("v1"));
        assert_eq!(plans.items[0].title, None);
        // 大整数 id 经字符串保真（不经 f64 取整）。
        assert_eq!(plans.items[1].id, "9007199254740993");
        assert_eq!(plans.items[1].name, None);
        assert_eq!(plans.items[1].title.as_deref(), Some("T2"));
        assert_eq!(plans.next_cursor.as_deref(), Some("42:row-uuid"));

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("GET /api/daemon/workspaces/ws-1/projects/proj-1/release-plans?"),
            "{request}"
        );
        let target = request_target(request);
        assert!(target.contains("limit=100"), "{target}");
        assert!(target.contains("cursor=7%3Acur%2B%2F%3D"), "{target}");
        let lower = request.to_lowercase();
        assert!(
            lower.contains("authorization: bearer pat-test"),
            "{request}"
        );
        assert!(!lower.contains("x-workspace-id"), "{request}");

        // `{items, nextCursor}` 别名。
        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"{"items":[{"id":"9","title":"Plan"}],"nextCursor":"next-2"}"#,
        )]);
        let plans = test_client(base)
            .daemon_release_plans("ws-1", "proj-1", 50, None)
            .await
            .expect("items wrapper must parse");
        assert_eq!(plans.items.len(), 1);
        assert_eq!(plans.items[0].id, "9");
        assert_eq!(plans.items[0].title.as_deref(), Some("Plan"));
        assert_eq!(plans.next_cursor.as_deref(), Some("next-2"));
        let requests = handle.join().unwrap();
        let target = request_target(&requests[0]);
        assert!(target.ends_with("?limit=50"), "{target}");
        assert!(!target.contains("cursor="), "{target}");

        // `{plans:[...]}` 与裸数组。
        let (base, handle) =
            mock_http_responses(vec![(200, r#"{"plans":[{"id":"2","name":"Plans"}]}"#)]);
        let plans = test_client(base)
            .daemon_release_plans("ws-1", "proj-1", 20, None)
            .await
            .expect("{plans:[...]} must parse");
        assert_eq!(plans.items.len(), 1);
        assert_eq!(plans.items[0].id, "2");
        let _ = handle.join();

        let (base, handle) = mock_http_responses(vec![(200, r#"[{"id":"3","title":"Bare"}]"#)]);
        let plans = test_client(base)
            .daemon_release_plans("ws-1", "proj-1", 20, None)
            .await
            .expect("bare array must parse");
        assert_eq!(plans.items.len(), 1);
        assert_eq!(plans.items[0].id, "3");
        assert_eq!(plans.next_cursor, None);
        let _ = handle.join();
    }

    #[tokio::test]
    async fn daemon_release_plans_maps_contract_statuses() {
        macro_rules! assert_status {
            ($status:expr, $pattern:pat) => {{
                let (base, handle) =
                    mock_http_responses(vec![($status, r#"{"error":"sensitive detail"}"#)]);
                let error = test_client(base)
                    .daemon_release_plans("ws-1", "proj-1", 100, None)
                    .await
                    .expect_err("must fail");
                let message = format!("{error:?}");
                assert!(matches!(error, $pattern), "{message}");
                assert!(!message.contains("sensitive detail"), "{message}");
                assert_eq!(handle.join().unwrap().len(), 1, "single attempt, no retry");
            }};
        }
        assert_status!(401, MulticaError::TokenInvalid(_));
        assert_status!(403, MulticaError::AuthFailed(_));
        assert_status!(404, MulticaError::TaskNotFound);
    }

    #[tokio::test]
    async fn daemon_release_plans_rejects_missing_or_non_integer_id_rows() {
        for body in [
            r#"{"release_plans":[{"name":"no id"}]}"#,
            r#"{"release_plans":[{"id":"","name":"empty"}]}"#,
            r#"{"release_plans":[{"id":null,"name":"null"}]}"#,
            r#"{"release_plans":[{"id":1.5,"name":"float"}]}"#,
        ] {
            let (base, handle) = mock_http_responses(vec![(200, body)]);
            let error = test_client(base)
                .daemon_release_plans("ws-1", "proj-1", 10, None)
                .await
                .expect_err("invalid release plan id must fail");
            assert!(matches!(error, MulticaError::NetworkFailed(_)), "{error:?}");
            assert_eq!(handle.join().unwrap().len(), 1);
        }
    }

    // ===== 云端工作流正式契约：任务令牌 / 指定任务生命周期 / 结论提交 =====

    #[test]
    fn daemon_task_board_treats_null_and_missing_collections_as_empty() {
        // 终审容错：issues 缺失或显式 null 均读作空向量（不因旧服务端/异常响应整体失败）。
        let board: DaemonTaskBoardResponse = serde_json::from_str(r#"{"issues":null}"#).unwrap();
        assert!(board.issues.is_empty());

        let board: DaemonTaskBoardResponse = serde_json::from_str("{}").unwrap();
        assert!(board.issues.is_empty());

        // 组内 tasks 显式 null / 缺失同理。
        let board: DaemonTaskBoardResponse =
            serde_json::from_str(r#"{"issues":[{"issue_id":"issue-1","tasks":null}]}"#).unwrap();
        assert_eq!(board.issues.len(), 1);
        assert_eq!(board.issues[0].issue_id, "issue-1");
        assert!(board.issues[0].tasks.is_empty());

        let board: DaemonTaskBoardResponse =
            serde_json::from_str(r#"{"issues":[{"issue_id":"issue-2"}]}"#).unwrap();
        assert_eq!(board.issues.len(), 1);
        assert!(board.issues[0].tasks.is_empty());
    }

    #[test]
    fn daemon_task_parses_null_issue_attachments_and_optional_auth_token() {
        // 终审容错：issue_attachments 显式 null / 缺失 → 空向量；auth_token 仅 claim 提供。
        let task: DaemonTask =
            serde_json::from_str(r#"{"id":"task-1","issue_attachments":null}"#).unwrap();
        assert_eq!(task.id.as_deref(), Some("task-1"));
        assert!(task.issue_attachments.is_empty());
        assert!(task.auth_token.is_none());

        let task: DaemonTask = serde_json::from_str(r#"{"id":"task-2"}"#).unwrap();
        assert!(task.issue_attachments.is_empty());
        assert!(task.auth_token.is_none());

        let task: DaemonTask =
            serde_json::from_str(r#"{"id":"task-3","auth_token":"mat_x"}"#).unwrap();
        assert_eq!(task.auth_token.as_deref(), Some("mat_x"));
    }

    #[tokio::test]
    async fn with_token_replaces_bearer_without_old_pat() {
        // with_token 复制连接配置并替换 Bearer；原 PAT 不再出现在任何请求头。
        let (base, handle) = mock_http_responses(vec![(200, "{}")]);
        let client = test_client(base).with_token("mat_task_token_123");
        let outcome = client.daemon_start_task("task-1").await;
        assert_eq!(outcome, DaemonWriteOutcome::Accepted);
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let lower = requests[0].to_lowercase();
        assert!(
            lower.contains("authorization: bearer mat_task_token_123"),
            "{}",
            requests[0]
        );
        assert!(!lower.contains("pat-test"), "{}", requests[0]);
    }

    #[tokio::test]
    async fn daemon_claim_task_parses_task_and_auth_token() {
        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"{"task":{"id":"task-1","runtime_id":"rt-1","status":"dispatched","flow_node_run_id":"fnr-1","auth_token":"mat_abc123",
                "project_id":"proj-1","auto_execute":true,
                "flow":{"run":{"id":"flow-run-1"},"node":{"id":"node-1"},"round":1,
                    "inputs":[{"node_id":"n0","node_key":"design","node_name":"设计","round":2,
                        "attachments":[{"id":"33333333-3333-4333-8333-333333333333","filename":"设计说明.md","content_type":"text/markdown","size_bytes":1234}]}]}}}"#,
        )]);
        let task = test_client(base)
            .daemon_claim_task("rt-1", "task-1")
            .await
            .expect("claim must succeed")
            .expect("task present");
        assert_eq!(task.id.as_deref(), Some("task-1"));
        assert_eq!(task.runtime_id.as_deref(), Some("rt-1"));
        assert_eq!(task.status.as_deref(), Some("dispatched"));
        assert_eq!(task.flow_node_run_id.as_deref(), Some("fnr-1"));
        assert_eq!(task.auth_token.as_deref(), Some("mat_abc123"));
        // E2 / E3：领取响应的任务行字段与结构化上游输入原样读出。
        assert_eq!(task.project_id.as_deref(), Some("proj-1"));
        assert_eq!(task.auto_execute, Some(true));
        let inputs = task.flow.as_ref().unwrap().inputs.as_ref().unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].node_key.as_deref(), Some("design"));
        assert_eq!(inputs[0].round, Some(2));
        assert_eq!(
            (
                inputs[0].attachments[0].id.as_str(),
                inputs[0].attachments[0].filename.as_str(),
                inputs[0].attachments[0].content_type.as_deref(),
                inputs[0].attachments[0].size_bytes,
            ),
            (
                "33333333-3333-4333-8333-333333333333",
                "设计说明.md",
                Some("text/markdown"),
                Some(1234),
            )
        );

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("POST /api/daemon/runtimes/rt-1/tasks/task-1/claim HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request_body(request).is_empty(), "{request}");
        let lower = request.to_lowercase();
        assert!(
            lower.contains("authorization: bearer pat-test"),
            "{request}"
        );
        for forbidden in ["x-workspace-id", "x-actor-source", "x-task-id"] {
            assert!(!lower.contains(forbidden), "{request}");
        }
    }

    #[tokio::test]
    async fn daemon_auto_pending_uses_project_keyset_and_does_not_read_details() {
        let (base, handle) = mock_http_responses(vec![
            (
                200,
                r#"{"runtime_id":"rt","tasks":[{"task_id":"t1","project_id":"p","issue_id":"i","flow_node_run_id":"f","node_id":"n","run_id":"r","round":3}],"total":1,"limit":1,"next_cursor":"a+/="}"#,
            ),
            (200, r#"{"tasks":[],"next_cursor":null}"#),
            // The client always filters by project. An unassigned task cannot be a candidate.
            (
                200,
                r#"{"tasks":[{"task_id":"t2","project_id":null,"issue_id":"i","flow_node_run_id":"f","node_id":"n","run_id":"r","round":3}],"next_cursor":null}"#,
            ),
        ]);
        let client = test_client(base);
        assert!(client.daemon_auto_pending("rt", "", None).await.is_err());
        let page = client.daemon_auto_pending("rt", "p", None).await.unwrap();
        assert_eq!(page.tasks[0].task_id, "t1");
        assert_eq!(page.tasks[0].target.round, 3);
        let page = client
            .daemon_auto_pending("rt", "p", page.next_cursor.as_deref())
            .await
            .unwrap();
        assert!(page.tasks.is_empty());
        assert!(page.next_cursor.is_none());
        assert!(client.daemon_auto_pending("rt", "p", None).await.is_err());
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(
            requests.iter().all(|request| request.starts_with(
                "GET /api/daemon/runtimes/rt/tasks/auto-pending?project_id=p&limit=1"
            ))
        );
        assert!(requests[1].contains("&cursor=a%2B%2F%3D"));
        assert!(requests.iter().all(|r| {
            r.to_ascii_lowercase()
                .contains("authorization: bearer pat-test")
        }));
    }

    #[tokio::test]
    async fn daemon_auto_conflict_does_not_retry_or_downgrade_and_ack_has_no_claim_header() {
        let (base, handle) = mock_http_responses(vec![
            (409, r#"{"code":"auto_claim_conflict"}"#),
            (409, r#"{"code":"auto_claim_conflict"}"#),
            (200, r#"{"task":{"id":"t","auto_execute":true}}"#),
            (200, "{}"),
        ]);
        let client = test_client(base);
        assert!(
            client
                .daemon_claim_task_auto("rt", "t")
                .await
                .unwrap()
                .is_none()
        );
        assert!(client.daemon_claim_task("rt", "t").await.is_err());
        assert_eq!(
            client
                .daemon_claim_task_auto("rt", "t")
                .await
                .unwrap()
                .unwrap()
                .auto_execute,
            Some(true)
        );
        assert_eq!(
            client.daemon_cancel_ack("t").await,
            DaemonWriteOutcome::Accepted
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 4);
        for (index, request) in requests.iter().enumerate() {
            let headers = request.to_ascii_lowercase();
            assert!(headers.contains("authorization: bearer pat-test"));
            assert_eq!(
                headers.contains("x-claim-mode: auto"),
                matches!(index, 0 | 2)
            );
            assert!(request_body(request).is_empty());
        }
        assert!(requests[0].starts_with("POST /api/daemon/runtimes/rt/tasks/t/claim HTTP/"));
        assert!(requests[3].starts_with("POST /api/daemon/tasks/t/cancel-ack HTTP/"));
        assert_eq!(
            client.daemon_cancel_ack("../other").await,
            DaemonWriteOutcome::Rejected
        );
        assert!(
            client
                .daemon_claim_task_auto("rt", "x?claim")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn daemon_claim_task_returns_none_for_missing_or_null_task() {
        for body in ["{}", r#"{"task":null}"#] {
            let (base, handle) = mock_http_responses(vec![(200, body.to_string())]);
            let task = test_client(base)
                .daemon_claim_task("rt-1", "task-1")
                .await
                .expect("missing/null task is not an error");
            assert!(task.is_none());
            let requests = handle.join().unwrap();
            assert_eq!(requests.len(), 1);
            assert!(
                requests[0]
                    .starts_with("POST /api/daemon/runtimes/rt-1/tasks/task-1/claim HTTP/1.1\r\n"),
                "{}",
                requests[0]
            );
            assert!(request_body(&requests[0]).is_empty());
        }
    }

    #[tokio::test]
    async fn daemon_claim_task_maps_contract_statuses() {
        // 404 = 不可领取 → None（非错误），单次请求。
        let (base, handle) = mock_http_responses(vec![(404, r#"{"error":"task not claimable"}"#)]);
        let task = test_client(base)
            .daemon_claim_task("rt-1", "task-1")
            .await
            .expect("404 means not claimable");
        assert!(task.is_none());
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0]
                .starts_with("POST /api/daemon/runtimes/rt-1/tasks/task-1/claim HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
        assert!(request_body(&requests[0]).is_empty());

        macro_rules! check_err {
            ($status:expr, $pattern:pat) => {{
                let (base, handle) =
                    mock_http_responses(vec![($status, r#"{"error":"sensitive detail"}"#)]);
                let error = test_client(base)
                    .daemon_claim_task("rt-1", "task-1")
                    .await
                    .expect_err("must fail");
                let message = format!("{error:?}");
                assert!(matches!(error, $pattern), "{message}");
                assert!(!message.contains("sensitive detail"), "{message}");
                assert_eq!(handle.join().unwrap().len(), 1, "single attempt, no retry");
            }};
        }
        check_err!(401, MulticaError::TokenInvalid(_));
        check_err!(403, MulticaError::AuthFailed(_));
        check_err!(400, MulticaError::NetworkFailed(_));
        check_err!(500, MulticaError::NetworkFailed(_));

        // 2xx 但 task 形状非法 → ClaimInvalidResponse（不静默当作 None）。
        let (base, handle) = mock_http_responses(vec![(200, r#"{"task":5}"#)]);
        let error = test_client(base)
            .daemon_claim_task("rt-1", "task-1")
            .await
            .expect_err("invalid task shape must fail");
        assert!(
            matches!(error, MulticaError::ClaimInvalidResponse),
            "{error:?}"
        );
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[test]
    fn claim_response_keeps_missing_empty_and_null_inputs_apart() {
        // E2：`[]` 是确实没有上游文件；键缺失与 `null` 都是未加载，二者不能混同。
        let inputs = |flow: &str| {
            let task: DaemonTask =
                serde_json::from_str(&format!(r#"{{"id":"task-1","flow":{flow}}}"#)).unwrap();
            task.flow.unwrap().inputs
        };
        assert_eq!(inputs(r#"{"inputs":[]}"#), Some(Vec::new()));
        assert_eq!(inputs(r#"{}"#), None);
        assert_eq!(inputs(r#"{"inputs":null}"#), None);
        // A listed upstream node without attachments is an empty list, not a missing key.
        let listed =
            inputs(r#"{"inputs":[{"node_id":"n0","node_key":"dev","attachments":null}]}"#).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].attachments.is_empty());
        // Task-row fields a server before E3 does not send.
        let task: DaemonTask = serde_json::from_str(r#"{"id":"task-1"}"#).unwrap();
        assert_eq!(task.auto_execute, None);
        assert_eq!(task.project_id, None);
    }

    #[tokio::test]
    async fn daemon_start_release_prepare_lease_map_statuses_without_retry() {
        macro_rules! check {
            ($endpoint:ident, ($($arg:expr),*), $path:expr, $status:expr, $expected:pat) => {{
                let (base, handle) =
                    mock_http_responses(vec![($status, r#"{"error":"sensitive detail"}"#)]);
                let outcome = test_client(base).$endpoint($($arg),*).await;
                assert!(
                    matches!(outcome, $expected),
                    "status {} -> {:?}",
                    $status,
                    outcome
                );
                let requests = handle.join().unwrap();
                assert_eq!(requests.len(), 1, "single attempt, no retry");
                let request = &requests[0];
                assert!(
                    request.starts_with(concat!("POST ", $path, " HTTP/1.1\r\n")),
                    "{request}"
                );
                assert!(request_body(request).is_empty(), "{request}");
                let lower = request.to_lowercase();
                assert!(
                    lower.contains("authorization: bearer pat-test"),
                    "{request}"
                );
                assert!(!lower.contains("x-workspace-id"), "{request}");
            }};
        }
        macro_rules! check_endpoint {
            ($endpoint:ident, $args:tt, $path:expr) => {
                check!($endpoint, $args, $path, 200, DaemonWriteOutcome::Accepted);
                for status in [400u16, 409, 422, 503] {
                    check!(
                        $endpoint,
                        $args,
                        $path,
                        status,
                        DaemonWriteOutcome::Rejected
                    );
                }
                for status in [408u16, 429, 500] {
                    check!($endpoint, $args, $path, status, DaemonWriteOutcome::Unknown);
                }
            };
        }

        check_endpoint!(
            daemon_start_task,
            ("task-1"),
            "/api/daemon/tasks/task-1/start"
        );
        check_endpoint!(
            daemon_release_task,
            ("rt-1", "task-1"),
            "/api/daemon/runtimes/rt-1/tasks/task-1/release"
        );
        check_endpoint!(
            daemon_prepare_lease,
            ("rt-1", "task-1"),
            "/api/daemon/runtimes/rt-1/tasks/task-1/prepare-lease"
        );
    }

    #[tokio::test]
    async fn daemon_fail_task_reports_once_with_the_daemon_token() {
        for (status, expected) in [
            (200u16, DaemonWriteOutcome::Accepted),
            (404, DaemonWriteOutcome::Rejected),
            (409, DaemonWriteOutcome::Rejected),
            (503, DaemonWriteOutcome::Rejected),
            (500, DaemonWriteOutcome::Unknown),
        ] {
            let (base, handle) = mock_http_responses(vec![(status, "not json")]);
            let outcome = test_client(base)
                .daemon_fail_task("task-1", "dev", "agent_error")
                .await;
            assert_eq!(outcome, expected, "status {status}");
            let requests = handle.join().unwrap();
            assert_eq!(requests.len(), 1, "single attempt, no replay");
            let request = &requests[0];
            assert!(
                request.starts_with("POST /api/daemon/tasks/task-1/fail HTTP/1.1\r\n"),
                "{request}"
            );
            let lower = request.to_lowercase();
            assert!(
                lower.contains("authorization: bearer pat-test"),
                "{request}"
            );
            assert!(!lower.contains("x-workspace-id"), "{request}");
            let body: serde_json::Value = serde_json::from_str(request_body(request)).unwrap();
            assert_eq!(
                body,
                json!({"error": "dev", "failure_reason": "agent_error"})
            );
        }
    }

    #[tokio::test]
    async fn daemon_complete_task_posts_once_with_the_daemon_token() {
        for (status, expected) in [
            (200u16, DaemonWriteOutcome::Accepted),
            (409, DaemonWriteOutcome::Rejected),
            (500, DaemonWriteOutcome::Unknown),
        ] {
            let (base, handle) = mock_http_responses(vec![(status, "not json")]);
            let outcome = test_client(base).daemon_complete_task("task-1", None).await;
            assert_eq!(outcome, expected, "status {status}");
            let requests = handle.join().unwrap();
            assert_eq!(requests.len(), 1, "single attempt, no replay");
            let request = &requests[0];
            assert!(
                request.starts_with("POST /api/daemon/tasks/task-1/complete HTTP/1.1\r\n"),
                "{request}"
            );
            assert_eq!(request_body(request), "{}", "{request}");
            let lower = request.to_lowercase();
            assert!(
                lower.contains("authorization: bearer pat-test"),
                "{request}"
            );
            assert!(!lower.contains("x-workspace-id"), "{request}");
        }

        // T4：收尾释放把待核实摘要放进 `output`；不覆盖需求自身的 `completion_output`。
        let (base, handle) = mock_http_responses(vec![(200, "not json")]);
        let outcome = test_client(base)
            .daemon_complete_task("task-1", Some("请人工核实本次结论"))
            .await;
        assert_eq!(outcome, DaemonWriteOutcome::Accepted);
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1, "single attempt, no replay");
        assert!(
            requests[0].starts_with("POST /api/daemon/tasks/task-1/complete HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
        let body: serde_json::Value = serde_json::from_str(request_body(&requests[0])).unwrap();
        assert_eq!(body, json!({"output": "请人工核实本次结论"}));
        assert!(body.get("completion_output").is_none(), "{body}");
    }

    #[tokio::test]
    async fn recover_orphan_tasks_posts_an_empty_body_and_parses_the_counts() {
        let (base, handle) = mock_http_responses(vec![(200, r#"{"orphaned":3,"retried":2}"#)]);
        let reply = test_client(base)
            .recover_orphan_tasks("rt-1")
            .await
            .unwrap();
        assert_eq!((reply.orphaned, reply.retried), (3, 2));
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("POST /api/daemon/runtimes/rt-1/recover-orphans HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request_body(request).is_empty(), "{request}");
        let lower = request.to_lowercase();
        assert!(
            lower.contains("authorization: bearer pat-test"),
            "{request}"
        );
        assert!(!lower.contains("x-workspace-id"), "{request}");

        let (base, handle) = mock_http_responses(vec![(200, r#"{"orphaned":0}"#)]);
        assert_eq!(
            test_client(base)
                .recover_orphan_tasks("rt-1")
                .await
                .unwrap()
                .retried,
            0
        );
        assert_eq!(handle.join().unwrap().len(), 1);
        for status in [401u16, 404, 500] {
            let (base, handle) = mock_http_responses(vec![(status, "private detail")]);
            let error = test_client(base)
                .recover_orphan_tasks("rt-1")
                .await
                .expect_err("a refused recovery is an error");
            assert!(
                matches!(
                    (status, &error),
                    (401, MulticaError::TokenInvalid(_))
                        | (404, MulticaError::TaskNotFound)
                        | (500, MulticaError::NetworkFailed(_))
                ),
                "status {status}: {error:?}"
            );
            assert!(
                !format!("{error:?}").contains("private detail"),
                "{error:?}"
            );
            assert_eq!(handle.join().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn daemon_task_status_parses_status_string() {
        let (base, handle) = mock_http_responses(vec![(200, r#"{"status":"running"}"#)]);
        let status = test_client(base)
            .daemon_task_status("task-1")
            .await
            .expect("status query must succeed");
        assert_eq!(status.as_deref(), Some("running"));
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("GET /api/daemon/tasks/task-1/status HTTP/1.1\r\n"),
            "{request}"
        );
        let lower = request.to_lowercase();
        assert!(
            lower.contains("authorization: bearer pat-test"),
            "{request}"
        );
        assert!(!lower.contains("x-workspace-id"), "{request}");
    }

    #[tokio::test]
    async fn daemon_task_status_maps_contract_statuses() {
        // 404 = 任务不可见/已删 → None（调用方据此中断本地执行），单次请求。
        let (base, handle) = mock_http_responses(vec![(404, r#"{"error":"not found"}"#)]);
        let status = test_client(base)
            .daemon_task_status("task-1")
            .await
            .expect("404 means task gone");
        assert!(status.is_none());
        assert_eq!(handle.join().unwrap().len(), 1);

        macro_rules! check_err {
            ($status:expr, $pattern:pat) => {{
                let (base, handle) =
                    mock_http_responses(vec![($status, r#"{"error":"sensitive detail"}"#)]);
                let error = test_client(base)
                    .daemon_task_status("task-1")
                    .await
                    .expect_err("must fail");
                let message = format!("{error:?}");
                assert!(matches!(error, $pattern), "{message}");
                assert!(!message.contains("sensitive detail"), "{message}");
                assert_eq!(handle.join().unwrap().len(), 1, "single attempt, no retry");
            }};
        }
        check_err!(401, MulticaError::TokenInvalid(_));
        check_err!(403, MulticaError::AuthFailed(_));
        check_err!(500, MulticaError::NetworkFailed(_));

        // 2xx 但 status 缺失/非字符串 → NetworkFailed。
        for body in ["{}", r#"{"status":5}"#, r#"{"status":null}"#] {
            let (base, handle) = mock_http_responses(vec![(200, body.to_string())]);
            let error = test_client(base)
                .daemon_task_status("task-1")
                .await
                .expect_err("invalid status shape must fail");
            assert!(matches!(error, MulticaError::NetworkFailed(_)), "{error:?}");
            assert_eq!(handle.join().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn flow_complete_uses_task_token_and_serializes_body_conditionally() {
        // fields/note/node_id 非空：均出现在 JSON body；Bearer 为 mat_、带 X-Workspace-ID，不携带旧 PAT。
        let mut fields = std::collections::BTreeMap::new();
        fields.insert("summary".to_string(), json!("done"));
        let (base, handle) = mock_http_responses(vec![(200, r#"{"issue":{"id":"issue-1"}}"#)]);
        let client = test_client(base).with_token("mat_flow_token");
        let written = client
            .flow_complete(
                "ws-1",
                "issue-1",
                &FlowCompleteBody {
                    node_id: "node-1".into(),
                    fields,
                    note: "all good".into(),
                    attachment_ids: vec!["att-1".into(), "att-2".into()],
                },
            )
            .await;
        // F5：受理时原样保留服务端返回的需求快照，供调用方核对。
        assert_eq!(
            written,
            ConclusionWrite {
                outcome: DaemonWriteOutcome::Accepted,
                body: Some(br#"{"issue":{"id":"issue-1"}}"#.to_vec()),
            }
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("POST /api/issues/issue-1/flow/complete HTTP/1.1\r\n"),
            "{request}"
        );
        let lower = request.to_lowercase();
        assert!(
            lower.contains("authorization: bearer mat_flow_token"),
            "{request}"
        );
        assert!(!lower.contains("pat-test"), "{request}");
        assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
        let body: serde_json::Value = serde_json::from_str(request_body(request)).unwrap();
        assert_eq!(
            body,
            json!({"node_id":"node-1","fields":{"summary":"done"},"note":"all good",
                   "attachment_ids":["att-1","att-2"]})
        );

        // 空 fields / 空 note / 空 attachment_ids：三个字段都省略（body 为空对象）。
        let (base, handle) = mock_http_responses(vec![(200, "{}")]);
        let client = test_client(base).with_token("mat_flow_token");
        let outcome = client
            .flow_complete("ws-1", "issue-1", &FlowCompleteBody::default())
            .await
            .outcome;
        assert_eq!(outcome, DaemonWriteOutcome::Accepted);
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_str(request_body(&requests[0])).unwrap();
        assert_eq!(body, json!({}));
    }

    fn rejected_conclusion(http: u16) -> DaemonWriteOutcome {
        DaemonWriteOutcome::ConclusionRejected {
            http,
            server_code: None,
            anchor_mismatch: false,
        }
    }

    #[tokio::test]
    async fn flow_complete_maps_write_outcomes() {
        macro_rules! check {
            ($status:expr, $expected:expr) => {{
                // 非 JSON 错误体也不丢失明确拒绝的 HTTP 状态。
                let (base, handle) = mock_http_responses(vec![($status, "not json response body")]);
                let client = test_client(base).with_token("mat_flow_token");
                let outcome = client
                    .flow_complete("ws-1", "issue-1", &FlowCompleteBody::default())
                    .await
                    .outcome;
                assert_eq!(outcome, $expected, "status {}", $status);
                let requests = handle.join().unwrap();
                assert_eq!(requests.len(), 1, "single attempt, no retry");
                assert!(
                    requests[0].starts_with("POST /api/issues/issue-1/flow/complete HTTP/1.1\r\n"),
                    "{}",
                    requests[0]
                );
            }};
        }
        check!(200, DaemonWriteOutcome::Accepted);
        for status in [400, 409, 422] {
            check!(status, rejected_conclusion(status));
        }
        check!(503, DaemonWriteOutcome::Rejected);
        check!(500, DaemonWriteOutcome::Unknown);
    }

    #[tokio::test]
    async fn flow_writes_preserve_409_and_identify_replaced_tasks() {
        let mismatch = DaemonWriteOutcome::ConclusionRejected {
            http: 409,
            server_code: None,
            anchor_mismatch: true,
        };
        let conflict = rejected_conclusion(409);
        let cases = [
            (
                r#"{"error":"另一个操作正在处理这张任务的流程,请稍后重试"}"#,
                conflict,
            ),
            (r#"{"error":"任务已变更,本次提交不再有效"}"#, mismatch),
            (r#"{"error":"任務已變更,本次提交不再有效"}"#, mismatch),
            (
                r#"{"error":"另一個操作正在處理這張任務的流程,請稍後重試"}"#,
                conflict,
            ),
            (r#"{"error":"无进行中的流程"}"#, conflict),
            (r#"{"error":"some future conflict message"}"#, conflict),
            (r#"{"unexpected":true}"#, conflict),
            ("", conflict),
            ("not json", conflict),
            ("{}", conflict),
        ];
        for (body, expected) in cases {
            let (base, handle) = mock_http_responses(vec![(409, body)]);
            let client = test_client(base).with_token("mat_flow_token");
            let outcome = client
                .flow_complete("ws-1", "issue-1", &FlowCompleteBody::default())
                .await
                .outcome;
            assert_eq!(outcome, expected, "body={body}");
            assert_eq!(handle.join().unwrap().len(), 1, "client never retries");
        }
        let (base, handle) =
            mock_http_responses(vec![(409, r#"{"error":"任务已变更,本次提交不再有效"}"#)]);
        let outcome = test_client(base)
            .with_token("mat_flow_token")
            .flow_round_conclusion("ws-1", "issue-1", &FlowRoundFailBody::default())
            .await
            .outcome;
        assert_eq!(outcome, mismatch);
        assert_eq!(handle.join().unwrap().len(), 1);
        let (base, handle) = mock_http_responses(vec![(
            409,
            r#"{"error":"另一个操作正在处理这张任务的流程,请稍后重试"}"#,
        )]);
        let outcome = test_client(base)
            .with_token("mat_flow_token")
            .update_issue_blocked("ws-1", "issue-1", &BlockIssueBody::default())
            .await;
        assert_eq!(outcome, DaemonWriteOutcome::LockTimeout);
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn flow_rejection_keeps_only_bounded_attachment_codes() {
        for (code, length, server_code) in [
            ("invalid_attachment_id", 8, Some("invalid_attachment_id")),
            ("too_many_attachments", 8, Some("too_many_attachments")),
            (
                "attachment_validation_failed",
                8,
                Some("attachment_validation_failed"),
            ),
            ("private server detail", 8, None),
            ("invalid_attachment_id", MAX_WRITE_ERROR_BYTES, None),
        ] {
            let body = json!({"code": code, "error": "x".repeat(length)}).to_string();
            let (base, handle) = mock_http_responses(vec![(422, body)]);
            let written = test_client(base)
                .flow_round_conclusion("ws-1", "issue-1", &FlowRoundFailBody::default())
                .await;
            assert_eq!(
                written.outcome,
                DaemonWriteOutcome::ConclusionRejected {
                    http: 422,
                    server_code,
                    anchor_mismatch: false,
                }
            );
            assert!(written.body.is_none());
            assert_eq!(handle.join().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn flow_round_conclusion_serializes_reason_bug_ids_and_fields() {
        let mut fields = std::collections::BTreeMap::new();
        fields.insert("detail".to_string(), json!({"k": 1}));
        let (base, handle) = mock_http_responses(vec![(200, "{}")]);
        let client = test_client(base).with_token("mat_round_token");
        let outcome = client
            .flow_round_conclusion(
                "ws-1",
                "issue-1",
                &FlowRoundFailBody {
                    node_id: "node-1".into(),
                    reason: "missing target".into(),
                    bug_ids: vec!["bug-1".into(), "bug-2".into()],
                    fields,
                    note: "see bugs".into(),
                    attachment_ids: vec!["att-9".into()],
                },
            )
            .await
            .outcome;
        assert_eq!(outcome, DaemonWriteOutcome::Accepted);
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("POST /api/issues/issue-1/flow/round-conclusion HTTP/1.1\r\n"),
            "{request}"
        );
        let lower = request.to_lowercase();
        assert!(
            lower.contains("authorization: bearer mat_round_token"),
            "{request}"
        );
        assert!(!lower.contains("pat-test"), "{request}");
        assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
        let body: serde_json::Value = serde_json::from_str(request_body(request)).unwrap();
        assert_eq!(
            body,
            json!({
                "node_id": "node-1",
                "reason": "missing target",
                "bug_ids": ["bug-1", "bug-2"],
                "fields": {"detail": {"k": 1}},
                "note": "see bugs",
                "attachment_ids": ["att-9"]
            })
        );

        // bug_ids 空数组仍出现；fields/note/attachment_ids 空时省略字段。
        let (base, handle) = mock_http_responses(vec![(200, "{}")]);
        let client = test_client(base).with_token("mat_round_token");
        let outcome = client
            .flow_round_conclusion(
                "ws-1",
                "issue-1",
                &FlowRoundFailBody {
                    node_id: String::new(),
                    reason: "failed".into(),
                    bug_ids: vec![],
                    fields: Default::default(),
                    note: String::new(),
                    attachment_ids: Vec::new(),
                },
            )
            .await
            .outcome;
        assert_eq!(outcome, DaemonWriteOutcome::Accepted);
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_str(request_body(&requests[0])).unwrap();
        assert_eq!(body, json!({"reason": "failed", "bug_ids": []}));
        assert!(body.get("fields").is_none());
        assert!(body.get("note").is_none());
        assert!(body.get("attachment_ids").is_none(), "{body}");
    }

    #[tokio::test]
    async fn flow_round_conclusion_maps_write_outcomes() {
        macro_rules! check {
            ($status:expr, $expected:expr) => {{
                let (base, handle) = mock_http_responses(vec![($status, "not json response body")]);
                let client = test_client(base).with_token("mat_round_token");
                let outcome = client
                    .flow_round_conclusion("ws-1", "issue-1", &FlowRoundFailBody::default())
                    .await
                    .outcome;
                assert_eq!(outcome, $expected, "status {}", $status);
                let requests = handle.join().unwrap();
                assert_eq!(requests.len(), 1, "single attempt, no retry");
                assert!(
                    requests[0]
                        .starts_with("POST /api/issues/issue-1/flow/round-conclusion HTTP/1.1\r\n"),
                    "{}",
                    requests[0]
                );
            }};
        }
        check!(200, DaemonWriteOutcome::Accepted);
        for status in [400, 409, 422] {
            check!(status, rejected_conclusion(status));
        }
        check!(500, DaemonWriteOutcome::Unknown);
    }

    #[tokio::test]
    async fn update_issue_blocked_puts_issue_status_and_block_fields() {
        let (base, handle) = mock_http_responses(vec![
            (200, r#"{"issue":{"id":"issue-1"}}"#),
            (200, "{}"),
            (400, "rejected"),
        ]);
        let client = test_client(base).with_token("mat_block_token");

        let outcome = client
            .update_issue_blocked(
                "ws-1",
                "issue-1",
                &BlockIssueBody {
                    node_id: "node-1".into(),
                    status: "blocked".into(),
                    block_category: "issue".into(),
                    block_reason: "waiting on upstream issue".into(),
                    block_issue_id: Some("issue-2".into()),
                },
            )
            .await;
        assert_eq!(outcome, DaemonWriteOutcome::Accepted);

        let outcome = client
            .update_issue_blocked(
                "ws-1",
                "issue-1",
                &BlockIssueBody {
                    node_id: String::new(),
                    status: "blocked".into(),
                    block_category: "other".into(),
                    block_reason: "environment".into(),
                    block_issue_id: None,
                },
            )
            .await;
        assert_eq!(outcome, DaemonWriteOutcome::Accepted);

        let outcome = client
            .update_issue_blocked(
                "ws-1",
                "issue-1",
                &BlockIssueBody {
                    node_id: String::new(),
                    status: "blocked".into(),
                    block_category: "other".into(),
                    block_reason: "bad".into(),
                    block_issue_id: None,
                },
            )
            .await;
        assert_eq!(outcome, DaemonWriteOutcome::Rejected);

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 3);
        for request in &requests {
            assert!(
                request.starts_with("PUT /api/issues/issue-1 HTTP/1.1\r\n"),
                "{request}"
            );
            let lower = request.to_lowercase();
            assert!(
                lower.contains("authorization: bearer mat_block_token"),
                "{request}"
            );
            assert!(!lower.contains("pat-test"), "{request}");
            assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
        }
        let first_body: serde_json::Value =
            serde_json::from_str(request_body(&requests[0])).unwrap();
        assert_eq!(
            first_body,
            json!({
                "node_id": "node-1",
                "status": "blocked",
                "block_category": "issue",
                "block_reason": "waiting on upstream issue",
                "block_issue_id": "issue-2"
            })
        );
        let second_body: serde_json::Value =
            serde_json::from_str(request_body(&requests[1])).unwrap();
        assert_eq!(
            second_body,
            json!({
                "status": "blocked",
                "block_category": "other",
                "block_reason": "environment"
            })
        );
        assert!(second_body.get("block_issue_id").is_none());
    }

    // ===== 云端工作流正式契约：资源写入与核验（2026-12-23 契约补充答复 一.3-一.5） =====

    fn create_bug_body() -> CreateBugBody {
        CreateBugBody {
            kind: "bug".into(),
            title: "示例缺陷条目".into(),
            description: Some("复现步骤……".into()),
            severity: "major".into(),
            found_stage: "test".into(),
            parent_issue_id: "22222222-2222-2222-2222-222222222222".into(),
            attachment_ids: vec!["33333333-3333-3333-3333-333333333333".into()],
            allow_duplicate: true,
        }
    }

    #[tokio::test]
    async fn issue_progress_uses_one_scoped_read_and_keeps_refusals_local() {
        let issue = uuid::Uuid::new_v4();
        let (base, server) =
            mock_http_responses(vec![(200, "{}"), (403, "private"), (401, "private")]);
        let client = test_client(base);
        assert_eq!(
            client.issue_progress_body("ws", issue).await.unwrap(),
            b"{}"
        );
        assert!(matches!(
            client.issue_progress_body("ws", issue).await,
            Err(MulticaError::TaskNotFound)
        ));
        assert!(matches!(
            client.issue_progress_body("ws", issue).await,
            Err(MulticaError::TokenInvalid(_))
        ));
        for request in server.join().unwrap() {
            assert!(request.starts_with(&format!("GET /api/issues/{issue} HTTP/1.1")));
            assert!(request.to_ascii_lowercase().contains("x-workspace-id: ws"));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer pat-test")
            );
        }
    }

    #[tokio::test]
    async fn get_issue_detail_parses_attachments_with_member_headers() {
        let body = r#"{
            "id":"issue-1",
            "workspace_id":"ws-1",
            "status_category":"in_progress",
            "attachments":[
                {
                    "id":"att-1","filename":"report.pdf",
                    "content_type":"application/pdf","size_bytes":20480
                },
                {"id":"att-2","filename":"note.txt","content_type":"text/plain"}
            ]
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, body)]);
        let client = test_client(base).with_token("mat_member_token");
        let detail = client
            .get_issue_detail("ws-1", "issue-1")
            .await
            .expect("detail must parse")
            .expect("issue must exist");

        assert_eq!(detail.id.as_deref(), Some("issue-1"));
        assert_eq!(detail.workspace_id.as_deref(), Some("ws-1"));
        assert_eq!(detail.status_category.as_deref(), Some("in_progress"));
        assert_eq!(detail.attachments.len(), 2);
        assert_eq!(detail.attachments[0].id.as_deref(), Some("att-1"));
        assert_eq!(
            detail.attachments[0].filename.as_deref(),
            Some("report.pdf")
        );
        assert_eq!(
            detail.attachments[0].content_type.as_deref(),
            Some("application/pdf")
        );
        assert_eq!(detail.attachments[1].id.as_deref(), Some("att-2"));
        assert_eq!(detail.attachments[1].filename.as_deref(), Some("note.txt"));

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("GET /api/issues/issue-1 HTTP/1.1\r\n"),
            "{request}"
        );
        let lower = request.to_lowercase();
        assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
        assert!(
            lower.contains("authorization: bearer mat_member_token"),
            "{request}"
        );
        assert!(!lower.contains("pat-test"), "{request}");
        assert!(!lower.contains("x-actor-source"), "{request}");

        // attachments 显式 null 读作空向量（容错保留）。
        let (base, handle) =
            mock_http_responses(vec![(200, r#"{"id":"issue-1","attachments":null}"#)]);
        let detail = test_client(base)
            .get_issue_detail("ws-1", "issue-1")
            .await
            .expect("null attachments must parse")
            .expect("issue must exist");
        assert!(detail.attachments.is_empty());
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn get_issue_detail_maps_contract_statuses() {
        macro_rules! check {
            ($status:expr, $body:expr, $expected:pat) => {{
                let (base, handle) = mock_http_responses(vec![($status, $body)]);
                let result = test_client(base)
                    .with_token("mat_member_token")
                    .get_issue_detail("ws-1", "issue-1")
                    .await;
                let message = format!("{result:?}");
                assert!(matches!(result, $expected), "status {}: {message}", $status);
                assert!(!message.contains("sensitive detail"), "{message}");
                assert!(!message.contains("mat_member_token"), "{message}");
                let requests = handle.join().unwrap();
                assert_eq!(requests.len(), 1, "single attempt, no retry");
                assert!(
                    requests[0].starts_with("GET /api/issues/issue-1 HTTP/1.1\r\n"),
                    "{}",
                    requests[0]
                );
            }};
        }
        check!(404, r#"{"error":"sensitive detail"}"#, Ok(None));
        check!(
            401,
            r#"{"error":"sensitive detail"}"#,
            Err(MulticaError::TokenInvalid(_))
        );
        check!(
            403,
            r#"{"error":"sensitive detail"}"#,
            Err(MulticaError::AuthFailed(_))
        );
        check!(
            500,
            r#"{"error":"sensitive detail"}"#,
            Err(MulticaError::NetworkFailed(_))
        );
        check!(200, "not json", Err(MulticaError::NetworkFailed(_)));
    }

    /// F5: the issue detail lists each node's latest round with the output that landed.
    #[tokio::test]
    async fn get_issue_detail_parses_the_latest_round_and_output_of_every_flow_node() {
        let body = r#"{
            "id":"22222222-2222-4222-8222-222222222222",
            "status":"in_progress",
            "flow":{
                "revision":7,
                "run":{"id":"77777777-7777-4777-8777-777777777777","seq":1,"status":"running"},
                "nodes":[
                    {"id":"n1","key":"dev","name":"开发","round":1,"state":"done","conclusion":"passed",
                     "task":{"id":"aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa","status":"completed","live":false},
                     "output":{"fields":{"report":"33333333-3333-3333-3333-333333333333"},"note":"done"}},
                    {"id":"n2","key":"test","round":2,"state":"dispatched",
                     "task":{"id":"bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb","status":"queued","live":true}}
                ]
            }
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, body)]);
        let detail = test_client(base)
            .get_issue_detail("ws-1", "22222222-2222-4222-8222-222222222222")
            .await
            .expect("detail must parse")
            .expect("issue must exist");
        let nodes = &detail.flow.expect("workflow issue").nodes;
        assert_eq!(nodes.len(), 2);
        let done = &nodes[0];
        assert_eq!(
            (
                done.id.as_deref(),
                done.key.as_deref(),
                done.state.as_str(),
                done.round,
                done.conclusion.as_deref(),
            ),
            (Some("n1"), Some("dev"), "done", Some(1), Some("passed"))
        );
        let output = done.output.as_ref().expect("a finished round has output");
        assert_eq!(
            output.fields.as_ref().unwrap()["report"],
            "33333333-3333-3333-3333-333333333333"
        );
        assert_eq!(output.note.as_deref(), Some("done"));
        // A round still waiting for its executor has neither conclusion nor output.
        assert_eq!(
            (nodes[1].state.as_str(), nodes[1].round),
            ("dispatched", Some(2))
        );
        assert!(nodes[1].conclusion.is_none() && nodes[1].output.is_none());

        let requests = handle.join().unwrap();
        assert!(
            requests[0]
                .starts_with("GET /api/issues/22222222-2222-4222-8222-222222222222 HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );

        // An issue outside any workflow has no flow at all; that is not an error.
        let (base, handle) = mock_http_responses(vec![(200, r#"{"id":"issue-1"}"#)]);
        let detail = test_client(base)
            .get_issue_detail("ws-1", "issue-1")
            .await
            .expect("detail must parse")
            .expect("issue must exist");
        assert!(detail.flow.is_none());
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    // ===== 输入文件下载（E2.4）：任务令牌、跟随 302、流式 =====

    #[tokio::test]
    async fn attachment_download_follows_the_redirect_and_streams_the_body() {
        const ID: &str = "33333333-3333-4333-8333-333333333333";
        // 302 to the re-signed address (a same-site path here), then a body larger than one
        // read buffer.
        let body = "附件正文 attachment body ".repeat(2000);
        let (base, handle) = mock_http_responses(vec![(302, "".to_owned()), (200, body.clone())]);
        let download = test_client(base)
            .with_token("mat_input_token")
            .attachment_download("ws-1", ID)
            .await
            .expect("the attachment body must be returned");
        // The reader blocks, so it is driven from a blocking thread with small buffers.
        let bytes = tokio::task::spawn_blocking(move || {
            let mut download = download;
            let mut bytes = Vec::new();
            let mut buffer = [0_u8; 7];
            loop {
                let read = download.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..read]);
            }
            bytes
        })
        .await
        .unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), body);

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(
            requests[0].starts_with(&format!("GET /api/attachments/{ID}/download HTTP/1.1\r\n")),
            "{}",
            requests[0]
        );
        assert!(
            requests[1].starts_with("GET /unexpected-redirect HTTP/1.1\r\n"),
            "{}",
            requests[1]
        );
        for request in &requests {
            let lower = request.to_lowercase();
            assert!(
                lower.contains("authorization: bearer mat_input_token"),
                "{request}"
            );
            assert!(!lower.contains("pat-test"), "{request}");
        }
    }

    #[tokio::test]
    async fn attachment_download_maps_refusals_and_transport_failures() {
        macro_rules! check {
            ($status:expr, $pattern:pat) => {{
                let (base, handle) =
                    mock_http_responses(vec![($status, r#"{"error":"sensitive detail"}"#)]);
                let error = test_client(base)
                    .attachment_download("ws-1", "att-1")
                    .await
                    .err()
                    .expect("a refused download carries no body");
                let message = format!("{error:?}");
                assert!(matches!(error, $pattern), "{message}");
                assert!(!message.contains("sensitive detail"), "{message}");
                assert_eq!(handle.join().unwrap().len(), 1, "single attempt, no retry");
            }};
        }
        // 404 is the server's answer for a missing and for an invisible attachment alike.
        check!(404, MulticaError::TaskNotFound);
        check!(401, MulticaError::TokenInvalid(_));
        check!(403, MulticaError::AuthFailed(_));
        check!(413, MulticaError::NetworkFailed(_));
        check!(500, MulticaError::NetworkFailed(_));
        // The connection is lost before any status line.
        let (base, handle) = mock_http_responses(vec![(0, "")]);
        assert!(matches!(
            test_client(base).attachment_download("ws-1", "att-1").await,
            Err(MulticaError::NetworkFailed(_))
        ));
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn list_issue_children_parses_rows_with_member_headers() {
        let body = r#"{
            "issues":[
                {"id":"bug-1","status":"todo","status_category":"todo"},
                {"id":"bug-2","status":"done","status_category":"done"}
            ]
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, body)]);
        let children = test_client(base)
            .with_token("mat_member_token")
            .list_issue_children("ws-1", "issue-1")
            .await
            .expect("children must parse");
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].id.as_deref(), Some("bug-1"));
        assert_eq!(children[0].status.as_deref(), Some("todo"));
        assert_eq!(children[0].status_category.as_deref(), Some("todo"));
        assert_eq!(children[1].id.as_deref(), Some("bug-2"));
        assert_eq!(children[1].status.as_deref(), Some("done"));
        assert_eq!(children[1].status_category.as_deref(), Some("done"));

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("GET /api/issues/issue-1/children HTTP/1.1\r\n"),
            "{request}"
        );
        let lower = request.to_lowercase();
        assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
        assert!(
            lower.contains("authorization: bearer mat_member_token"),
            "{request}"
        );
        assert!(!lower.contains("pat-test"), "{request}");
        assert!(!lower.contains("x-actor-source"), "{request}");
    }

    #[tokio::test]
    async fn list_issue_children_treats_null_and_missing_as_empty() {
        for body in [r#"{"issues":null}"#, "{}", r#"{"issues":[]}"#] {
            let (base, handle) = mock_http_responses(vec![(200, body)]);
            let children = test_client(base)
                .list_issue_children("ws-1", "issue-1")
                .await
                .expect("children envelope must parse");
            assert!(children.is_empty(), "body {body}");
            let requests = handle.join().unwrap();
            assert_eq!(requests.len(), 1, "single attempt, no retry");
            assert!(
                requests[0].starts_with("GET /api/issues/issue-1/children HTTP/1.1\r\n"),
                "{}",
                requests[0]
            );
        }
    }

    #[tokio::test]
    async fn list_issue_children_maps_contract_statuses() {
        macro_rules! check {
            ($status:expr, $body:expr, $expected:pat) => {{
                let (base, handle) = mock_http_responses(vec![($status, $body)]);
                let result = test_client(base)
                    .with_token("mat_member_token")
                    .list_issue_children("ws-1", "issue-1")
                    .await;
                let message = format!("{result:?}");
                assert!(matches!(result, $expected), "status {}: {message}", $status);
                assert!(!message.contains("sensitive detail"), "{message}");
                assert!(!message.contains("mat_member_token"), "{message}");
                let requests = handle.join().unwrap();
                assert_eq!(requests.len(), 1, "single attempt, no retry");
                assert!(
                    requests[0].starts_with("GET /api/issues/issue-1/children HTTP/1.1\r\n"),
                    "{}",
                    requests[0]
                );
            }};
        }
        check!(
            404,
            r#"{"error":"sensitive detail"}"#,
            Err(MulticaError::TaskNotFound)
        );
        check!(
            401,
            r#"{"error":"sensitive detail"}"#,
            Err(MulticaError::TokenInvalid(_))
        );
        check!(
            403,
            r#"{"error":"sensitive detail"}"#,
            Err(MulticaError::AuthFailed(_))
        );
        check!(
            500,
            r#"{"error":"sensitive detail"}"#,
            Err(MulticaError::NetworkFailed(_))
        );
        check!(200, "not json", Err(MulticaError::NetworkFailed(_)));
    }

    #[tokio::test]
    async fn create_issue_bug_posts_exact_json_body_and_member_headers() {
        let (base, handle) = mock_http_responses(vec![(
            201,
            r#"{"issue":{"id":"55555555-5555-5555-5555-555555555555"}}"#,
        )]);
        let client = test_client(base).with_token("mat_member_token");
        let outcome = client.create_issue_bug("ws-1", &create_bug_body()).await;
        assert_eq!(
            outcome,
            CreateBugOutcome::Created("55555555-5555-5555-5555-555555555555".into())
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("POST /api/issues HTTP/1.1\r\n"),
            "{request}"
        );
        let lower = request.to_lowercase();
        assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
        assert!(
            lower.contains("authorization: bearer mat_member_token"),
            "{request}"
        );
        assert!(!lower.contains("pat-test"), "{request}");
        assert!(!lower.contains("x-actor-source"), "{request}");
        let body: serde_json::Value = serde_json::from_str(request_body(request)).unwrap();
        assert_eq!(
            body,
            json!({
                "type": "bug",
                "title": "示例缺陷条目",
                "description": "复现步骤……",
                "severity": "major",
                "found_stage": "test",
                "parent_issue_id": "22222222-2222-2222-2222-222222222222",
                "attachment_ids": ["33333333-3333-3333-3333-333333333333"],
                "allow_duplicate": true
            })
        );

        // description=None / attachment_ids 空：两个键均省略。
        let (base, handle) = mock_http_responses(vec![(
            201,
            r#"{"issue":{"id":"55555555-5555-5555-5555-555555555555"}}"#,
        )]);
        let client = test_client(base).with_token("mat_member_token");
        let minimal = CreateBugBody {
            description: None,
            attachment_ids: vec![],
            ..create_bug_body()
        };
        let outcome = client.create_issue_bug("ws-1", &minimal).await;
        assert_eq!(
            outcome,
            CreateBugOutcome::Created("55555555-5555-5555-5555-555555555555".into())
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_str(request_body(&requests[0])).unwrap();
        assert_eq!(
            body,
            json!({
                "type": "bug",
                "title": "示例缺陷条目",
                "severity": "major",
                "found_stage": "test",
                "parent_issue_id": "22222222-2222-2222-2222-222222222222",
                "allow_duplicate": true
            })
        );
        assert!(body.get("description").is_none());
        assert!(body.get("attachment_ids").is_none());
    }

    #[tokio::test]
    async fn create_issue_bug_maps_contract_outcomes() {
        macro_rules! check {
            ($status:expr, $body:expr, $expected:expr) => {{
                let (base, handle) = mock_http_responses(vec![($status, $body)]);
                let client = test_client(base).with_token("mat_member_token");
                let outcome = client.create_issue_bug("ws-1", &create_bug_body()).await;
                assert_eq!(outcome, $expected, "status {}", $status);
                let requests = handle.join().unwrap();
                assert_eq!(requests.len(), 1, "single attempt, no retry");
                let request = &requests[0];
                assert!(
                    request.starts_with("POST /api/issues HTTP/1.1\r\n"),
                    "{request}"
                );
                let lower = request.to_lowercase();
                assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
                assert!(
                    lower.contains("authorization: bearer mat_member_token"),
                    "{request}"
                );
                assert!(!lower.contains("x-actor-source"), "{request}");
            }};
        }
        check!(
            201,
            r#"{"issue":{"id":"55555555-5555-5555-5555-555555555555"}}"#,
            CreateBugOutcome::Created("55555555-5555-5555-5555-555555555555".into())
        );
        check!(
            200,
            r#"{"issue":{"id":"55555555-5555-5555-5555-555555555555"}}"#,
            CreateBugOutcome::Created("55555555-5555-5555-5555-555555555555".into())
        );
        check!(201, r#"{"issue":{}}"#, CreateBugOutcome::Unknown);
        check!(201, r#"{"issue":{"id":""}}"#, CreateBugOutcome::Unknown);
        check!(201, "not json", CreateBugOutcome::Unknown);
        check!(
            409,
            r#"{"code":"active_duplicate_issue","issue":{"id":"66666666-6666-6666-6666-666666666666"}}"#,
            CreateBugOutcome::Duplicate("66666666-6666-6666-6666-666666666666".into())
        );
        check!(
            409,
            r#"{"code":"active_duplicate_issue"}"#,
            CreateBugOutcome::Rejected
        );
        check!(409, "not json", CreateBugOutcome::Rejected);
        check!(
            400,
            r#"{"error":"sensitive detail"}"#,
            CreateBugOutcome::Rejected
        );
        check!(
            401,
            r#"{"error":"sensitive detail"}"#,
            CreateBugOutcome::Rejected
        );
        check!(
            403,
            r#"{"error":"sensitive detail"}"#,
            CreateBugOutcome::Rejected
        );
        check!(
            404,
            r#"{"error":"sensitive detail"}"#,
            CreateBugOutcome::Rejected
        );
        check!(
            422,
            r#"{"error":"sensitive detail"}"#,
            CreateBugOutcome::Rejected
        );
        check!(
            503,
            r#"{"error":"sensitive detail"}"#,
            CreateBugOutcome::Rejected
        );
        check!(
            500,
            r#"{"error":"sensitive detail"}"#,
            CreateBugOutcome::Unknown
        );
        check!(0, "", CreateBugOutcome::Unknown);
    }

    struct TestAsyncReader {
        data: Vec<u8>,
        pos: usize,
    }

    impl tokio::io::AsyncRead for TestAsyncReader {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let available = self.data.len() - self.pos;
            let n = buf.remaining().min(available);
            let start = self.pos;
            buf.put_slice(&self.data[start..start + n]);
            self.pos += n;
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A filed attachment as the client reports it; both links are optional.
    fn uploaded(
        id: &str,
        markdown_url: Option<&str>,
        download_url: Option<&str>,
    ) -> UploadFileOutcome {
        UploadFileOutcome::Confirmed(UploadedAttachment {
            id: id.into(),
            markdown_url: markdown_url.map(str::to_owned),
            download_url: download_url.map(str::to_owned),
        })
    }

    #[tokio::test]
    async fn upload_attachment_stream_posts_same_multipart_body() {
        let payload = b"<html>streamed report</html>".to_vec();
        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"{
                "id":"44444444-4444-4444-4444-444444444444",
                "filename":"stream.html"
            }"#,
        )]);
        let client = test_client(base).with_token("mat_member_token");
        let length = payload.len() as u64;
        let outcome = client
            .upload_attachment_stream(
                "ws-1",
                "issue-2222",
                "stream.html",
                length,
                TestAsyncReader {
                    data: payload,
                    pos: 0,
                },
            )
            .await;
        assert_eq!(
            outcome,
            // No link in the answer: the attachment is filed, without a reference.
            uploaded("44444444-4444-4444-4444-444444444444", None, None)
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("POST /api/upload-file HTTP/1.1\r\n"),
            "{request}"
        );
        let lower = request.to_lowercase();
        assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
        assert!(
            lower.contains("authorization: bearer mat_member_token"),
            "{request}"
        );
        assert!(
            lower.contains("content-type: multipart/form-data; boundary="),
            "{request}"
        );
        // F4: the stable-URL declaration travels with this request alone. It replaces
        // the registration capability list here and never joins it.
        assert_eq!(
            request_header(request, "x-client-capabilities"),
            Some("stable_attachment_urls"),
            "{request}"
        );
        let body = request_body(request);
        assert!(body.contains("name=\"issue_id\""), "{body}");
        assert!(body.contains("issue-2222"), "{body}");
        assert!(
            body.contains("name=\"file\"; filename=\"stream.html\""),
            "{body}"
        );
        assert!(body.contains("<html>streamed report</html>"), "{body}");
        assert!(!body.contains("name=\"task_id\""), "{body}");
    }

    #[tokio::test]
    async fn upload_attachment_stream_sends_empty_file() {
        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"{"id":"55555555-5555-4555-8555-555555555555","filename":"empty.txt"}"#,
        )]);
        let client = test_client(base).with_token("mat_member_token");
        let outcome = client
            .upload_attachment_stream(
                "ws-1",
                "issue-3333",
                "empty.txt",
                0,
                TestAsyncReader {
                    data: Vec::new(),
                    pos: 0,
                },
            )
            .await;
        assert_eq!(
            outcome,
            uploaded("55555555-5555-4555-8555-555555555555", None, None)
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let body = request_body(&requests[0]);
        assert!(
            body.contains("name=\"file\"; filename=\"empty.txt\""),
            "{body}"
        );
        assert!(body.contains("issue-3333"), "{body}");
    }

    #[tokio::test]
    async fn upload_attachment_posts_multipart_with_issue_id_and_file() {
        let (base, handle) = mock_http_responses(vec![(
            200,
            r#"{
                "id":"33333333-3333-3333-3333-333333333333",
                "filename":"report.html",
                "markdown_url":"https://multica.example.invalid/api/attachments/33333333-3333-3333-3333-333333333333/download",
                "download_url":"https://multica.example.invalid/api/attachments/33333333-3333-3333-3333-333333333333/download?signature=short-lived"
            }"#,
        )]);
        let client = test_client(base).with_token("mat_member_token");
        let outcome = client
            .upload_attachment(
                "ws-1",
                "issue-1111",
                "report.html",
                b"<html>report</html>".to_vec(),
            )
            .await;
        // F4: both links come back as answered; the reference is the markdown one.
        assert_eq!(
            outcome,
            uploaded(
                "33333333-3333-3333-3333-333333333333",
                Some(
                    "https://multica.example.invalid/api/attachments/33333333-3333-3333-3333-333333333333/download"
                ),
                Some(
                    "https://multica.example.invalid/api/attachments/33333333-3333-3333-3333-333333333333/download?signature=short-lived"
                ),
            )
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("POST /api/upload-file HTTP/1.1\r\n"),
            "{request}"
        );
        let lower = request.to_lowercase();
        assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
        assert!(
            lower.contains("authorization: bearer mat_member_token"),
            "{request}"
        );
        assert_eq!(
            request_header(request, "x-client-capabilities"),
            Some("stable_attachment_urls"),
            "{request}"
        );
        assert!(
            lower.contains("content-type: multipart/form-data; boundary="),
            "{request}"
        );
        assert!(!lower.contains("pat-test"), "{request}");
        assert!(!lower.contains("x-actor-source"), "{request}");
        let body = request_body(request);
        assert!(body.contains("name=\"issue_id\""), "{body}");
        assert!(body.contains("issue-1111"), "{body}");
        assert!(
            body.contains("name=\"file\"; filename=\"report.html\""),
            "{body}"
        );
        assert!(body.contains("<html>report</html>"), "{body}");
        // The server keeps the type declared on the file part (reference 3.6).
        assert!(body.contains("Content-Type: text/html"), "{body}");
        assert!(!body.contains("name=\"task_id\""), "{body}");
        assert!(!body.contains("name=\"comment_id\""), "{body}");
        assert!(!body.contains("name=\"chat_session_id\""), "{body}");
    }

    #[tokio::test]
    async fn upload_attachment_maps_contract_outcomes() {
        macro_rules! check {
            ($status:expr, $body:expr, $expected:expr) => {{
                let (base, handle) = mock_http_responses(vec![($status, $body)]);
                let client = test_client(base).with_token("mat_member_token");
                let outcome = client
                    .upload_attachment(
                        "ws-1",
                        "issue-1111",
                        "report.html",
                        b"<html>report</html>".to_vec(),
                    )
                    .await;
                assert_eq!(outcome, $expected, "status {}", $status);
                let requests = handle.join().unwrap();
                assert_eq!(requests.len(), 1, "single attempt, no retry");
                let request = &requests[0];
                assert!(
                    request.starts_with("POST /api/upload-file HTTP/1.1\r\n"),
                    "{request}"
                );
                let lower = request.to_lowercase();
                assert!(lower.contains("x-workspace-id: ws-1"), "{request}");
                assert!(
                    lower.contains("authorization: bearer mat_member_token"),
                    "{request}"
                );
                assert!(!lower.contains("x-actor-source"), "{request}");
                // The stable-URL declaration is sent whatever the server answers.
                assert_eq!(
                    request_header(request, "x-client-capabilities"),
                    Some("stable_attachment_urls"),
                    "{request}"
                );
            }};
        }
        check!(
            200,
            r#"{"id":"33333333-3333-3333-3333-333333333333"}"#,
            uploaded("33333333-3333-3333-3333-333333333333", None, None)
        );
        check!(
            200,
            r#"{"id":"","url":"<key>","filename":"report.html"}"#,
            UploadFileOutcome::Rejected
        );
        check!(200, "{}", UploadFileOutcome::Rejected);
        check!(200, "not json", UploadFileOutcome::Unknown);
        check!(
            400,
            r#"{"error":"sensitive detail"}"#,
            UploadFileOutcome::Rejected
        );
        check!(
            401,
            r#"{"error":"sensitive detail"}"#,
            UploadFileOutcome::Rejected
        );
        check!(
            403,
            r#"{"error":"sensitive detail"}"#,
            UploadFileOutcome::Rejected
        );
        check!(
            404,
            r#"{"error":"sensitive detail"}"#,
            UploadFileOutcome::Rejected
        );
        check!(
            422,
            r#"{"error":"sensitive detail"}"#,
            UploadFileOutcome::Rejected
        );
        // A size limit in front of the server refuses the whole request: nothing was stored.
        check!(
            413,
            "<html>413 Request Entity Too Large</html>",
            UploadFileOutcome::Rejected
        );
        check!(
            503,
            r#"{"error":"sensitive detail"}"#,
            UploadFileOutcome::Rejected
        );
        check!(
            500,
            r#"{"error":"sensitive detail"}"#,
            UploadFileOutcome::Unknown
        );
        check!(0, "", UploadFileOutcome::Unknown);
    }

    #[tokio::test]
    async fn upload_attachment_keeps_only_absolute_http_links() {
        // F4：绝对 http(s) 地址可以使用；其它 scheme、协议相对地址、缺失、null、
        // 空串都按没有链接处理。附件本身照常建档。站内路径见循环后的断言。
        const ID: &str = "33333333-3333-3333-3333-333333333333";
        const STABLE: &str = "https://multica.example.invalid/api/attachments/33333333-3333-3333-3333-333333333333/download";
        let cases = [
            (
                json!({"id": ID, "markdown_url": STABLE, "download_url": STABLE}),
                Some(STABLE),
                Some(STABLE),
            ),
            (
                json!({"id": ID, "markdown_url": STABLE}),
                Some(STABLE),
                None,
            ),
            (
                json!({"id": ID, "markdown_url": "ftp://multica.example.invalid/report.pdf"}),
                None,
                None,
            ),
            (
                json!({"id": ID, "markdown_url": "//multica.example.invalid/report.pdf"}),
                None,
                None,
            ),
            (
                json!({"id": ID, "markdown_url": "multica.example.invalid/report.pdf"}),
                None,
                None,
            ),
            (json!({"id": ID, "markdown_url": ""}), None, None),
            (json!({"id": ID, "markdown_url": null}), None, None),
            (json!({"id": ID}), None, None),
        ];
        for (response, markdown_url, download_url) in cases {
            let (base, handle) = mock_http_responses(vec![(200, response.to_string())]);
            let outcome = test_client(base)
                .upload_attachment("ws-1", "issue-1111", "report.pdf", b"%PDF-1.7".to_vec())
                .await;
            assert_eq!(
                outcome,
                uploaded(ID, markdown_url, download_url),
                "{response}"
            );
            assert_eq!(handle.join().unwrap().len(), 1);
        }
        // 服务端未配置公开地址时返回站内路径：按本服务地址补全后才能被引用。
        let (base, handle) = mock_http_responses(vec![(
            200,
            json!({"id": ID, "markdown_url": "/api/attachments/33333333-3333-3333-3333-333333333333/download"})
                .to_string(),
        )]);
        let expected = format!(
            "{}/api/attachments/{ID}/download",
            base.trim_end_matches('/')
        );
        let outcome = test_client(base)
            .upload_attachment("ws-1", "issue-1111", "report.pdf", b"%PDF-1.7".to_vec())
            .await;
        assert_eq!(outcome, uploaded(ID, Some(expected.as_str()), None));
        assert_eq!(handle.join().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn stable_url_declaration_replaces_registration_capabilities_on_the_upload_only() {
        // F4：逐请求头。用带默认能力头的生产 client，证明上传请求上只有这一项声明，
        // 且不改变其它请求携带的注册能力声明。
        let (base, handle) = mock_http_responses(vec![
            (
                200,
                r#"{"id":"33333333-3333-3333-3333-333333333333"}"#.to_owned(),
            ),
            (200, r#"{"status":"ok"}"#.to_owned()),
        ]);
        let client = MulticaClient::new(base, Some("pat-test".into())).unwrap();
        client
            .upload_attachment(
                "ws-1",
                "issue-1111",
                "report.html",
                b"<html>report</html>".to_vec(),
            )
            .await;
        client.verify_pat().await.unwrap();
        fn capabilities(request: &str) -> Vec<&str> {
            request
                .split_once("\r\n\r\n")
                .unwrap()
                .0
                .lines()
                .filter_map(|line| line.split_once(':'))
                .filter(|(key, _)| key.eq_ignore_ascii_case("x-client-capabilities"))
                .map(|(_, value)| value.trim())
                .collect()
        }
        let requests = handle.join().unwrap();
        assert!(requests[0].starts_with("POST /api/upload-file HTTP/1.1\r\n"));
        assert!(requests[1].starts_with("GET /api/me HTTP/1.1\r\n"));
        assert_eq!(capabilities(&requests[0]), ["stable_attachment_urls"]);
        assert_eq!(capabilities(&requests[1]), [EXPECTED_CLIENT_CAPABILITIES]);
    }

    #[tokio::test]
    async fn conclusion_snapshot_body_is_bounded_and_never_read_for_rejected_writes() {
        macro_rules! complete {
            ($base:expr) => {
                test_client($base)
                    .with_token("mat_flow_token")
                    .flow_complete("ws-1", "issue-1", &FlowCompleteBody::default())
                    .await
            };
        }
        // F5：受理时保留响应体原文；空响应体没有可核对的快照。
        for (body, kept) in [
            (
                r#"{"id":"22222222-2222-4222-8222-222222222222","flow":{"revision":7,"nodes":[]}}"#,
                true,
            ),
            ("", false),
        ] {
            let (base, handle) = mock_http_responses(vec![(200, body.to_owned())]);
            let written = complete!(base);
            assert_eq!(written.outcome, DaemonWriteOutcome::Accepted);
            assert_eq!(
                written.body.as_deref(),
                kept.then_some(body.as_bytes()),
                "{} bytes",
                body.len()
            );
            assert_eq!(handle.join().unwrap().len(), 1);
        }
        // 拒绝与结果不明都没有快照可保留。
        for (status, expected) in [
            (400, rejected_conclusion(400)),
            (409, rejected_conclusion(409)),
            (422, rejected_conclusion(422)),
            (500, DaemonWriteOutcome::Unknown),
        ] {
            let (base, handle) =
                mock_http_responses(vec![(status, r#"{"flow":{"nodes":[]}}"#.to_owned())]);
            let written = complete!(base);
            assert_eq!(
                written,
                ConclusionWrite {
                    outcome: expected,
                    body: None,
                },
                "status {status}"
            );
            assert_eq!(handle.join().unwrap().len(), 1);
        }
        // 读取有界：上限直接注入，超过它的响应体整体丢弃。
        for (limit, expected) in [(16_usize, true), (15, false)] {
            let (base, handle) = mock_http_responses(vec![(200, "0123456789abcdef".to_owned())]);
            let client = test_client(base.clone());
            let response = client
                .http
                .get(format!("{}/probe", base))
                .send()
                .await
                .unwrap();
            assert_eq!(response_bytes(response, limit).await.is_some(), expected);
            assert_eq!(handle.join().unwrap().len(), 1);
        }
    }

    // ===== 只读接口字段对齐（2026-12-23 契约补充答复 二.2 / 二.4 / 三.6） =====

    #[tokio::test]
    async fn daemon_projects_parses_actual_envelope_with_status() {
        let body = r#"{
            "workspace_id":"ws-1",
            "projects":[
                {"id":"p1","title":"Project One","status":"active"},
                {"id":"p2","title":null,"status":"archived"}
            ]
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, body)]);
        let projects = test_client(base)
            .daemon_projects("ws-1")
            .await
            .expect("actual projects envelope must parse");
        assert_eq!(projects.len(), 2);
        assert_eq!(projects[0].id, "p1");
        assert_eq!(projects[0].title.as_deref(), Some("Project One"));
        assert_eq!(projects[0].name, None);
        assert_eq!(projects[1].id, "p2");
        assert_eq!(projects[1].title, None);
        assert_eq!(projects[1].name, None);

        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("GET /api/daemon/workspaces/ws-1/projects HTTP/1.1\r\n"),
            "{}",
            requests[0]
        );
    }

    #[tokio::test]
    async fn daemon_release_plans_parses_actual_envelope_full_and_short_page() {
        let full_body = r#"{
            "workspace_id":"ws-1",
            "project_id":"proj-1",
            "next_cursor":"40401:cccccccc-cccc-cccc-cccc-cccccccccccc",
            "plans":[
                {"id":"40401","name":"版本 40401","state":"active"},
                {"id":"9007199254740993","name":null,"state":"archived"}
            ]
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, full_body)]);
        let plans = test_client(base)
            .daemon_release_plans("ws-1", "proj-1", 2, None)
            .await
            .expect("actual release-plans envelope must parse");
        assert_eq!(plans.items.len(), 2);
        assert_eq!(plans.items[0].id, "40401");
        assert_eq!(plans.items[0].name.as_deref(), Some("版本 40401"));
        // 大整数 id 以大整数字符串保真；name=null 行仍保留。
        assert_eq!(plans.items[1].id, "9007199254740993");
        assert_eq!(plans.items[1].name, None);
        assert_eq!(
            plans.next_cursor.as_deref(),
            Some("40401:cccccccc-cccc-cccc-cccc-cccccccccccc")
        );
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("GET /api/daemon/workspaces/ws-1/projects/proj-1/release-plans?"),
            "{request}"
        );
        assert!(request_target(request).contains("limit=2"), "{request}");

        let short_body = r#"{
            "workspace_id":"ws-1",
            "project_id":"proj-1",
            "next_cursor":null,
            "plans":[
                {"id":"40403","name":"版本 40403","state":"active"}
            ]
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, short_body)]);
        let plans = test_client(base)
            .daemon_release_plans("ws-1", "proj-1", 2, Some("40401:cc"))
            .await
            .expect("short page must parse");
        assert_eq!(plans.items.len(), 1);
        assert_eq!(plans.items[0].id, "40403");
        assert_eq!(plans.items[0].name.as_deref(), Some("版本 40403"));
        assert_eq!(plans.next_cursor, None);
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            request_target(&requests[0]).contains("cursor=40401%3Acc"),
            "{}",
            requests[0]
        );
    }

    #[tokio::test]
    async fn daemon_task_preview_uses_handoff_note_only_and_attachment_filename() {
        // A1 启用后线上响应只有 handoff_note（净化值），不再出现 handoff_note_clean。
        let body = r#"{
            "id":"task-1","runtime_id":"rt-1","workspace_id":"ws-1","issue_id":"issue-1",
            "status":"queued",
            "handoff_note":"净化后的交接说明",
            "issue_attachments":[
                {"id":"att-1","filename":"report.pdf","content_type":"application/pdf"}
            ]
        }"#;
        let (base, handle) = mock_http_responses(vec![(200, body)]);
        let task = test_client(base)
            .daemon_task_preview("rt-1", "task-1")
            .await
            .expect("preview with handoff_note only must parse");
        assert_eq!(task.handoff_note.as_deref(), Some("净化后的交接说明"));
        assert_eq!(task.issue_attachments.len(), 1);
        let attachment = &task.issue_attachments[0];
        assert_eq!(attachment["id"], "att-1");
        assert_eq!(attachment["filename"], "report.pdf");
        assert_eq!(attachment["content_type"], "application/pdf");
        assert!(attachment.get("name").is_none());
        assert_eq!(handle.join().unwrap().len(), 1);
    }
}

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

use std::sync::OnceLock;
use std::time::Duration;

use reqwest::{Client, Method, Response, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::multica::error::MulticaError;
use crate::multica::transcript::{TranscriptMessage, UsageRow};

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

/// 执行记录（messages/usage）单次上报超时（秒）。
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
}

const ISSUE_BOARD_PAGE_LIMIT: usize = 200;

/// Lightweight workspace board row. Issue identity and display facts are independent of tasks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BoardIssue {
    pub issue_id: String,
    pub issue_key: Option<String>,
    pub title: String,
    pub status_category: String,
    pub status: String,
    pub status_name: Option<String>,
    pub position: f64,
    pub assignee_type: Option<String>,
    pub assignee_name: Option<String>,
    pub issue_kind: Option<String>,
    pub updated_at: String,
}

#[derive(Deserialize)]
struct IssueBoardPage {
    issues: Vec<BoardIssue>,
    // Required, but may change between requests; never allocate or stop based on total.
    #[serde(rename = "total")]
    _total: u64,
    // Only an explicit null ends the round. Missing is a malformed response.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_cursor: Option<String>,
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

fn daemon_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "x-client-capabilities",
        reqwest::header::HeaderValue::from_static(
            "runtime-assets-skill-v1, runtime-assets-workflow-roles-v1",
        ),
    );
    headers
}

/// 进程级共享的 `reqwest::Client`（连接池/TLS 上下文复用）。
///
/// `reqwest::Client` 内部为 `Arc`：构造昂贵（建连接池 + TLS 上下文）、clone 廉价。官方明确「应创建一次并复用」，
/// 否则每次 `new` → 新连接池 → 旧 client 析构关闭连接 → 下次请求重做 TCP+TLS 握手（弱网下放大失败率）。
/// 故全进程共享一个实例，[`MulticaClient::new`] 取其廉价 clone。用 `OnceLock`（本项目 metrics.rs /
/// view_models.rs 已用同一惯用），零新增依赖。client 级 30s 超时在此设定（liveness 调用再 per-request 缩短）。
///
/// `Client::builder().build()` 在默认设置下实质不会失败（缺失 TLS provider 才会，那是进程级故障，每次 `new`
/// 都会同样失败）——故用 `expect` 在首次初始化时快速失败，而非把不可恢复的构造错误一路包成 `NetworkFailed`。
///
/// [`MulticaClient::new`]: MulticaClient::new
fn shared_http() -> &'static Client {
    static HTTP: OnceLock<Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        let builder = Client::builder().default_headers(daemon_headers());
        // Loopback HTTP tests must not inherit the Windows desktop proxy.
        #[cfg(test)]
        let builder = builder.no_proxy();
        builder
            .timeout(DAEMON_REQUEST_TIMEOUT)
            .build()
            .expect("reqwest client build with default settings must not fail")
    })
}

/// Exact-endpoint transport for workspace board reads.
/// Neither redirects nor protocol NACK retries may issue a second request.
fn single_request_http() -> &'static Client {
    static HTTP: OnceLock<Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        let builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(LIVENESS_TIMEOUT_SECS));
        #[cfg(test)]
        let builder = builder.no_proxy();
        builder
            .build()
            .expect("single-request HTTP client build failed")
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
            .json_send_raw(method, path, workspace_id, body, per_request_timeout)
            .await?;
        map_status(path, response.status())?;
        Ok(response)
    }

    /// Preserve the HTTP status for endpoints with a specific rejection contract.
    async fn json_send_raw<T: Serialize + ?Sized>(
        &self,
        method: Method,
        path: &str,
        workspace_id: Option<&str>,
        body: &T,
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
                .json_send_raw(Method::POST, path, None, report, None)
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

    fn board_url(&self, id: &str) -> Result<url::Url, MulticaError> {
        if id.trim().is_empty() || matches!(id, "." | "..") {
            return Err(MulticaError::InvalidAddress);
        }
        let mut url = url::Url::parse(&self.url("/api/daemon/workspaces"))
            .map_err(|_| MulticaError::InvalidAddress)?;
        url.path_segments_mut()
            .map_err(|_| MulticaError::InvalidAddress)?
            .extend([id, "board"]);
        Ok(url)
    }

    fn issue_pat(&self) -> Result<&str, MulticaError> {
        self.token
            .as_deref()
            .filter(|t| !t.is_empty())
            .ok_or(MulticaError::NotConfigured)
    }

    /// Fetch one complete keyset enumeration. No partially read workspace escapes on error.
    pub async fn issue_board(
        &self,
        workspace_id: &str,
        check: impl Fn() -> Result<(), MulticaError>,
    ) -> Result<Vec<BoardIssue>, MulticaError> {
        let mut url = self.board_url(workspace_id)?;
        url.query_pairs_mut()
            .append_pair("scope", "maling")
            .append_pair("limit", &ISSUE_BOARD_PAGE_LIMIT.to_string());
        let pat = self.issue_pat()?;
        let mut board = Vec::<BoardIssue>::new();
        let mut cursor: Option<String> = None;
        loop {
            check()?;
            let mut request = single_request_http().get(url.clone()).bearer_auth(pat);
            if let Some(id) = cursor.as_deref() {
                request = request.query(&[("cursor", id)]);
            }
            let resp = request
                .send()
                .await
                .map_err(|e| MulticaError::NetworkFailed(e.to_string()))?;
            map_status(url.path(), resp.status())?;
            let page = decode_board_page(url.path(), resp).await?;
            if page.issues.len() > ISSUE_BOARD_PAGE_LIMIT {
                return Err(MulticaError::NetworkFailed(
                    "board page exceeds limit".into(),
                ));
            }
            // The cursor is the last row's immutable ID. Strict order detects duplicates and
            // non-advancing cursors across the entire round without another set of N IDs.
            let mut previous = cursor.as_deref();
            for row in &page.issues {
                let id = row.issue_id.as_str();
                if id.trim().is_empty() || previous.is_some_and(|prev| prev >= id) {
                    return Err(MulticaError::NetworkFailed(
                        "invalid board issue order or identity".into(),
                    ));
                }
                previous = Some(id);
            }
            if page.next_cursor.is_some()
                && (page.issues.is_empty() || page.next_cursor.as_deref() != previous)
            {
                return Err(MulticaError::NetworkFailed(
                    "invalid board next_cursor".into(),
                ));
            }
            board.extend(page.issues);
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(board);
            }
        }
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

    /// `POST /api/daemon/tasks/{tid}/messages` —— 执行记录批量上报。
    ///
    /// **单次尝试、不重试**：协议明确批次原子（整批成功或整批丢弃），且 seq 表上无唯一约束，
    /// 重发同 seq 会产生重复行——失败只能丢，下一批用新 seq 继续。
    /// daemon task 维度接口只用 PAT，不带 `X-Workspace-ID`；空批次由调用方跳过。
    pub async fn post_task_messages(
        &self,
        task_id: &str,
        messages: &[TranscriptMessage],
    ) -> Result<(), MulticaError> {
        let path = format!("/api/daemon/tasks/{task_id}/messages");
        let body = serde_json::json!({ "messages": messages });
        self.json_send(
            Method::POST,
            &path,
            None,
            &body,
            Some(Duration::from_secs(TRANSCRIPT_REQUEST_TIMEOUT_SECS)),
        )
        .await
        .map(|_| ())
    }

    /// `POST /api/daemon/tasks/{tid}/usage` —— token 用量上报。
    ///
    /// 服务端按 `(task_id, provider, model)` **整体替换**，所以 `usage` 必须是该任务截至当前的
    /// 累计总量（可重复上报）。同样单次尝试、不重试，失败由调用方记日志后丢弃。
    pub async fn post_task_usage(
        &self,
        task_id: &str,
        usage: &[UsageRow],
    ) -> Result<(), MulticaError> {
        let path = format!("/api/daemon/tasks/{task_id}/usage");
        let body = serde_json::json!({ "usage": usage });
        self.json_send(
            Method::POST,
            &path,
            None,
            &body,
            Some(Duration::from_secs(TRANSCRIPT_REQUEST_TIMEOUT_SECS)),
        )
        .await
        .map(|_| ())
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

/// A board page requires complete JSON on 200, never a parseable 206 slice.
async fn decode_board_page(path: &str, resp: Response) -> Result<IssueBoardPage, MulticaError> {
    if resp.status() != StatusCode::OK {
        return Err(MulticaError::NetworkFailed(format!(
            "{path}: HTTP {}",
            resp.status()
        )));
    }
    resp.json()
        .await
        .map_err(|e| MulticaError::NetworkFailed(format!("decode {path} failed: {e}")))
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
    use gold_band::dsl::WorkflowDsl;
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
    }

    #[test]
    fn register_response_extracts_runtime_id_from_runtimes() {
        // 心跳和资源同步使用服务端返回的 runtime_id。
        let resp: RegisterResponse =
            serde_json::from_str(r#"{"runtimes":[{"id":"rt-xyz"}]}"#).unwrap();
        assert_eq!(resp.runtimes.len(), 1);
        assert_eq!(resp.runtimes[0].id, "rt-xyz");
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

    fn issue_row(id: &str) -> serde_json::Value {
        json!({"issue_id": id, "issue_key": null, "title": "Title", "status_category": "todo",
               "status": "ready", "status_name": null, "assignee_type": null, "assignee_name": null,
               "issue_kind": null, "position": 1.25, "updated_at": "2026-12-08T00:00:00Z"})
    }

    fn board_page(rows: Vec<serde_json::Value>, total: usize, cursor: Option<&str>) -> String {
        json!({"issues": rows, "total": total, "next_cursor": cursor}).to_string()
    }

    #[tokio::test]
    async fn issue_board_reads_maling_in_200_row_pages() {
        for count in [0_usize, 1, 200, 201, 5000] {
            let pages = count.div_ceil(200).max(1);
            let responses = (0..pages)
                .map(|p| {
                    let end = ((p + 1) * 200).min(count);
                    let rows = (p * 200..end)
                        .map(|i| issue_row(&format!("id-{i:04}")))
                        .collect();
                    let next = (p + 1 < pages).then(|| format!("id-{:04}", end - 1));
                    (200, board_page(rows, count, next.as_deref()))
                })
                .collect();
            let (base, server) = mock_http_with_stats(responses, move |actual_pages, bytes| {
                eprintln!(
                    "issue_board fixture: rows={count} pages={actual_pages} response_bytes={bytes}"
                );
                assert_eq!(actual_pages, pages);
            });
            let client = MulticaClient::new(base, Some("pat-test".into())).unwrap();
            let rows = client.issue_board("team/x", || Ok(())).await.unwrap();
            assert_eq!(rows.len(), count);
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(row.issue_id, format!("id-{i:04}"));
                assert_eq!(row.position, 1.25);
                assert!(row.issue_kind.is_none() && row.assignee_name.is_none());
            }
            let requests = server.join().unwrap();
            assert_eq!(requests.len(), pages);
            for (p, request) in requests.iter().enumerate() {
                let cursor = if p == 0 {
                    String::new()
                } else {
                    format!("&cursor=id-{:04}", p * 200 - 1)
                };
                assert_eq!(
                    request.lines().next().unwrap(),
                    format!(
                        "GET /api/daemon/workspaces/team%2Fx/board?scope=maling&limit=200{cursor} HTTP/1.1"
                    )
                );
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer pat-test\r\n")
                );
            }
        }
    }

    #[tokio::test]
    async fn issue_board_follows_short_page_cursor_even_when_total_changes() {
        let mut assigned = issue_row("z");
        assigned["issue_key"] = json!("GB-9");
        assigned["status_name"] = json!("Ready for review");
        assigned["assignee_type"] = json!("agent");
        assigned["assignee_name"] = json!("Reviewer");
        assigned["issue_kind"] = json!("test");
        let (base, server) = mock_http_responses(vec![
            (200, board_page(vec![issue_row("a&b")], 1, Some("a&b"))),
            (200, board_page(vec![assigned], 3, None)),
        ]);
        let rows = test_client(base)
            .issue_board("ws", || Ok(()))
            .await
            .unwrap();
        assert_eq!(
            rows.iter().map(|r| r.issue_id.as_str()).collect::<Vec<_>>(),
            ["a&b", "z"]
        );
        let row = &rows[1];
        assert_eq!(row.issue_key.as_deref(), Some("GB-9"));
        assert_eq!(row.status_name.as_deref(), Some("Ready for review"));
        assert_eq!(row.assignee_type.as_deref(), Some("agent"));
        assert_eq!(row.assignee_name.as_deref(), Some("Reviewer"));
        assert_eq!(row.issue_kind.as_deref(), Some("test"));
        assert!(server.join().unwrap()[1].starts_with(
            "GET /api/daemon/workspaces/ws/board?scope=maling&limit=200&cursor=a%26b HTTP/1.1"
        ));
    }

    #[tokio::test]
    async fn issue_board_discards_bad_pages_and_starts_next_read_from_scratch() {
        let valid = || board_page(vec![issue_row("a")], 10, Some("a"));
        let mut missing_title = issue_row("b");
        missing_title.as_object_mut().unwrap().remove("title");
        for (status, bad) in [
            (200, json!({"issues":[], "total":0}).to_string()),
            (200, json!({"issues":[], "next_cursor":null}).to_string()),
            (200, json!({"total":0, "next_cursor":null}).to_string()),
            (200, board_page(vec![], 10, Some("b"))),
            (200, board_page(vec![issue_row("b")], 10, Some(""))),
            (200, board_page(vec![issue_row("b")], 10, Some("a"))),
            (200, board_page(vec![issue_row("b")], 10, Some("c"))),
            (200, board_page(vec![issue_row("a")], 10, None)),
            (200, board_page(vec![issue_row("0")], 10, None)),
            (
                200,
                board_page(vec![issue_row("b"), issue_row("b")], 10, None),
            ),
            (200, board_page(vec![missing_title], 10, None)),
            (
                200,
                board_page(
                    (0..201).map(|i| issue_row(&format!("b{i:03}"))).collect(),
                    201,
                    None,
                ),
            ),
            (206, board_page(vec![], 0, None)),
            (200, "not JSON".into()),
            (500, "".into()),
        ] {
            let (base, server) = mock_http_responses(vec![
                (200, valid()),
                (status, bad),
                (200, board_page(vec![], 0, None)),
            ]);
            let client = test_client(base);
            assert!(client.issue_board("ws", || Ok(())).await.is_err());
            assert!(
                client
                    .issue_board("ws", || Ok(()))
                    .await
                    .unwrap()
                    .is_empty()
            );
            let requests = server.join().unwrap();
            assert!(requests[1].contains("&cursor=a "));
            assert_eq!(requests[0].lines().next(), requests[2].lines().next());
        }
    }

    #[tokio::test]
    async fn issue_board_preserves_access_errors() {
        for (status, code) in [
            (401, "multica.token-invalid"),
            (403, "multica.auth-failed"),
            (404, "multica.task-not-found"),
        ] {
            let (base, server) = mock_http_responses(vec![(status, "{}")]);
            assert_eq!(
                test_client(base)
                    .issue_board("w", || Ok(()))
                    .await
                    .unwrap_err()
                    .code(),
                code
            );
            server.join().unwrap();
        }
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
        mock_http_with_stats(responses, |_, _| {})
    }

    fn mock_http_with_stats(
        responses: Vec<(u16, impl AsRef<str> + Send + 'static)>,
        report: impl FnOnce(usize, usize) + Send + 'static,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut requests = Vec::new();
            let mut response_bytes = 0;
            for (status, body) in responses {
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
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
                response_bytes += response.len(); // Actual HTTP/1.1 headers + body written to the socket.
            }
            report(requests.len(), response_bytes);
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

    #[tokio::test]
    async fn post_task_messages_sends_daemon_batch_without_workspace_header() {
        // 契约：daemon task 维度接口、PAT、无 X-Workspace-ID；body 为 {"messages":[...]}，
        // 消息字段按 multica 五种类型序列化（type 改名、None 字段省略）。
        let (base, handle) = mock_http_responses(vec![(200, r#"{"status":"ok"}"#)]);
        let client = test_client(base);
        let mut first = TranscriptMessage::body(
            crate::multica::transcript::model::TYPE_TEXT,
            "hello".to_string(),
        );
        first.seq = 1;
        let mut second =
            TranscriptMessage::tool_use("Bash".into(), serde_json::json!({"command": "ls"}));
        second.seq = 2;
        client
            .post_task_messages("t-1", &[first, second])
            .await
            .expect("messages must be accepted");
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert!(
            request.starts_with("POST /api/daemon/tasks/t-1/messages"),
            "{request}"
        );
        assert!(
            request.contains(r#""messages":[{"seq":1,"type":"text","content":"hello"}"#),
            "{request}"
        );
        assert!(
            request.contains(r#""type":"tool_use","tool":"Bash","input":{"command":"ls"}"#),
            "{request}"
        );
        assert!(
            !request.to_ascii_lowercase().contains("x-workspace-id"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn post_task_usage_sends_cumulative_rows() {
        // 契约：{"usage":[...]}，七字段（含恒为 0 的 cost_usd_ticks → 服务端按费率估算）。
        let (base, handle) = mock_http_responses(vec![(200, r#"{"status":"ok"}"#)]);
        let client = test_client(base);
        let rows = vec![UsageRow {
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            input_tokens: 30,
            output_tokens: 12,
            cache_read_tokens: 4,
            cache_write_tokens: 2,
            cost_usd_ticks: 0,
        }];
        client
            .post_task_usage("t-1", &rows)
            .await
            .expect("usage must be accepted");
        let requests = handle.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].starts_with("POST /api/daemon/tasks/t-1/usage"),
            "{}",
            requests[0]
        );
        assert!(
            requests[0].contains(
                r#""usage":[{"provider":"anthropic","model":"claude-sonnet-5-5","input_tokens":30,"output_tokens":12,"cache_read_tokens":4,"cache_write_tokens":2,"cost_usd_ticks":0}]"#
            ),
            "{}",
            requests[0]
        );
    }

    #[tokio::test]
    async fn post_task_messages_maps_404_to_task_not_found() {
        // 404 = 任务已不可见/无权：由 reporter 据此停止继续上报（不再重试）。
        let (base, handle) = mock_http_responses(vec![(404, r#"{"error":"not found"}"#)]);
        let client = test_client(base);
        let mut message =
            TranscriptMessage::body(crate::multica::transcript::model::TYPE_TEXT, "x".into());
        message.seq = 1;
        let error = client
            .post_task_messages("gone", &[message])
            .await
            .expect_err("404 must surface as TaskNotFound");
        assert!(matches!(error, MulticaError::TaskNotFound), "{error:?}");
        let _ = handle.join();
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
                Some("runtime-assets-skill-v1, runtime-assets-workflow-roles-v1")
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
}

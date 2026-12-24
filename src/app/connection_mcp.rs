//! MCP 连接工具 server（连接→对话 阶段4）。
//!
//! 以内置 streamable-HTTP MCP server 暴露连接工具（list/open/send/read），
//! 供 ACP 适配器（claude-code）驱动 agent 连接操控；密钥永不出应用，agent 不重造 SSH。
//! 本模块固定**工具契约 + JSON-RPC 分发**（进程内可测，无需真实 agent）；HTTP 传输与
//! 桌面接线（`ServerConnectionStore` + `TerminalSessionManager`/`SshSessionManager`）在后续
//! 步骤接入。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use serde_json::{Value, json};

use crate::app::ids::generate_uuid;
use crate::app::{
    App, BoundedTerminalHistory, ConnectionRunLocator, ConnectionSpec, TerminalSessionManager,
    TerminalSessionStatus, TerminalSessionView,
};

/// 注入 `WorkerInvocation.mcp_servers` 时 server name。
pub const CONNECTION_MCP_SERVER_NAME: &str = "gold-band-connections";
pub const CONNECTION_MCP_SERVER_VERSION: &str = "0.1.0";
/// 与 `mcp/mod.rs` 的 MCP 协议版本一致。
pub const CONNECTION_MCP_PROTOCOL_VERSION: &str = "2025-06-18";

const CONNECTION_RUN_TOKEN_PREFIX: &str = "conn-auth-";

/// The listener and the Apps that prepare agent invocations share its
/// process-local grants and MCP session bindings.
#[derive(Clone)]
pub struct ConnectionMcpEndpoint {
    port: u16,
    authorizer: Arc<ConnectionMcpAuthorizer>,
}

impl fmt::Debug for ConnectionMcpEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectionMcpEndpoint")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl ConnectionMcpEndpoint {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            authorizer: Arc::new(ConnectionMcpAuthorizer::default()),
        }
    }

    pub fn server_config(&self, locator: &ConnectionRunLocator) -> Value {
        let token = self.authorizer.token_for_run(locator);
        connection_mcp_server_config(&super::connection_mcp_url(
            self.port,
            &locator.project_id,
            &locator.task_id,
            &locator.run_id,
            &token,
        ))
    }

    pub(super) fn revoke_task(&self, project_id: &str, task_id: &str) {
        self.authorizer.revoke_task(project_id, task_id, None);
    }

    pub(super) fn task_revocation(&self, project_id: &str, task_id: &str) -> impl FnOnce() + use<> {
        let generation = self
            .authorizer
            .with_task_grants(project_id, task_id, |grants| Arc::clone(&grants.generation));
        let authorizer = Arc::clone(&self.authorizer);
        let project_id = project_id.to_owned();
        let task_id = task_id.to_owned();
        move || authorizer.revoke_task(&project_id, &task_id, Some(&generation))
    }
}

struct RunGrant {
    token: String,
    sessions: HashSet<String>,
}

#[derive(Default)]
struct TaskGrants {
    generation: Arc<std::sync::atomic::AtomicBool>,
    runs: HashMap<String, RunGrant>,
}

type ProjectGrants = HashMap<String, TaskGrants>;

#[derive(Default)]
pub(super) struct ConnectionMcpAuthorizer {
    /// Project → Task → Run. Deleting a task drops its grants and session
    /// bindings together, including when a task ID will later be reused.
    grants: Mutex<HashMap<String, ProjectGrants>>,
}

impl ConnectionMcpAuthorizer {
    /// A single get-or-insert keeps the MCP URL stable across concurrent
    /// invocations of the same run.
    pub(super) fn token_for_run(&self, locator: &ConnectionRunLocator) -> String {
        self.with_task_grants(&locator.project_id, &locator.task_id, |grants| {
            grants
                .runs
                .entry(locator.run_id.clone())
                .or_insert_with(|| RunGrant {
                    token: format!("{CONNECTION_RUN_TOKEN_PREFIX}{}", generate_uuid()),
                    sessions: HashSet::new(),
                })
                .token
                .clone()
        })
    }

    fn with_task_grants<T>(
        &self,
        project_id: &str,
        task_id: &str,
        access: impl FnOnce(&mut TaskGrants) -> T,
    ) -> T {
        let mut grants = self
            .grants
            .lock()
            .expect("connection MCP grants lock poisoned");
        let task = grants
            .entry(project_id.to_owned())
            .or_default()
            .entry(task_id.to_owned())
            .or_default();
        access(task)
    }

    pub(super) fn authorize(
        &self,
        token: &str,
        locator: &ConnectionRunLocator,
        session_id: Option<&str>,
    ) -> bool {
        self.with_grant(token, locator, |grant| {
            session_id.is_none_or(|id| grant.sessions.contains(id))
        })
        .unwrap_or(false)
    }

    pub(super) fn bind_session(
        &self,
        token: &str,
        locator: &ConnectionRunLocator,
        session_id: &str,
    ) -> bool {
        self.with_grant(token, locator, |grant| {
            grant.sessions.insert(session_id.to_owned());
        })
        .is_some()
    }

    pub(super) fn close_session(
        &self,
        token: &str,
        locator: &ConnectionRunLocator,
        session_id: &str,
    ) -> bool {
        self.with_grant(token, locator, |grant| grant.sessions.remove(session_id))
            .unwrap_or(false)
    }

    fn with_grant<T>(
        &self,
        token: &str,
        locator: &ConnectionRunLocator,
        access: impl FnOnce(&mut RunGrant) -> T,
    ) -> Option<T> {
        let mut grants = self
            .grants
            .lock()
            .expect("connection MCP grants lock poisoned");
        let grant = grants
            .get_mut(&locator.project_id)?
            .get_mut(&locator.task_id)?
            .runs
            .get_mut(&locator.run_id)?;
        let matches = token.len() == grant.token.len()
            && blake3::hash(token.as_bytes()) == blake3::hash(grant.token.as_bytes());
        matches.then(|| access(grant))
    }

    fn revoke_task(
        &self,
        project_id: &str,
        task_id: &str,
        generation: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) {
        let mut grants = self
            .grants
            .lock()
            .expect("connection MCP grants lock poisoned");
        let Some(project) = grants.get_mut(project_id) else {
            return;
        };
        if let Some(generation) = generation
            && project
                .get(task_id)
                .is_none_or(|task| !Arc::ptr_eq(generation, &task.generation))
        {
            return;
        }
        if let Some(task) = project.remove(task_id) {
            task.generation
                .store(true, std::sync::atomic::Ordering::Release);
        }
        if project.is_empty() {
            grants.remove(project_id);
        }
    }
}

/// Agent 需运行连接工具的运行时。每个操作支撑一个 `tools/call`。
/// 由桌面层基于 `ServerConnectionStore` + `TerminalSessionManager`/`SshSessionManager`
/// 实现；测试用假实现注入。
pub trait ConnectionMcpRuntime: Send {
    fn list_connections(&self) -> Result<Vec<ConnectionSpec>>;
    fn open_connection(
        &mut self,
        connection_id: &str,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> Result<TerminalSessionView>;
    fn send_input(&self, session_id: &str, input: &str) -> Result<()>;
    fn read_output(
        &self,
        session_id: &str,
        from_offset: Option<u64>,
    ) -> Result<ConnectionOutputChunk>;
}

/// `read_output` 的一帧有界输出（复用后端历史视角，不无界；`eof`=true 表示无后续）。
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionOutputChunk {
    pub text: String,
    pub eof: bool,
    /// T13: 本帧结束后的绝对流游标（连续轮询的接续点）。把它作为下一次
    /// `read_output` 的 `fromOffset` 传回即可只读新输出；该游标基于总输出
    /// 字节数，后端缓冲裁剪（超 512KiB）不影响其正确性。
    pub next_offset: u64,
    /// T13: 请求的 `fromOffset` 已早于保留窗口起点（输出被裁剪）——本帧与
    /// 上一次读取之间存在缺口，agent 不应假设输出连续。
    pub trimmed: bool,
    /// 会话已终止时的结构化失败码（如 `terminal.auth-required` / `terminal.ssh-auth-failed`）。
    /// 会话失败后 entry 会被移除、输出历史被清空，若不在此带出原因，agent 只能看到
    /// `eof=true` 而无法区分「OTP 超时」与「连接被拒」。`None` 表示会话仍在或正常结束。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    /// 会话当前状态（`connecting` / `awaiting-auth` / `connected`），随每帧带出——
    /// agent 轮询时无需盲猜「是在等口令」还是「网络慢」。会话已结束时为 `None`
    /// （失败原因见 `errorCode`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// `open_connection` 工具有界等待会话离开 Connecting 的窗口。短于后端
/// `AUTH_PROMPT_TIMEOUT`（120s）：口令等待不计入本窗口（AwaitingAuth 即返回，
/// 由 agent 提醒用户输口令），只覆盖纯网络/握手阶段的等待。
pub const CONNECTION_TOOL_SETTLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// 【P2-1】`opened_sessions` 注册表容量上限。该注册表记录「已打开会话 → 打开时
/// 所用连接」，供解绑断权检查跨请求查询；此前只有 insert 没有任何移除路径，长会话
/// 的桌面进程会无界增长。容量取 128：为死会话的事后 read_output（读最终输出与失败
/// 码）保留足够的容量窗口，同时与 ssh 层 `RECENT_FAILURE_CAPACITY`（64）同一量级。
/// 满员时 open 前优先淘汰已结束会话的条目——活会话受 `MAX_TERMINAL_SESSIONS`（8）
/// 全局上限约束，不可能挤满 128 个条目，因此淘汰永不触及活会话。
const OPENED_SESSIONS_CAPACITY: usize = 128;

/// 命令执行语义：为未以行尾结束的输入补回车（agent 发送即执行）。以 `\r`/`\n`
/// 结尾、或输入本身就是控制字符（如 `\u{3}` 中断堡垒机菜单）时保持原样——
/// 现场事故：agent 发的命令没有行尾，在堡垒机里只「敲了字符没按回车」，永远不会执行。
pub(crate) fn with_exec_newline(input: &str) -> String {
    if input.ends_with('\r') || input.ends_with('\n') {
        return input.to_string();
    }
    // 控制字符结尾（Ctrl+C / Ctrl+D 等裸中断）保持原样，不追加可执行行尾。
    if input
        .as_bytes()
        .last()
        .is_some_and(|last| *last < 0x20 && *last != b'\t')
    {
        return input.to_string();
    }
    format!("{input}\r")
}

/// 有界等待会话离开 `Connecting`，抵达 Connected / AwaitingAuth / 结束。
/// - `Ok(view)`：已到有意义状态，或超时——返回从 manager **现拉**的最新视图。
///   【12】修复：open 时捕获的快照（status=Connecting）是过期的；settle 观察到
///   状态迁移后必须回读 manager，把 Connected/AwaitingAuth 的真实状态交给调用方
///   组织工具结果，否则 agent 拿到的永远是「连接中」。
/// - `Err(code)`：会话从存活表消失（连接失败被清理），`code` 为结构化失败码。
pub(crate) fn settle_terminal_session(
    manager: &Arc<TerminalSessionManager>,
    session_id: &str,
    timeout: std::time::Duration,
) -> std::result::Result<TerminalSessionView, &'static str> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        // Each pass re-reads the manager so the loop both observes the
        // transition and holds the freshest view to return. R3-1: the manager
        // is a bare `Arc` (interior-mutable, `&self` methods) — no outer lock.
        let found = manager
            .list()
            .into_iter()
            .find(|view| view.session_id == session_id);
        match found {
            // 连接成功，或进入口令等待：都是有意义且可行动的状态。
            Some(view)
                if matches!(
                    view.status,
                    TerminalSessionStatus::Connected
                        | TerminalSessionStatus::AwaitingAuth
                        | TerminalSessionStatus::Closed
                ) =>
            {
                return Ok(view);
            }
            // 从存活表消失：连接失败已被清理，带出结构化原因。
            None => {
                let code = manager
                    .recent_failure_code(session_id)
                    .unwrap_or_else(|| super::SshSessionCommandError::ConnectTimeout.code());
                return Err(code);
            }
            Some(view) => {
                // Still connecting: the current view is the timeout path's
                // return value.
                if std::time::Instant::now() >= deadline {
                    return Ok(view);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

/// 结构化工具错误：后端只回 `code`，前端/agent 侧本地化文案，不拼对客文案。
#[derive(Debug, Clone, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ConnectionToolError {
    pub code: &'static str,
    pub message: String,
}

impl ConnectionToolError {
    fn not_owned() -> Self {
        const CODE: &str = "terminal.session-not-owned";
        Self::new(CODE, CODE)
    }

    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<anyhow::Error> for ConnectionToolError {
    fn from(error: anyhow::Error) -> Self {
        match error.downcast::<Self>() {
            Ok(typed) => typed,
            Err(other) => {
                let code = other
                    .downcast_ref::<super::ServerConnectionCommandError>()
                    .map(super::ServerConnectionCommandError::code)
                    .or_else(|| {
                        other
                            .downcast_ref::<super::SshSessionCommandError>()
                            .map(super::SshSessionCommandError::code)
                    })
                    .or_else(|| {
                        other
                            .downcast_ref::<super::TerminalSessionCommandError>()
                            .map(super::TerminalSessionCommandError::code)
                    })
                    .unwrap_or("tool.internal");
                Self::new(code, format!("{other:#}"))
            }
        }
    }
}

/// `tools/list` 仅暴露连接使用能力，断开由用户在终端操作。
pub fn connection_tools_schema() -> Vec<Value> {
    vec![
        tool(
            "list_connections",
            "列出当前对话绑定的可连接服务器（非密钥 spec）。",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        ),
        tool(
            "open_connection",
            "优先复用当前对话中该连接的远程 shell，返回 sessionId 和当前状态。先读屏确认上下文，任务结束保留连接，由用户断开。",
            json!({
                "type": "object",
                "properties": {
                    "connectionId": { "type": "string" },
                    "cols": { "type": "integer", "minimum": 1 },
                    "rows": { "type": "integer", "minimum": 1 },
                },
                "required": ["connectionId"],
                "additionalProperties": false,
            }),
        ),
        tool(
            "send_input",
            "向已打开会话发送输入并执行（自动追加回车；以回车/换行结尾或控制字符则原样发送）。会话已结束时返回结构化失败码。",
            json!({
                "type": "object",
                "properties": {
                    "sessionId": { "type": "string" },
                    "input": { "type": "string" },
                },
                "required": ["sessionId", "input"],
                "additionalProperties": false,
            }),
        ),
        tool(
            "read_output",
            "读取会话自 fromOffset（绝对字节游标）起的新输出（有界帧），返回 nextOffset 作为下一次轮询的接续点；trimmed=true 表示请求游标早于保留窗口、存在缺口。附带会话状态（connecting/awaiting-auth/connected）。awaiting-auth 表示正在等待用户输入动态口令（Gold Band 已向用户给出输入框）。",
            json!({
                "type": "object",
                "properties": {
                    "sessionId": { "type": "string" },
                    "fromOffset": { "type": "integer", "minimum": 0 },
                },
                "required": ["sessionId"],
                "additionalProperties": false,
            }),
        ),
    ]
}

fn tool(name: &str, description: &str, input_schema: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": input_schema })
}

/// 分发 `tools/call`，返回 `{"content":[...], "isError":false}` 的 `result`。
pub fn handle_tools_call(
    runtime: &mut dyn ConnectionMcpRuntime,
    name: &str,
    arguments: &Value,
) -> std::result::Result<Value, ConnectionToolError> {
    Ok(match name {
        "list_connections" => {
            let specs = runtime
                .list_connections()
                .map_err(ConnectionToolError::from)?;
            json_result(serde_json::to_string(&specs).unwrap_or_else(|_| "[]".to_string()))
        }
        "open_connection" => {
            let id = required_string(arguments, "connectionId")?;
            let cols = optional_u64(arguments, "cols")?.and_then(|v| u16::try_from(v).ok());
            let rows = optional_u64(arguments, "rows")?.and_then(|v| u16::try_from(v).ok());
            let view = runtime
                .open_connection(id, cols, rows)
                .map_err(ConnectionToolError::from)?;
            // Status-conditional guidance so the agent knows what to do next
            // (the desktop already surfaced an OTP input box for the user, or
            // the agent should start driving the shell).
            let note = match view.status {
                TerminalSessionStatus::AwaitingAuth => Some(
                    "The session is waiting for the one-time passphrase. Gold Band has already surfaced a passphrase input box to the user (in the conversation when this tool opened the session, otherwise over the terminal panel); do NOT ask the user for the passphrase and do NOT send it via send_input. Just tell the user a passphrase is required and poll read_output until the status is connected. If it fails (auth timeout), open_connection can be retried with a fresh code.",
                ),
                TerminalSessionStatus::Connecting => {
                    Some("The session is still connecting; poll read_output to check progress.")
                }
                TerminalSessionStatus::Closed => Some(
                    "The session closed immediately after opening; report the failure code to the user.",
                ),
                TerminalSessionStatus::Connected => None,
            };
            let payload = match note {
                Some(note) => json!({ "session": view, "note": note }),
                None => json!(view),
            };
            json_result(payload.to_string())
        }
        "send_input" => {
            let session_id = required_string(arguments, "sessionId")?;
            let input = required_string(arguments, "input")?;
            runtime
                .send_input(session_id, input)
                .map_err(ConnectionToolError::from)?;
            json_result("ok".to_string())
        }
        "read_output" => {
            let session_id = required_string(arguments, "sessionId")?;
            let from_offset = optional_u64(arguments, "fromOffset")?;
            let chunk = runtime
                .read_output(session_id, from_offset)
                .map_err(ConnectionToolError::from)?;
            json_result(serde_json::to_string(&chunk).unwrap_or_else(|_| "{}".to_string()))
        }
        _ => {
            return Err(ConnectionToolError::new(
                "tool.not-found",
                format!("unknown tool `{name}`"),
            ));
        }
    })
}

/// MCP JSON-RPC 入口：`initialize` / `tools/list` / `tools/call` / notifications。
/// notification（无 id）返回 `Value::Null`（fire-and-forget）。
pub fn handle_jsonrpc(request: &Value, runtime: &mut dyn ConnectionMcpRuntime) -> Value {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("notifications/") {
        return Value::Null;
    }
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": CONNECTION_MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": CONNECTION_MCP_SERVER_NAME,
                    "version": CONNECTION_MCP_SERVER_VERSION,
                },
            },
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": connection_tools_schema() },
        }),
        "tools/call" => {
            let name = request
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let arguments = request
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match handle_tools_call(runtime, name, &arguments) {
                Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32000,
                        "message": err.message,
                        "data": { "code": err.code },
                    },
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": "method not found" },
        }),
    }
}

/// 构建注入 `WorkerInvocation.mcp_servers` 的连接 server 配置（streamable-HTTP）。
/// `headers: []` 必须显式携带：ACP SDK 的 `session/new` 参数校验会**静默丢弃**缺
/// `headers` 的 http 条目（现场事故：内置 server 带 `headers: []` 正常注册，本
/// server 缺失该字段导致 agent 侧工具从未出现）。空数组即「无附加头」，语义安全。
pub fn connection_mcp_server_config(url: &str) -> Value {
    json!({
        "type": "http",
        "name": CONNECTION_MCP_SERVER_NAME,
        "url": url,
        "headers": [],
    })
}

fn json_result(text: String) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": false })
}

#[derive(Clone, Default)]
struct RunOwner {
    scope_key: Option<String>,
    task_uuid: Option<String>,
    run_uuid: Option<String>,
    revoked: Arc<std::sync::atomic::AtomicBool>,
}

struct OpenedSession {
    owner: RunOwner,
    spec: ConnectionSpec,
}

// Match workspaceRootKey in web/src/lib/workspace-root.ts without resolving symlinks.
fn terminal_root_key(project: &str, tree: Option<&str>) -> String {
    let Some(tree) = tree.filter(|p| !p.trim().is_empty()) else {
        return format!("{project}\0__main__");
    };
    let path = tree.replace('\\', "/");
    let path = if path
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("//?/unc/"))
    {
        format!("//{}", &path[8..])
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_owned()
    };
    let path = path.trim_end_matches('/');
    if path.starts_with("//") || path.as_bytes().get(1..3) == Some(b":/") {
        format!("{project}\0{}", path.to_lowercase())
    } else {
        format!("{project}\0{path}")
    }
}

#[test]
fn terminal_scope_matches_workspace_root() {
    assert_eq!(terminal_root_key("A", None), "A\0__main__");
    assert_eq!(
        terminal_root_key("A", Some(r"D:\Repo\Tree\")),
        "A\0d:/repo/tree"
    );
    assert_eq!(terminal_root_key("B", Some("/Repo/Tree/")), "B\0/Repo/Tree");
    assert_eq!(
        terminal_root_key("B", Some(r"\\?\UNC\Host\Share\Tree")),
        "B\0//host/share/tree"
    );
}

impl RunOwner {
    fn check(&self) -> Result<()> {
        if self.revoked.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ConnectionToolError::not_owned().into());
        }
        Ok(())
    }
    fn owns(&self, entry: &OpenedSession) -> bool {
        Arc::ptr_eq(&self.revoked, &entry.owner.revoked)
            && self.scope_key == entry.owner.scope_key
            && self.task_uuid == entry.owner.task_uuid
            && self.run_uuid == entry.owner.run_uuid
            && self.check().is_ok()
    }
    fn opened(&self, spec: ConnectionSpec) -> OpenedSession {
        OpenedSession {
            owner: self.clone(),
            spec,
        }
    }
}

/// 桌面层 `ConnectionMcpRuntime`：把连接工具接到 `App`（连接解析与凭据）+
/// 共享 `TerminalSessionManager`（会话 open/write/close）+ 后端输出历史。
/// 供进程内 MCP server 工具直接调用；会话与用户 UI 共享同一 manager（可审阅/接管）。
pub struct AppConnectionMcpRuntime {
    owner: RunOwner,
    snapshot: Arc<super::server_connections::ConnectionSnapshot>,
    app: App,
    /// 绑定到该对话的连接（`RunState.connection_specs`）；只有它们可被打开。
    bound_specs: Vec<ConnectionSpec>,
    /// R3-1：裸 `Arc`——manager 全部状态 interior-mutable、方法全 `&self`，
    /// 外层 `Mutex` 只会把慢 teardown（Windows ConPTY 秒级冻结）串行化到所有
    /// 会话操作上。
    manager: Arc<TerminalSessionManager>,
    history: Arc<Mutex<HashMap<String, BoundedTerminalHistory>>>,
    /// 【01】本 run 已打开的会话 → 打开时的非敏感连接快照。与 factory 共享
    /// （`Arc<Mutex<…>>`），跨请求存活：会话生命周期长于单个 HTTP 请求的 runtime，
    /// 解绑断权检查要能查到「这个会话是谁开的」。
    opened_sessions: Arc<Mutex<HashMap<String, OpenedSession>>>,
    /// 发起本次调用的对话 run。打开会话时写入会话条目，口令提示据此把输入界面
    /// 路由回该对话（会话内输入框），而不是终端面板弹窗。
    origin: ConnectionRunLocator,
}

impl AppConnectionMcpRuntime {
    // Recheck at both side-effect boundaries, never on output polling.
    fn checked_target(
        &self,
        bound: &ConnectionSpec,
    ) -> Result<super::server_connections::ConnectionRoute> {
        self.owner.check()?;
        let route = self
            .snapshot
            .load(&self.app)?
            .route(&bound.id)
            .context("connection lookup failed")?;
        let target = &route.target;
        if &route.spec() != bound {
            return Err(ConnectionToolError::new(
                "connection.config-changed",
                format!(
                    "{}:{} -> {}:{}; re-attach the connection before use",
                    bound.host, bound.port, target.host, target.port
                ),
            )
            .into());
        }
        Ok(route)
    }

    pub fn new(
        app: App,
        bound_specs: Vec<ConnectionSpec>,
        manager: Arc<TerminalSessionManager>,
        history: Arc<Mutex<HashMap<String, BoundedTerminalHistory>>>,
        origin: ConnectionRunLocator,
    ) -> Self {
        Self::with_opened_sessions(
            app,
            bound_specs,
            manager,
            history,
            Arc::new(Mutex::new(HashMap::new())),
            origin,
            RunOwner::default(),
            Default::default(),
        )
    }

    /// 【01】`opened_sessions` 由调用方（factory / 测试 harness）提供并与其它
    /// runtime 实例共享：runtime 是每请求现建的，会话注册表必须跨请求存活。
    #[allow(clippy::too_many_arguments)]
    fn with_opened_sessions(
        app: App,
        bound_specs: Vec<ConnectionSpec>,
        manager: Arc<TerminalSessionManager>,
        history: Arc<Mutex<HashMap<String, BoundedTerminalHistory>>>,
        opened_sessions: Arc<Mutex<HashMap<String, OpenedSession>>>,
        origin: ConnectionRunLocator,
        owner: RunOwner,
        snapshot: Arc<super::server_connections::ConnectionSnapshot>,
    ) -> Self {
        Self {
            owner,
            snapshot,
            app,
            bound_specs,
            manager,
            history,
            opened_sessions,
            origin,
        }
    }

    #[cfg(test)]
    fn session_is_open(&self, session_id: &str) -> bool {
        self.manager.list().iter().any(|view| {
            view.session_id == session_id && view.status != TerminalSessionStatus::Closed
        })
    }

    /// 【P2-1】Bounds the shared opened-sessions registry. Insert-only growth
    /// was the review finding: long-lived desktop processes accumulated one
    /// entry per tool-opened session forever. When the registry is full, the
    /// next `open_connection` first evicts entries for sessions that have
    /// already ended — they only serve the post-mortem read path, so dropping
    /// the oldest dead entries keeps recent post-mortems available while
    /// bounding memory. Live sessions are never evicted: they are capped by
    /// `MAX_TERMINAL_SESSIONS` (8), far below this capacity.
    fn evict_ended_opened_sessions(&self) {
        let Ok(mut registry) = self.opened_sessions.lock() else {
            // P2-2: sweep is best-effort, but the permanent-poisoned state
            // behind it must stay observable.
            tracing::warn!(
                target: "gold_band::app::connection_mcp",
                "opened-sessions registry lock poisoned; capacity sweep skipped"
            );
            return;
        };
        self.sweep_registry(&mut registry);
    }

    fn sweep_registry(&self, registry: &mut HashMap<String, OpenedSession>) {
        if registry.len() < OPENED_SESSIONS_CAPACITY {
            return;
        }
        let ended = self.ended_opened_session_ids(registry);
        // `HashMap` iteration order is unspecified, so this is not a
        // strict LRU — dropping dead entries until the registry fits
        // just closes their post-mortem windows. Live sessions are
        // never in `ended`.
        for session_id in ended {
            if registry.len() < OPENED_SESSIONS_CAPACITY / 2 {
                break;
            }
            registry.remove(&session_id);
        }
    }

    /// R3-2 (review round 3): the registry entries whose sessions have ENDED.
    /// The live set must match `session_is_open`'s definition — a session that
    /// ended (explicitly closed OR failed OR naturally exited) still appears
    /// in `manager.list()` when its entry lingers with `status: Closed`
    /// (remote natural exits keep the entry, only flipping status), so a bare
    /// id-membership check treats it as alive and its registry entry is never
    /// swept. Filtering by `status != TerminalSessionStatus::Closed` aligns
    /// the sweep with the ownership/read paths.
    ///
    /// Split out of the sweep so the JUDGEMENT is testable deterministically:
    /// the sweep's eviction order is HashMap-random, which makes "was this
    /// specific dead entry removed?" unassertable in a single pass.
    /// R3-1: no manager lock — the manager is interior-mutable, so the
    /// caller's registry guard is the only lock in play.
    fn ended_opened_session_ids(&self, registry: &HashMap<String, OpenedSession>) -> Vec<String> {
        // Materialize the views first: `live` borrows `&str` slices out of
        // them, so the Vec must outlive the set (E0716).
        let views = self.manager.list();
        let live: std::collections::HashSet<&str> = views
            .iter()
            .filter(|view| view.status != TerminalSessionStatus::Closed)
            .map(|view| view.session_id.as_str())
            .collect();
        registry
            .keys()
            .filter(|session_id| !live.contains(session_id.as_str()))
            .cloned()
            .collect()
    }

    /// T03 ownership check: a connection-tool session is only operable by the
    /// run that opened it, THROUGH the connection it was opened from. The
    /// session view's `origin` records the opening run; user-manually-opened
    /// terminals carry `origin: None` and are never reachable from the tools.
    /// 【01】On top of the origin check, the connection the session was opened
    /// from must still be bound to the run (`run.connection_specs`): unbinding
    /// mid-conversation revokes access immediately — send/read on the
    /// still-live session all fail with the same non-leaking error as an
    /// unknown session; re-binding restores access. Anything else is a
    /// structured rejection — cross-run access, takeover of user sessions, and
    /// dangling session ids all fail the same way so callers cannot probe
    /// which ids exist.
    ///
    /// 【P2-4】Revocation granularity: `bound_specs` is the snapshot
    /// `build_for_run` took at request start, so an unbind that lands while a
    /// request is already in flight (worst case the 30s `settle` window of an
    /// `open_connection`) is only enforced by the NEXT request — the in-flight
    /// one still completes and may return an operable session. This is an
    /// accepted design constraint, not an oversight: closing it would mean
    /// re-reading durable specs (one `read_json`) per tool call or polling
    /// bindings inside the settle loop, both traded against per-request
    /// consistency that the rest of the runtime already assumes. Revisit if
    /// the 30s exposure ever matters in practice; tighten then, with a test
    /// asserting per-round rechecks.
    fn ensure_session_owned(
        &self,
        session_id: &str,
    ) -> Result<(&ConnectionSpec, Option<TerminalSessionStatus>)> {
        // 【01】The opening connection must still be bound. Looked up through
        // the shared opened-sessions registry so the check survives the
        // per-request runtime rebuild.
        let bound = {
            let registry = self
                .opened_sessions
                .lock()
                .map_err(|_| anyhow!("opened-sessions lock poisoned"))?;
            registry
                .get(session_id)
                .filter(|entry| self.owner.owns(entry))
                .and_then(|opened| self.bound_specs.iter().find(|spec| *spec == &opened.spec))
        };
        let Some(bound) = bound else {
            // Same error as an unknown session: unbinding must be
            // indistinguishable from the session never having existed, so the
            // rejection does not leak which ids are (or were) real.
            return Err(ConnectionToolError::not_owned().into());
        };
        // R3-1: no outer manager lock — direct `&self` calls.
        // Closed entries remain readable by their owner for final output and errors.
        if let Some(view) = self
            .manager
            .list()
            .into_iter()
            .find(|view| view.session_id == session_id)
        {
            if view.origin.as_ref() != Some(&self.origin) {
                return Err(ConnectionToolError::not_owned().into());
            }
            return Ok((bound, Some(view.status)));
        }
        // A closed / failed session has left the live map, but its final output
        // and failure code are exactly what the opening run still needs to
        // read — ownership recorded at open time outlives the entry.
        if self
            .manager
            .ended_session_origin_matches(session_id, &self.origin)
        {
            Ok((bound, None))
        } else {
            // Deliberately the same error as an unknown session: do not leak
            // whether the id exists but belongs to someone else.
            Err(ConnectionToolError::not_owned().into())
        }
    }
}

/// 每次 HTTP 请求按 `(taskId, runId)` 现读 `run.connection_specs` 并构建一个新的
/// [`AppConnectionMcpRuntime`]。`AppConnectionMcpRuntime` 本身无跨调用状态——会话状态
/// 全部活在共享的 `manager`/`history`（desktop 单例），绑定集合每次现读也天然正确
/// （绑定变化立即生效）——所以按请求现建 runtime 既简单又和「全局单端点、按 run 现读
/// 绑定」的设计一致：天然支持多对话并发、互不干扰，无需为每个 run 维护独立 runtime
/// 生命周期。
pub struct ConnectionMcpRuntimeFactory {
    snapshot: Arc<super::server_connections::ConnectionSnapshot>,
    app: App,
    /// R3-1: bare `Arc` — interior-mutable manager, no outer lock.
    manager: Arc<TerminalSessionManager>,
    history: Arc<Mutex<HashMap<String, BoundedTerminalHistory>>>,
    /// 【01】所有 run 共享的「已打开会话 → 打开时所用连接」注册表。runtime 每
    /// 请求现建，但会话跨请求存活，解绑断权检查必须能跨请求查到归属。
    opened_sessions: Arc<Mutex<HashMap<String, OpenedSession>>>,
    endpoint: ConnectionMcpEndpoint,
    /// Resolves a URL `projectId` to the workspace-scoped paths that own the
    /// run's data. Runs live under per-workspace data dirs
    /// (`~/<data>/projects/<workspace-project-id>/…`), so the endpoint — built
    /// on the global app — cannot find them without this resolver (field
    /// incident: initialize answered 400 "failed to load run" for every
    /// conversation workspace, so agents never got the tools).
    workspace_paths_resolver:
        Arc<dyn Fn(&str) -> Result<crate::storage::GoldBandPaths> + Send + Sync>,
}

impl ConnectionMcpRuntimeFactory {
    pub fn new(
        endpoint: ConnectionMcpEndpoint,
        app: App,
        manager: Arc<TerminalSessionManager>,
        history: Arc<Mutex<HashMap<String, BoundedTerminalHistory>>>,
        workspace_paths_resolver: Arc<
            dyn Fn(&str) -> Result<crate::storage::GoldBandPaths> + Send + Sync,
        >,
    ) -> Self {
        Self {
            endpoint,
            app,
            manager,
            history,
            opened_sessions: Arc::new(Mutex::new(HashMap::new())),
            snapshot: Default::default(),
            workspace_paths_resolver,
        }
    }

    pub(super) fn authorizer(&self) -> &ConnectionMcpAuthorizer {
        &self.endpoint.authorizer
    }

    /// 现读 `run.connection_specs`，构建该 run 作用域的 runtime。连接解析走基础
    /// App（用户级凭据/连接存储，工作区无关）；run 数据经 resolver 定位到该工作区。
    /// run 不存在或读取失败时返回错误（调用方映射为 HTTP 400/404，不崩溃）。
    pub fn build_for_run(
        &self,
        project_id: &str,
        task_id: &str,
        run_id: &str,
    ) -> Result<AppConnectionMcpRuntime> {
        let revoked = self
            .authorizer()
            .with_task_grants(project_id, task_id, |task| task.generation.clone());
        let paths = (self.workspace_paths_resolver)(project_id)
            .with_context(|| format!("failed to resolve workspace for project `{project_id}`"))?;
        let run: crate::runtime::RunState =
            crate::storage::read_json(&paths.run_file(task_id, run_id))
                .with_context(|| format!("failed to load run `{task_id}/{run_id}`"))?;
        Ok(AppConnectionMcpRuntime::with_opened_sessions(
            self.app.clone_for_background(),
            run.connection_specs,
            Arc::clone(&self.manager),
            Arc::clone(&self.history),
            Arc::clone(&self.opened_sessions),
            ConnectionRunLocator {
                project_id: project_id.to_string(),
                task_id: task_id.to_string(),
                run_id: run_id.to_string(),
            },
            RunOwner {
                scope_key: Some(terminal_root_key(
                    project_id,
                    run.worktree.as_ref().map(|w| w.path.as_str()),
                )),
                task_uuid: run.task_uuid,
                run_uuid: run.uuid,
                revoked,
            },
            self.snapshot.clone(),
        ))
    }
}

impl ConnectionMcpRuntime for AppConnectionMcpRuntime {
    fn list_connections(&self) -> Result<Vec<ConnectionSpec>> {
        Ok(self.bound_specs.clone())
    }

    fn open_connection(
        &mut self,
        connection_id: &str,
        _cols: Option<u16>,
        _rows: Option<u16>,
    ) -> Result<TerminalSessionView> {
        // 会话级作用域：只能打开绑定到该对话的连接。
        let Some(bound) = self
            .bound_specs
            .iter()
            .find(|spec| spec.id == connection_id)
        else {
            return Err(super::ServerConnectionCommandError::NotFound.into());
        };
        // T04 snapshot consistency: the binding recorded what the conversation
        // was shown; the live store may have changed host/port/user/jump since.
        // Never silently dial the new target — reject with a structured error
        // so the agent tells the user to re-confirm or re-attach the
        // connection (display must match the dialed target).
        let target = self.checked_target(bound)?;
        // The factory shares this registry across per-request runtimes. Only
        // live terminals are candidates; ended entries serve final reads only.
        let reusable = |registry: &HashMap<String, OpenedSession>| {
            self.manager.list().into_iter().find(|view| {
                view.origin.as_ref() == Some(&self.origin)
                    && matches!(
                        view.status,
                        TerminalSessionStatus::Connected
                            | TerminalSessionStatus::Connecting
                            | TerminalSessionStatus::AwaitingAuth
                    )
                    && registry
                        .get(&view.session_id)
                        .is_some_and(|entry| self.owner.owns(entry) && &entry.spec == bound)
            })
        };
        let lock = || {
            self.opened_sessions
                .lock()
                .map_err(|_| anyhow!("opened-sessions lock poisoned"))
        };
        {
            let registry = lock()?;
            if let Some(view) = reusable(&registry) {
                return Ok(view);
            }
        }
        // Never consult the keychain under the registry lock or on a hit.
        let mut request = self
            .app
            .resolve_ssh_target(target)?
            .with_origin(self.origin.clone());
        request.scope_key = self.owner.scope_key.clone();
        let view = {
            let mut registry = lock()?;
            self.owner.check()?;
            if let Some(view) = reusable(&registry) {
                return Ok(view);
            }
            self.sweep_registry(&mut registry);
            // open_remote registers Connecting synchronously and spawns the SSH
            // exchange. Publish before unlocking; settle outside the lock.
            let view = self
                .manager
                .open_remote(request)
                .with_context(|| format!("open_connection `{connection_id}` failed"))?;
            registry.insert(view.session_id.clone(), self.owner.opened(bound.clone()));
            view
        };
        // 有界等待首个有意义状态（连接成功 / 等待口令 / 失败），让工具结果对 agent
        // 可行动：Connecting 直接返回会让 agent 无从知晓该提醒用户输 OTP 还是轮询。
        let settled = settle_terminal_session(
            &self.manager,
            &view.session_id,
            CONNECTION_TOOL_SETTLE_TIMEOUT,
        );
        self.owner.check()?;
        match settled {
            // Connected / AwaitingAuth：settle 已回读 manager，返回最新视图
            // （状态由调用方转成指引），不用 open 时的过期快照。
            Ok(fresh_view) => {
                // 【15】Best-effort record in the recent-connections history so
                // the UI's「最近连接」includes agent-driven opens. A failure
                // here must never fail an already-successful open.
                // 【P3-7】Record timing tightened: only a settled meaningful
                // state (Connected / AwaitingAuth) is recorded. The Ok branch
                // of `settle_terminal_session` also covers a settle-timeout
                // that leaves the session stuck in Connecting and a session
                // that closed immediately — both would have written a
                // "recent connection" the user never successfully reached,
                // rendered as a working reconnect button. AwaitingAuth still
                // records (the host was reached; auth is a user action).
                let record_worthy = fresh_view.status == TerminalSessionStatus::Connected
                    || fresh_view.status == TerminalSessionStatus::AwaitingAuth;
                if record_worthy {
                    let _ = self.app.record_recent_connection(
                        Some(connection_id),
                        &bound.host,
                        &bound.username,
                        bound.env,
                    );
                }
                Ok(fresh_view)
            }
            // Failed：把结构化失败码作为工具错误抛给 agent（如 terminal.auth-required）。
            Err(failure_code) => {
                // C4-5（评审 round 4）：a FAILED open is exactly the residue the
                // capacity sweep exists to collect — the registry entry was
                // inserted before the settle and nothing else would ever evict
                // it (the sweep otherwise only runs after a SUCCESSFUL open, so
                // a run that keeps failing never triggers collection).
                self.evict_ended_opened_sessions();
                Err(ConnectionToolError::new(failure_code, failure_code).into())
            }
        }
    }

    fn send_input(&self, session_id: &str, input: &str) -> Result<()> {
        // T03: only the opening run may write to a session.
        let (bound, _) = self.ensure_session_owned(session_id)?;
        self.checked_target(bound)?;
        self.owner.check()?;
        // R3-1: no outer manager lock — direct `&self` calls.
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(with_exec_newline(input).as_bytes());
        self.manager.write(session_id, &encoded).map_err(|error| {
            if let Some(code) = self.manager.recent_failure_code(session_id) {
                ConnectionToolError::new(code, format!("{error}: {code}")).into()
            } else {
                error.context("send_input failed")
            }
        })
    }

    fn read_output(
        &self,
        session_id: &str,
        from_offset: Option<u64>,
    ) -> Result<ConnectionOutputChunk> {
        // T03: only the opening run may read a session's output.
        // Sample status before history. If the shell exits during this read, the
        // next poll can still drain the tail before reporting EOF.
        let (_, state) = self.ensure_session_owned(session_id)?;
        // T13: `fromOffset` is an ABSOLUTE stream cursor, not a buffer index —
        // the buffer is bounded and trims from the front, so buffer indices
        // drift while the absolute cursor stays stable across the session's
        // whole lifetime.
        let (text, next_offset, trimmed) = {
            let history = self
                .history
                .lock()
                .map_err(|_| anyhow!("history lock poisoned"))?;
            match history.get(session_id) {
                Some(history) => {
                    let from = from_offset.unwrap_or(0);
                    // Omitted cursor = fresh consumer from stream position 0.
                    // Anything before the retained base is a gap the consumer
                    // cannot recover from this snapshot.
                    let trimmed = from < history.base;
                    match history.slice_from(from) {
                        Some(bytes) => {
                            let text = String::from_utf8_lossy(bytes).into_owned();
                            (text, history.end(), trimmed)
                        }
                        // Consumer ahead of the buffer: its live stream is the
                        // fresher source. Empty frame, cursor unchanged.
                        None => (String::new(), from, false),
                    }
                }
                None => (String::new(), from_offset.unwrap_or(0), false),
            }
        };
        let status = state
            .and_then(|state| match state {
                TerminalSessionStatus::Connecting => Some("connecting"),
                TerminalSessionStatus::AwaitingAuth => Some("awaiting-auth"),
                TerminalSessionStatus::Connected => Some("connected"),
                TerminalSessionStatus::Closed => None,
            })
            .map(str::to_owned);
        let open = status.is_some();
        // A terminated session's entry is removed; recover the reason it died so
        // the agent can act on it instead of just seeing a bare `eof`.
        let error_code = if open {
            None
        } else {
            self.manager
                .recent_failure_code(session_id)
                .map(str::to_owned)
        };
        self.owner.check()?;
        Ok(ConnectionOutputChunk {
            text,
            eof: !open,
            next_offset,
            trimmed,
            status,
            error_code,
        })
    }
}

fn required_string<'a>(
    arguments: &'a Value,
    key: &str,
) -> std::result::Result<&'a str, ConnectionToolError> {
    // Agents occasionally send snake_case despite the camelCase schema (observed
    // in the field: `connection_id`); accept both rather than failing the call.
    let snake = key
        .chars()
        .flat_map(|c| {
            if c.is_uppercase() {
                vec!['_', c.to_ascii_lowercase()]
            } else {
                vec![c]
            }
        })
        .collect::<String>();
    for candidate in [key, snake.as_str()] {
        if let Some(value) = arguments.get(candidate).and_then(Value::as_str) {
            return Ok(value);
        }
    }
    Err(ConnectionToolError::new(
        "tool.bad-arguments",
        format!("missing string `{key}`"),
    ))
}

fn optional_u64(
    arguments: &Value,
    key: &str,
) -> std::result::Result<Option<u64>, ConnectionToolError> {
    for candidate in [key] {
        match arguments.get(candidate) {
            None => continue,
            Some(value) => {
                return value.as_u64().map(Some).ok_or_else(|| {
                    ConnectionToolError::new(
                        "tool.bad-arguments",
                        format!("`{key}` must be an integer"),
                    )
                });
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{
        ConnectionAuthMethod, ConnectionEnvironment, TerminalSessionKind, TerminalSessionStatus,
    };

    #[test]
    fn endpoint_reuses_one_token_per_run_across_invocations() {
        let endpoint = ConnectionMcpEndpoint::new(9123);
        let locator = ConnectionRunLocator {
            project_id: "project-a".into(),
            task_id: "task-001".into(),
            run_id: "run-001".into(),
        };
        let configs = std::thread::scope(|scope| {
            (0..4)
                .map(|_| scope.spawn(|| endpoint.clone().server_config(&locator)))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect::<Vec<_>>()
        });
        let token = endpoint.authorizer.token_for_run(&locator);
        assert!(configs.iter().all(|config| config == &configs[0]));
        assert!(endpoint.authorizer.authorize(&token, &locator, None));

        for other in [
            ConnectionRunLocator {
                project_id: "project-b".into(),
                ..locator.clone()
            },
            ConnectionRunLocator {
                task_id: "task-002".into(),
                ..locator.clone()
            },
            ConnectionRunLocator {
                run_id: "run-002".into(),
                ..locator.clone()
            },
        ] {
            assert_ne!(endpoint.authorizer.token_for_run(&other), token);
            assert!(!endpoint.authorizer.authorize(&token, &other, None));
        }

        let replacement = ConnectionMcpEndpoint::new(9123);
        assert_ne!(replacement.server_config(&locator), configs[0]);
        assert!(!replacement.authorizer.authorize(&token, &locator, None));
    }

    #[test]
    fn task_revocation_does_not_remove_a_reused_task_ids_grants() {
        let endpoint = ConnectionMcpEndpoint::new(9123);
        let locator = ConnectionRunLocator {
            project_id: "project-a".into(),
            task_id: "task-001".into(),
            run_id: "run-001".into(),
        };
        let original = endpoint.server_config(&locator);
        let revoke_deleted_task = endpoint.task_revocation(&locator.project_id, &locator.task_id);

        endpoint.revoke_task(&locator.project_id, &locator.task_id);
        let replacement = endpoint.server_config(&locator);
        revoke_deleted_task();

        assert_ne!(original, replacement);
        assert_eq!(endpoint.server_config(&locator), replacement);
    }

    #[derive(Default)]
    struct FakeRuntime {
        connections: Vec<ConnectionSpec>,
        opened: Vec<String>,
        outputs: std::collections::HashMap<String, ConnectionOutputChunk>,
    }

    impl ConnectionMcpRuntime for FakeRuntime {
        fn list_connections(&self) -> Result<Vec<ConnectionSpec>> {
            Ok(self.connections.clone())
        }
        fn open_connection(
            &mut self,
            connection_id: &str,
            _cols: Option<u16>,
            _rows: Option<u16>,
        ) -> Result<TerminalSessionView> {
            self.opened.push(connection_id.to_string());
            Ok(TerminalSessionView {
                session_id: format!("sess-{connection_id}"),
                kind: TerminalSessionKind::Remote,
                pending_auth: None,
                scope_key: None,
                cwd: None,
                label: Some(connection_id.to_string()),
                status: TerminalSessionStatus::Connected,
                origin: None,
            })
        }
        fn send_input(&self, _session_id: &str, _input: &str) -> Result<()> {
            Ok(())
        }
        fn read_output(
            &self,
            session_id: &str,
            _from_offset: Option<u64>,
        ) -> Result<ConnectionOutputChunk> {
            Ok(self
                .outputs
                .get(session_id)
                .cloned()
                .unwrap_or(ConnectionOutputChunk {
                    text: String::new(),
                    eof: true,
                    next_offset: 0,
                    trimmed: false,
                    status: None,
                    error_code: None,
                }))
        }
    }

    fn spec() -> ConnectionSpec {
        ConnectionSpec {
            id: "conn-1".to_string(),
            name: "wb-prod".to_string(),
            host: "10.0.0.5".to_string(),
            port: 22,
            username: "app".to_string(),
            auth_method: ConnectionAuthMethod::PublicKey,
            env: ConnectionEnvironment::Prod,
            jump_ref: None,
            gateway: None,
        }
    }

    fn call_req(id: u64, name: &str, arguments: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } })
    }

    #[test]
    fn initialize_reports_tools_capability_and_server_info() {
        let mut rt = FakeRuntime::default();
        let resp = handle_jsonrpc(
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }),
            &mut rt,
        );
        assert_eq!(resp["id"], 1);
        assert_eq!(
            resp["result"]["protocolVersion"],
            CONNECTION_MCP_PROTOCOL_VERSION
        );
        assert_eq!(
            resp["result"]["serverInfo"]["name"],
            CONNECTION_MCP_SERVER_NAME
        );
        assert_eq!(resp["result"]["capabilities"]["tools"], json!({}));
    }

    #[test]
    fn tools_list_returns_the_four_connection_tools() {
        let mut rt = FakeRuntime::default();
        let resp = handle_jsonrpc(
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            &mut rt,
        );
        let tools = resp["result"]["tools"].as_array().unwrap();
        let names = tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec![
                "list_connections",
                "open_connection",
                "send_input",
                "read_output",
            ]
        );
    }

    #[test]
    fn tools_call_list_connections_returns_non_secret_specs() {
        let mut rt = FakeRuntime::default();
        rt.connections = vec![spec()];
        let resp = handle_jsonrpc(&call_req(3, "list_connections", json!({})), &mut rt);
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let parsed: Vec<ConnectionSpec> = serde_json::from_str(text).unwrap();
        assert_eq!(parsed[0].name, "wb-prod");
        assert_eq!(parsed[0].host, "10.0.0.5");
    }

    #[test]
    fn tools_call_open_connection_returns_session_view() {
        let mut rt = FakeRuntime::default();
        let resp = handle_jsonrpc(
            &call_req(4, "open_connection", json!({ "connectionId": "conn-1" })),
            &mut rt,
        );
        assert_eq!(resp["result"]["isError"], false);
        assert_eq!(rt.opened, vec!["conn-1".to_string()]);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("sess-conn-1"));
    }

    #[test]
    fn tools_call_read_output_returns_bounded_chunk() {
        let mut rt = FakeRuntime::default();
        rt.outputs.insert(
            "sess-1".to_string(),
            ConnectionOutputChunk {
                text: "ok".to_string(),
                eof: true,
                next_offset: 2,
                trimmed: false,
                status: None,
                error_code: None,
            },
        );
        let resp = handle_jsonrpc(
            &call_req(5, "read_output", json!({ "sessionId": "sess-1" })),
            &mut rt,
        );
        assert_eq!(resp["result"]["isError"], false);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("\"text\":\"ok\""));
    }

    #[test]
    fn tools_call_reports_unknown_tool_as_structured_error() {
        let mut rt = FakeRuntime::default();
        let resp = handle_jsonrpc(&call_req(6, "deploy", json!({})), &mut rt);
        assert_eq!(resp["error"]["code"], -32000);
        assert_eq!(resp["error"]["data"]["code"], "tool.not-found");
    }

    #[test]
    fn tools_call_accepts_snake_case_argument_aliases() {
        // Observed in the field: agents send `connection_id` despite the
        // camelCase schema. The call must go through rather than bounce.
        let mut rt = FakeRuntime::default();
        let resp = handle_jsonrpc(
            &call_req(8, "open_connection", json!({ "connection_id": "conn-1" })),
            &mut rt,
        );
        assert_eq!(resp["result"]["isError"], false);
        assert_eq!(rt.opened, vec!["conn-1".to_string()]);
    }

    #[test]
    fn tools_call_reports_bad_arguments_as_structured_error() {
        let mut rt = FakeRuntime::default();
        let resp = handle_jsonrpc(&call_req(7, "open_connection", json!({})), &mut rt);
        assert_eq!(resp["error"]["data"]["code"], "tool.bad-arguments");
    }

    #[test]
    fn notifications_are_ignored() {
        let mut rt = FakeRuntime::default();
        let resp = handle_jsonrpc(
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            &mut rt,
        );
        assert!(resp.is_null());
    }

    #[test]
    fn server_config_is_http_named_and_points_at_url() {
        let config = connection_mcp_server_config("http://127.0.0.1:9000/mcp");
        assert_eq!(config["type"], "http");
        assert_eq!(config["name"], CONNECTION_MCP_SERVER_NAME);
        assert_eq!(config["url"], "http://127.0.0.1:9000/mcp");
        // `headers` must be present (even empty): the ACP SDK's session/new
        // validation silently drops http entries that lack it, so the agent
        // would never see the tools (field incident, 2026-09-17).
        assert_eq!(config["headers"], serde_json::json!([]));
    }

    // ── AppConnectionMcpRuntime ──

    use std::sync::Mutex as StdMutex;

    use crate::app::ServerConnectionInput;
    use crate::app::credentials::CredentialStore;

    #[derive(Default)]
    struct MemCredentialStore(StdMutex<std::collections::HashMap<String, String>>);

    impl CredentialStore for MemCredentialStore {
        fn store_secret(&self, connection_id: &str, secret: &str) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .insert(connection_id.to_string(), secret.to_string());
            Ok(())
        }
        fn get_secret(&self, connection_id: &str) -> Result<Option<String>> {
            Ok(self.0.lock().unwrap().get(connection_id).cloned())
        }
        fn delete_secret(&self, connection_id: &str) -> Result<()> {
            self.0.lock().unwrap().remove(connection_id);
            Ok(())
        }
        fn has_secret(&self, connection_id: &str) -> Result<bool> {
            Ok(self.0.lock().unwrap().contains_key(connection_id))
        }
    }

    static HOME_VAR_COUNTER: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    fn runtime_harness() -> (AppConnectionMcpRuntime, String, tempfile::TempDir) {
        runtime_harness_at(1)
    }

    fn runtime_harness_at(port: u16) -> (AppConnectionMcpRuntime, String, tempfile::TempDir) {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let repo_root =
            camino::Utf8PathBuf::from_path_buf(temp.path().join("repo")).expect("utf8 path");
        // Isolate this test's user-level config dir (the connections store is
        // user-scoped, not repo-scoped) to avoid cross-test pollution.
        let counter = HOME_VAR_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let home_env_var: &'static str =
            Box::leak(format!("GOLD_BAND_TEST_HOME_CONNECTION_MCP_{counter}").into_boxed_str());
        let home_dir = temp.path().join("home");
        // SAFETY: the env var name is unique per test (see above), so setting it
        // cannot race with any other test's home resolution.
        unsafe {
            std::env::set_var(home_env_var, &home_dir);
        }
        let path_config = crate::storage::StoragePathConfig {
            app_key: "gold-band",
            config_dir_name: ".gold-band",
            home_env_var,
        };
        let app = App::with_config_and_path_config(
            repo_root,
            crate::config::RuntimeConfig::default(),
            path_config,
        )
        .with_credential_store(Arc::new(MemCredentialStore::default()));
        // Password auth with a stored secret (OS credential store stubbed in-memory).
        let input = ServerConnectionInput {
            name: "wb".to_string(),
            host: "127.0.0.1".to_string(),
            port,
            username: "ops".to_string(),
            auth_method: ConnectionAuthMethod::Password,
            key_path: None,
            jump_ref: None,
            env: ConnectionEnvironment::Test,
            secret: Some("s3cret".to_string()),
            clear_secret: false,
        };
        let connection = app.create_server_connection(input).unwrap().connection;
        let manager = Arc::new(TerminalSessionManager::new(
            Arc::new(|_| {}),
            temp.path().join("known_hosts"),
        ));
        let history = Arc::new(Mutex::new(HashMap::new()));
        let runtime = AppConnectionMcpRuntime::new(
            app,
            vec![connection.spec()],
            manager,
            history,
            ConnectionRunLocator {
                project_id: "project-a".to_string(),
                task_id: "task-1".to_string(),
                run_id: "run-1".to_string(),
            },
        );
        (runtime, connection.id, temp)
    }

    /// Test stand-in for the 【01】registration the real `open_connection`
    /// performs: record which connection opened the session in the shared
    /// `opened_sessions` registry so `ensure_session_owned` (unbind-revokes-
    /// access check) sees the session as owned by this run. Sessions faked
    /// directly through `register_session_with_origin` must call this too,
    /// otherwise the ownership precheck rejects them like unknown sessions.
    fn register_opened_session(
        runtime: &AppConnectionMcpRuntime,
        session_id: &str,
        connection_id: &str,
    ) {
        runtime.opened_sessions.lock().unwrap().insert(
            session_id.to_string(),
            runtime.owner.opened(
                runtime
                    .bound_specs
                    .iter()
                    .find(|spec| spec.id == connection_id)
                    .unwrap()
                    .clone(),
            ),
        );
    }

    fn review_run(rt: &AppConnectionMcpRuntime) -> crate::runtime::RunState {
        serde_json::from_value(json!({
            "version":crate::domain::VERSION,"id":"run-001","task_id":"task-001",
            "task_uuid":"task-a","uuid":"run-a","status":"running",
            "started_at":"2026-09-09T00:00:00Z","updated_at":"2026-09-09T00:00:00Z",
            "workflow_snapshot":"workflow.snapshot.json","new_rounds_opened":0,
            "connection_specs":rt.bound_specs
        }))
        .unwrap()
    }

    fn live(rt: &AppConnectionMcpRuntime, id: &str) {
        rt.manager
            .register_session_with_origin("old", "wb", Some(rt.origin.clone()))
            .unwrap();
        register_opened_session(rt, "old", id);
    }

    #[test]
    fn review_recycled_run_is_isolated() {
        let (rt, id, _temp) = runtime_harness();
        let mut run = review_run(&rt);
        let paths = rt.app.paths.clone();
        let path = paths.run_file("task-001", "run-001");
        crate::storage::write_json(&path, &run).unwrap();
        let endpoint = ConnectionMcpEndpoint::new(0);
        let factory = ConnectionMcpRuntimeFactory::new(
            endpoint.clone(),
            rt.app,
            rt.manager,
            rt.history,
            Arc::new(move |_| Ok(paths.clone())),
        );
        let build = || {
            factory
                .build_for_run("project-x", "task-001", "run-001")
                .unwrap()
        };
        let old = build();
        live(&old, &id);
        assert_eq!(
            build().open_connection(&id, None, None).unwrap().session_id,
            "old"
        );
        let late = endpoint.task_revocation("project-x", "task-001");
        run.uuid = Some("run-b".into());
        crate::storage::write_json(&path, &run).unwrap();
        assert!(
            build()
                .read_output("old", None)
                .unwrap_err()
                .to_string()
                .contains("session-not-owned")
        );
        run.uuid = Some("run-a".into());
        run.task_uuid = Some("task-b".into());
        crate::storage::write_json(&path, &run).unwrap();
        assert!(
            build()
                .read_output("old", None)
                .unwrap_err()
                .to_string()
                .contains("session-not-owned")
        );
        endpoint.revoke_task("project-x", "task-001");
        run.uuid = Some("run-b".into());
        crate::storage::write_json(&path, &run).unwrap();
        let mut new = build();
        late();
        assert!(new.open_connection(&id, None, None).is_err());
        assert!(
            old.read_output("old", None)
                .unwrap_err()
                .to_string()
                .contains("session-not-owned")
                && new
                    .read_output("old", None)
                    .unwrap_err()
                    .to_string()
                    .contains("session-not-owned")
        );
        assert!(
            new.send_input("old", "pwd")
                .unwrap_err()
                .to_string()
                .contains("session-not-owned")
        );
        new.manager
            .register_session_with_origin("new", "wb", Some(new.origin.clone()))
            .unwrap();
        register_opened_session(&new, "new", &id);
        assert_eq!(
            build().open_connection(&id, None, None).unwrap().session_id,
            "new"
        );
    }

    fn assert_route_error(rt: &mut AppConnectionMcpRuntime, id: &str, code: &str) {
        let open = handle_jsonrpc(
            &call_req(1, "open_connection", json!({"connectionId":id})),
            rt,
        );
        let send = handle_jsonrpc(
            &call_req(2, "send_input", json!({"sessionId":"old","input":"pwd"})),
            rt,
        );
        assert_eq!(
            (
                open["error"]["data"]["code"].as_str(),
                send["error"]["data"]["code"].as_str()
            ),
            (Some(code), Some(code)),
            "{open} {send}"
        );
    }

    #[test]
    fn review_deleted_connection_code() {
        let (mut rt, id, _temp) = runtime_harness();
        live(&rt, &id);
        rt.open_connection(&id, None, None).unwrap();
        rt.app.delete_server_connection(&id).unwrap();
        assert_route_error(&mut rt, &id, "connection.not-found");
    }

    #[test]
    fn review_changed_gateway() {
        let (mut rt, gateway, _temp) = runtime_harness();
        let input = |name: &str, host: &str, jump_ref| ServerConnectionInput {
            name: name.into(),
            host: host.into(),
            port: 1,
            username: "ops".into(),
            auth_method: ConnectionAuthMethod::Password,
            key_path: None,
            jump_ref,
            env: ConnectionEnvironment::Test,
            secret: None,
            clear_secret: false,
        };
        let id = rt
            .app
            .create_server_connection(input("app", "localhost", Some(gateway.clone())))
            .unwrap()
            .connection
            .id;
        crate::storage::write_json(
            &rt.app.paths.run_file("task-001", "run-001"),
            &review_run(&rt),
        )
        .unwrap();
        rt.bound_specs = vec![
            rt.app
                .bind_run_connection("task-001", "run-001", &id)
                .unwrap(),
        ];
        live(&rt, &id);
        assert_eq!(
            rt.open_connection(&id, None, None).unwrap().session_id,
            "old"
        );
        let gateway_spec = rt.bound_specs[0].gateway.take().unwrap();
        assert_eq!(gateway_spec.host, "127.0.0.1");
        assert!(
            rt.open_connection(&id, None, None)
                .unwrap_err()
                .to_string()
                .contains("connection.config-changed")
        );
        rt.bound_specs[0].gateway = Some(gateway_spec);
        rt.app
            .update_server_connection(&gateway, input("wb", "127.0.0.2", None))
            .unwrap();
        assert_route_error(&mut rt, &id, "connection.config-changed");
    }

    #[test]
    fn factory_builds_runtime_scoped_to_the_run_bound_connections() {
        let temp = tempfile::TempDir::new().expect("tempdir");
        let repo_root =
            camino::Utf8PathBuf::from_path_buf(temp.path().join("repo")).expect("utf8 path");
        let counter = HOME_VAR_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let home_env_var: &'static str = Box::leak(
            format!("GOLD_BAND_TEST_HOME_CONNECTION_MCP_FACTORY_{counter}").into_boxed_str(),
        );
        // SAFETY: unique env var name per test (see runtime_harness above).
        unsafe {
            std::env::set_var(home_env_var, temp.path().join("home"));
        }
        let path_config = crate::storage::StoragePathConfig {
            app_key: "gold-band",
            config_dir_name: ".gold-band",
            home_env_var,
        };
        let app = App::with_config_and_path_config(
            repo_root,
            crate::config::RuntimeConfig::default(),
            path_config,
        );
        let run = crate::runtime::RunState {
            version: crate::domain::VERSION.to_string(),
            id: "run-001".to_string(),
            task_id: "task-001".to_string(),
            task_uuid: None,
            status: crate::domain::RunStatus::Running,
            outcome: None,
            started_at: "2026-09-09T00:00:00Z".to_string(),
            updated_at: "2026-09-09T00:00:00Z".to_string(),
            workflow_snapshot: "workflow.snapshot.json".to_string(),
            current_round: None,
            current_node: None,
            current_attempt: None,
            new_rounds_opened: 0,
            pause_reason: None,
            uuid: None,
            last_executed_node: None,
            worktree: None,
            execution: Default::default(),
            rerun: None,
            connection_specs: vec![ConnectionSpec {
                id: "conn-9".to_string(),
                name: "wb-prod".to_string(),
                host: "10.0.0.9".to_string(),
                port: 22,
                username: "ops".to_string(),
                auth_method: ConnectionAuthMethod::PublicKey,
                env: ConnectionEnvironment::Prod,
                jump_ref: None,
                gateway: None,
            }],
        };
        crate::storage::write_json(&app.paths.run_file("task-001", "run-001"), &run).unwrap();

        let manager = Arc::new(TerminalSessionManager::new(
            Arc::new(|_| {}),
            temp.path().join("known_hosts"),
        ));
        let history = Arc::new(Mutex::new(HashMap::new()));
        let resolver_paths = app.paths.clone();
        let factory = ConnectionMcpRuntimeFactory::new(
            ConnectionMcpEndpoint::new(0),
            app,
            manager,
            history,
            Arc::new(move |_| Ok(resolver_paths.clone())),
        );

        let runtime = match factory.build_for_run("project-x", "task-001", "run-001") {
            Ok(runtime) => runtime,
            Err(error) => panic!("build_for_run failed: {error:#}"),
        };
        let specs = runtime.list_connections().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "wb-prod");
        // 每次 HTTP 请求按 (projectId, taskId, runId) 现建 runtime，origin 必须
        // 精确等于请求定位：open_connection 用它给会话打来源标记，口令输入据此
        // 路由回发起对话。
        assert_eq!(
            runtime.origin,
            ConnectionRunLocator {
                project_id: "project-x".to_string(),
                task_id: "task-001".to_string(),
                run_id: "run-001".to_string(),
            }
        );

        match factory.build_for_run("project-x", "task-001", "run-missing") {
            Ok(_) => panic!("expected build_for_run to fail for a missing run"),
            Err(error) => assert!(error.to_string().contains("run-missing")),
        }
    }

    #[test]
    fn agent_reuses_live_connection() {
        let (mut runtime, id, _temp) = runtime_harness();
        runtime
            .manager
            .register_session_with_origin("live", "wb", Some(runtime.origin.clone()))
            .unwrap();
        register_opened_session(&runtime, "live", &id);
        for status in [
            TerminalSessionStatus::Connecting,
            TerminalSessionStatus::AwaitingAuth,
            TerminalSessionStatus::Connected,
        ] {
            runtime.manager.set_status_for_test("live", status);
            let view = runtime.open_connection(&id, None, None).unwrap();
            assert_eq!(view.session_id, "live");
            assert_eq!(view.status, status);
        }
        runtime.manager.close("live").unwrap();
        assert!(runtime.open_connection(&id, None, None).is_err());
    }

    #[test]
    fn concurrent_opens_share_one_pending_dial_across_runtimes() {
        // A loopback listener without a banner holds the SSH handshake open.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (runtime, id, _temp) = runtime_harness_at(listener.local_addr().unwrap().port());
        let gate = Arc::new(std::sync::Barrier::new(2));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let mut caller = AppConnectionMcpRuntime::with_opened_sessions(
                    runtime.app.clone_for_background(),
                    runtime.bound_specs.clone(),
                    runtime.manager.clone(),
                    runtime.history.clone(),
                    runtime.opened_sessions.clone(),
                    runtime.origin.clone(),
                    runtime.owner.clone(),
                    runtime.snapshot.clone(),
                );
                let (gate, tx, id) = (gate.clone(), tx.clone(), id.clone());
                scope.spawn(move || {
                    gate.wait();
                    tx.send(caller.open_connection(&id, None, None)).unwrap();
                });
            }
            let pending = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(pending.status, TerminalSessionStatus::Connecting);
            assert_eq!(runtime.manager.list().len(), 1);
            runtime
                .manager
                .set_status_for_test(&pending.session_id, TerminalSessionStatus::AwaitingAuth);
            let first = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(first.session_id, pending.session_id);
            assert_eq!(first.status, TerminalSessionStatus::AwaitingAuth);
            runtime.manager.close(&pending.session_id).unwrap();
        });
    }

    #[test]
    fn agent_cannot_disconnect() {
        let mut rt = FakeRuntime::default();
        let resp = handle_jsonrpc(
            &call_req(9, "close_connection", json!({"sessionId":"live"})),
            &mut rt,
        );
        assert_eq!(resp["error"]["data"]["code"], "tool.not-found", "{resp}");
    }

    #[test]
    fn runtime_lists_only_bound_specs() {
        let (runtime, _id, _temp) = runtime_harness();
        let specs = runtime.list_connections().unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "wb");
    }

    #[test]
    fn runtime_open_connection_rejects_unbound_connection() {
        let (mut runtime, _id, _temp) = runtime_harness();
        let err = runtime
            .open_connection("conn-unknown", None, None)
            .unwrap_err();
        assert!(err.to_string().contains("connection.not-found"));
    }

    #[test]
    fn with_exec_newline_appends_carriage_return_only_when_missing() {
        // 阻断点 C 的回归：命令缺行尾在堡垒机里永远不会执行（现场事故）。
        assert_eq!(with_exec_newline("ls /data"), "ls /data\r");
        assert_eq!(with_exec_newline("ls /data\r"), "ls /data\r");
        assert_eq!(with_exec_newline("ls /data\n"), "ls /data\n");
        // 控制字符（如 Ctrl+C 中断菜单）不被追加行尾。
        assert_eq!(with_exec_newline("\u{3}"), "\u{3}");
    }

    #[test]
    fn rpc_preserves_terminal_error_codes() {
        let (mut rt, id, _temp) = runtime_harness();
        let open = handle_jsonrpc(
            &call_req(1, "open_connection", json!({"connectionId":id})),
            &mut rt,
        );
        let read = handle_jsonrpc(
            &call_req(2, "read_output", json!({"sessionId":"missing"})),
            &mut rt,
        );
        live(&rt, &id);
        let send = |rt: &mut AppConnectionMcpRuntime| {
            handle_jsonrpc(
                &call_req(3, "send_input", json!({"sessionId":"old","input":"pwd"})),
                rt,
            )
        };
        let no_channel = send(&mut rt);
        rt.manager
            .record_terminal_failure("old", "terminal.auth-required");
        rt.manager.close("old").unwrap();
        let ended = send(&mut rt);
        let codes = [open, read, no_channel, ended].map(|response| {
            response["error"]["data"]["code"]
                .as_str()
                .unwrap()
                .to_owned()
        });
        assert_eq!(
            codes,
            [
                "terminal.connection-lost",
                "terminal.session-not-owned",
                "terminal.session-not-found",
                "terminal.auth-required"
            ]
        );
    }

    #[test]
    fn send_input_on_a_dead_session_surfaces_the_structured_failure_code() {
        // 阻断点 B 的回归：agent 需要知道会话死于 auth-required 才会自动重试。
        let (runtime, _id, _temp) = runtime_harness();
        // T03: the dead session must carry this run's origin for the ownership
        // check to pass and the failure reason to surface.
        runtime
            .manager
            .register_session_with_origin("sess-dead", "wb", Some(runtime.origin.clone()))
            .unwrap();
        // 【01】mirror open_connection's registration so the ownership
        // precheck treats the fake session as opened from the bound
        // connection `id`.
        register_opened_session(&runtime, "sess-dead", &_id);
        runtime
            .manager
            .record_terminal_failure("sess-dead", "terminal.auth-required");

        let error = runtime.send_input("sess-dead", "ls /data").unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("terminal.session-not-found")
                && message.contains("terminal.auth-required"),
            "failure message carries both the fact and the reason: {message}"
        );
    }

    #[test]
    fn read_output_for_an_ended_session_reports_status_none_and_failure_code() {
        let (runtime, _id, _temp) = runtime_harness();
        runtime.history.lock().unwrap().insert(
            "sess-dead2".to_string(),
            BoundedTerminalHistory {
                base: 0,
                buffer: b"partial".to_vec(),
            },
        );
        runtime
            .manager
            .register_session_with_origin("sess-dead2", "wb", Some(runtime.origin.clone()))
            .unwrap();
        // 【01】mirror open_connection's registration (owned via `id`).
        register_opened_session(&runtime, "sess-dead2", &_id);
        runtime
            .manager
            .record_terminal_failure("sess-dead2", "terminal.auth-required");
        // End the session like the connect flow does: entry removed, failure
        // code retained, history left behind for the dead-session read path.
        runtime.manager.close("sess-dead2").unwrap();

        let chunk = runtime.read_output("sess-dead2", None).unwrap();
        assert_eq!(chunk.text, "partial");
        assert!(chunk.eof);
        assert_eq!(chunk.status, None);
        assert_eq!(chunk.error_code.as_deref(), Some("terminal.auth-required"));
    }

    #[test]
    fn runtime_open_connection_propagates_structured_failure_for_unreachable_host() {
        // 127.0.0.1:1 refuses immediately: the settle window must observe the
        // failure and surface the structured code instead of returning a dead
        // Connecting view for the agent to poll forever.
        let (mut runtime, id, _temp) = runtime_harness();
        let error = runtime.open_connection(&id, None, None).unwrap_err();
        assert!(
            error.to_string().contains("terminal."),
            "structured failure code in message: {error}"
        );
    }

    #[test]
    fn settle_terminal_session_errors_immediately_for_an_unknown_session() {
        let manager = Arc::new(TerminalSessionManager::new(
            Arc::new(|_| {}),
            std::env::temp_dir().join("connection-mcp-settle-known-hosts"),
        ));
        let result = settle_terminal_session(
            &manager,
            "sess-unknown",
            std::time::Duration::from_millis(50),
        );
        assert_eq!(result.unwrap_err(), "terminal.connect-timeout");
    }

    #[test]
    fn runtime_read_output_returns_history_chunk_and_eof_for_closed_session() {
        let (runtime, _id, _temp) = runtime_harness();
        runtime.history.lock().unwrap().insert(
            "sess-x".to_string(),
            BoundedTerminalHistory {
                base: 0,
                buffer: b"hello world".to_vec(),
            },
        );
        runtime
            .manager
            .register_session_with_origin("sess-x", "wb", Some(runtime.origin.clone()))
            .unwrap();
        // 【01】mirror open_connection's registration (owned via `id`).
        register_opened_session(&runtime, "sess-x", &_id);
        // The fake entry is live (Connected); close it so the read observes the
        // dead-session path (eof) through the real close plumbing — which also
        // exercises the ended-session ownership retention the dead read needs.
        runtime.manager.close("sess-x").unwrap();
        // T13: `fromOffset` is an absolute cursor — 6 lands mid-buffer.
        let chunk = runtime.read_output("sess-x", Some(6)).unwrap();
        assert_eq!(chunk.text, "world");
        assert_eq!(chunk.next_offset, 11, "absolute cursor after the frame");
        assert!(!chunk.trimmed);
        assert!(chunk.eof, "session not open, so output is exhausted");
    }

    #[test]
    fn rejected_agent_close_preserves_session_and_output() {
        let (mut runtime, id, _temp) = runtime_harness();
        runtime
            .manager
            .register_session_with_origin("sess-postmortem", "wb", Some(runtime.origin.clone()))
            .unwrap();
        register_opened_session(&runtime, "sess-postmortem", &id);
        runtime.history.lock().unwrap().insert(
            "sess-postmortem".to_string(),
            BoundedTerminalHistory {
                base: 0,
                buffer: b"final output".to_vec(),
            },
        );

        let resp = handle_jsonrpc(
            &call_req(
                9,
                "close_connection",
                json!({"sessionId":"sess-postmortem"}),
            ),
            &mut runtime,
        );
        assert_eq!(resp["error"]["data"]["code"], "tool.not-found");
        assert!(runtime.session_is_open("sess-postmortem"));
        assert_eq!(
            runtime.read_output("sess-postmortem", None).unwrap().text,
            "final output"
        );
    }

    #[test]
    fn runtime_read_output_tracks_the_absolute_cursor_across_trimming() {
        // T13: with more output than the bounded buffer retains, buffer indices
        // drift but the absolute cursor must keep counting trimmed bytes so a
        // poller chaining `nextOffset` never re-reads or skips output. (The
        // trim mechanics themselves are covered in `terminal_history` tests;
        // this exercises the read_output mapping around a trimmed buffer.)
        let (runtime, _id, _temp) = runtime_harness();
        runtime
            .manager
            .register_session_with_origin("sess-trim", "wb", Some(runtime.origin.clone()))
            .unwrap();
        // 【01】mirror open_connection's registration (owned via `id`).
        register_opened_session(&runtime, "sess-trim", &_id);
        // Simulate a long-lived session whose buffer already trimmed its
        // front: 100 bytes were dropped (base=100), 500 still retained.
        runtime.history.lock().unwrap().insert(
            "sess-trim".to_string(),
            BoundedTerminalHistory {
                base: 100,
                buffer: vec![b'a'; 500],
            },
        );
        // A poller whose cursor predates the retained window: replays what is
        // retained and is told there was a gap.
        let chunk = runtime.read_output("sess-trim", Some(0)).unwrap();
        assert_eq!(chunk.text.len(), 500);
        assert!(chunk.trimmed, "requested cursor 0 predates base 100");
        assert_eq!(chunk.next_offset, 600);

        // Chain the returned cursor: only genuinely new bytes are answered and
        // no gap is reported.
        {
            let mut map = runtime.history.lock().unwrap();
            let entry = map.get_mut("sess-trim").unwrap();
            entry.append(b"more");
        }
        let chunk = runtime
            .read_output("sess-trim", Some(chunk.next_offset))
            .unwrap();
        assert_eq!(chunk.text, "more");
        assert!(!chunk.trimmed);
        assert_eq!(chunk.next_offset, 604);

        // A consumer ahead of the buffer (its live stream is fresher): empty
        // frame, cursor preserved, no error.
        let chunk = runtime.read_output("sess-trim", Some(9_999)).unwrap();
        assert_eq!(chunk.text, "");
        assert_eq!(chunk.next_offset, 9_999);
        assert!(!chunk.trimmed);
    }

    #[test]
    fn runtime_send_and_read_unknown_session_are_errors() {
        let (runtime, _id, _temp) = runtime_harness();
        assert!(runtime.send_input("nope", "ls").is_err());
        assert!(runtime.read_output("nope", None).is_err());
    }

    #[test]
    fn runtime_read_output_surfaces_the_terminal_failure_code() {
        // A terminated session's entry is removed, so the agent would otherwise
        // only see a bare `eof`. The reason it died must still reach the tool.
        let (runtime, _id, _temp) = runtime_harness();
        runtime
            .manager
            .register_session_with_origin("sess-dead", "wb", Some(runtime.origin.clone()))
            .unwrap();
        // 【01】mirror open_connection's registration (owned via `id`).
        register_opened_session(&runtime, "sess-dead", &_id);
        runtime
            .manager
            .record_terminal_failure("sess-dead", "terminal.auth-required");
        runtime.manager.close("sess-dead").unwrap();

        let chunk = runtime.read_output("sess-dead", None).unwrap();
        assert!(chunk.eof, "a dead session has no further output");
        assert_eq!(chunk.error_code.as_deref(), Some("terminal.auth-required"));
    }

    #[test]
    fn runtime_read_output_for_a_live_session_has_no_error_code() {
        // Simulate a live session through the settle-independent path: output
        // history present, failure code absent — read_output must not attach one.
        let (runtime, _id, _temp) = runtime_harness();
        runtime.history.lock().unwrap().insert(
            "sess-live".to_string(),
            BoundedTerminalHistory {
                base: 0,
                buffer: b"boot ok".to_vec(),
            },
        );
        runtime
            .manager
            .register_session_with_origin("sess-live", "wb", Some(runtime.origin.clone()))
            .unwrap();
        // 【01】mirror open_connection's registration (owned via `id`).
        register_opened_session(&runtime, "sess-live", &_id);
        let chunk = runtime.read_output("sess-live", None).unwrap();
        assert_eq!(chunk.text, "boot ok");
        assert!(chunk.error_code.is_none());
    }

    // ── T03 session ownership ──

    #[test]
    fn tool_sessions_reject_sessions_opened_by_another_run() {
        // Another run's agent session must not be readable, writable or
        // closable by this run's tools — and the rejection must not reveal
        // whether the id exists (same error as an unknown session).
        let (runtime, _id, _temp) = runtime_harness();
        let other_run = ConnectionRunLocator {
            project_id: "project-a".to_string(),
            task_id: "task-1".to_string(),
            run_id: "run-other".to_string(),
        };
        runtime
            .manager
            .register_session_with_origin("sess-other-run", "wb", Some(other_run))
            .unwrap();
        runtime.history.lock().unwrap().insert(
            "sess-other-run".to_string(),
            BoundedTerminalHistory {
                base: 0,
                buffer: b"secret output".to_vec(),
            },
        );

        let error = runtime.read_output("sess-other-run", None).unwrap_err();
        assert!(
            error.to_string().contains("terminal.session-not-owned"),
            "cross-run read is rejected: {error}"
        );
        assert!(runtime.send_input("sess-other-run", "ls").is_err());
        assert!(runtime.session_is_open("sess-other-run"));
    }

    #[test]
    fn tool_sessions_reject_user_manual_terminals() {
        // A user-opened terminal carries `origin: None`: the agent must never
        // reach it, even though it is live and visible in the UI.
        let (runtime, _id, _temp) = runtime_harness();
        runtime
            .manager
            .register_session_with_origin("sess-manual", "local shell", None)
            .unwrap();
        runtime.history.lock().unwrap().insert(
            "sess-manual".to_string(),
            BoundedTerminalHistory {
                base: 0,
                buffer: b"user typed here".to_vec(),
            },
        );

        let error = runtime.read_output("sess-manual", None).unwrap_err();
        assert!(
            error.to_string().contains("terminal.session-not-owned"),
            "manual-terminal read is rejected: {error}"
        );
        assert!(runtime.send_input("sess-manual", "ls").is_err());
        assert!(runtime.session_is_open("sess-manual"));
    }

    #[test]
    fn tool_sessions_allow_the_owning_run_to_read() {
        let (runtime, _id, _temp) = runtime_harness();
        runtime.history.lock().unwrap().insert(
            "sess-own".to_string(),
            BoundedTerminalHistory {
                base: 0,
                buffer: b"hello".to_vec(),
            },
        );
        runtime
            .manager
            .register_session_with_origin("sess-own", "wb", Some(runtime.origin.clone()))
            .unwrap();
        // 【01】mirror open_connection's registration (owned via `id`).
        register_opened_session(&runtime, "sess-own", &_id);

        let chunk = runtime.read_output("sess-own", None).unwrap();
        assert_eq!(chunk.text, "hello");
        // A registered fake session has no channel writer behind it, so
        // send_input reaches the ownership check but fails downstream with
        // session-not-found — ownership itself passed (the error is NOT
        // `terminal.session-not-owned`).
        let send_error = runtime.send_input("sess-own", "ls").unwrap_err();
        assert!(
            !send_error
                .to_string()
                .contains("terminal.session-not-owned"),
            "owning run passes the ownership check: {send_error}"
        );
        runtime.manager.close("sess-own").unwrap();
    }

    // ── T04 binding snapshot consistency ──

    #[test]
    fn open_connection_rejects_when_the_live_config_differs_from_the_binding() {
        // The conversation bound host A; the user later repointed the same
        // connection at host B. Opening must refuse rather than silently dial
        // the new target (T04).
        let (mut runtime, id, _temp) = runtime_harness();
        runtime
            .manager
            .register_session_with_origin("before-edit", "wb", Some(runtime.origin.clone()))
            .unwrap();
        register_opened_session(&runtime, "before-edit", &id);
        // Repoint the connection at a different host through the real store.
        let updated = crate::app::ServerConnectionInput {
            name: "wb".to_string(),
            host: "10.9.9.9".to_string(),
            port: 2222,
            username: "ops".to_string(),
            auth_method: ConnectionAuthMethod::Password,
            key_path: None,
            jump_ref: None,
            env: ConnectionEnvironment::Prod,
            secret: Some("s3cret".to_string()),
            clear_secret: false,
        };
        runtime.app.update_server_connection(&id, updated).unwrap();

        let error = runtime.open_connection(&id, None, None).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("connection.config-changed"),
            "snapshot mismatch is a structured rejection: {message}"
        );
        assert!(
            message.contains("10.9.9.9"),
            "the error names the new target so the user can decide: {message}"
        );
        let open = handle_jsonrpc(
            &call_req(10, "open_connection", json!({"connectionId":id})),
            &mut runtime,
        );
        let send = handle_jsonrpc(
            &call_req(
                11,
                "send_input",
                json!({"sessionId":"before-edit","input":"pwd"}),
            ),
            &mut runtime,
        );
        assert_eq!(
            (
                open["error"]["data"]["code"].as_str(),
                send["error"]["data"]["code"].as_str()
            ),
            (
                Some("connection.config-changed"),
                Some("connection.config-changed")
            ),
            "{open} {send}"
        );
    }

    // ── Unbind revokes access to already-opened sessions ──

    #[test]
    fn unbound_connection_closes_access_to_its_opened_sessions() {
        // The user unbinds the connection mid-conversation; the agent's
        // already-open session must become inoperable immediately (unbind =
        // revoke access): send/read are all rejected with the same
        // non-leaking error as an unknown session.
        let (mut runtime, id, _temp) = runtime_harness();
        let view = {
            // Simulate a settled open (the harness port is unreachable, so the
            // real open_connection would fail; record the session directly and
            // mirror what open_connection stores in opened_sessions).
            runtime
                .manager
                .register_session_with_origin("sess-unbound", "wb", Some(runtime.origin.clone()))
                .unwrap();
            runtime.opened_sessions.lock().unwrap().insert(
                "sess-unbound".to_string(),
                runtime.owner.opened(runtime.bound_specs[0].clone()),
            );
            TerminalSessionView {
                session_id: "sess-unbound".to_string(),
                kind: TerminalSessionKind::Remote,
                pending_auth: None,
                scope_key: None,
                cwd: None,
                label: Some("wb".to_string()),
                status: TerminalSessionStatus::Connected,
                origin: Some(runtime.origin.clone()),
            }
        };
        assert!(runtime.session_is_open(&view.session_id));

        // Unbind through the real store path: the next request rebuilds the
        // runtime with the connection no longer in bound_specs.
        runtime.bound_specs.clear();

        let error = runtime.send_input("sess-unbound", "ls").unwrap_err();
        assert!(
            error.to_string().contains("terminal.session-not-owned"),
            "send after unbind is rejected: {error}"
        );
        let error = runtime.read_output("sess-unbound", None).unwrap_err();
        assert!(
            error.to_string().contains("terminal.session-not-owned"),
            "read after unbind is rejected: {error}"
        );
        assert!(runtime.open_connection(&id, None, None).is_err());
    }

    #[test]
    fn rebinding_a_connection_restores_access_to_its_opened_sessions() {
        // Unbind revoked access; re-binding the same connection restores the
        // tool scope, so the still-live session is operable again.
        let (mut runtime, id, _temp) = runtime_harness();
        runtime
            .manager
            .register_session_with_origin("sess-rebind", "wb", Some(runtime.origin.clone()))
            .unwrap();
        runtime.opened_sessions.lock().unwrap().insert(
            "sess-rebind".to_string(),
            runtime.owner.opened(runtime.bound_specs[0].clone()),
        );
        runtime.bound_specs.clear();
        assert!(runtime.send_input("sess-rebind", "ls").is_err());

        let spec = runtime.app.get_server_connection(&id).unwrap().spec();
        runtime.bound_specs.push(spec);
        // Ownership passes again; the fake entry has no channel behind it so
        // send fails downstream with session-not-found, NOT session-not-owned.
        let send_error = runtime.send_input("sess-rebind", "ls").unwrap_err();
        assert!(
            !send_error
                .to_string()
                .contains("terminal.session-not-owned"),
            "re-binding restores access: {send_error}"
        );
    }

    #[test]
    fn unbinding_one_connection_leaves_other_bound_connections_untouched() {
        // Only the unbound connection's sessions lose access; a session opened
        // from a still-bound connection keeps working.
        let (mut runtime, id, _temp) = runtime_harness();
        let other_spec = runtime
            .app
            .create_server_connection(ServerConnectionInput {
                name: "wb-other".into(),
                host: "127.0.0.1".into(),
                port: 22,
                username: "ops".into(),
                auth_method: ConnectionAuthMethod::Password,
                key_path: None,
                env: ConnectionEnvironment::Test,
                jump_ref: None,
                secret: None,
                clear_secret: false,
            })
            .unwrap()
            .connection
            .spec();
        runtime.bound_specs.push(other_spec);
        runtime
            .manager
            .register_session_with_origin("sess-kept", "wb-other", Some(runtime.origin.clone()))
            .unwrap();
        runtime.opened_sessions.lock().unwrap().insert(
            "sess-kept".to_string(),
            runtime.owner.opened(runtime.bound_specs[1].clone()),
        );
        runtime
            .manager
            .register_session_with_origin("sess-dropped", "wb", Some(runtime.origin.clone()))
            .unwrap();
        runtime.opened_sessions.lock().unwrap().insert(
            "sess-dropped".to_string(),
            runtime.owner.opened(runtime.bound_specs[0].clone()),
        );

        runtime.bound_specs.retain(|spec| spec.id != id);

        let error = runtime.send_input("sess-dropped", "ls").unwrap_err();
        assert!(
            error.to_string().contains("terminal.session-not-owned"),
            "the unbound connection's session is rejected: {error}"
        );
        let send_error = runtime.send_input("sess-kept", "ls").unwrap_err();
        assert!(
            format!("{send_error:#}").contains("terminal.session-not-found"),
            "the still-bound connection must reach the mock terminal writer: {send_error}"
        );
    }

    // ── P2-1: the opened-sessions registry stays bounded and honors closes ──

    #[test]
    fn open_skips_other_runs_closed_sessions_and_changed_bindings() {
        let (mut runtime, id, _temp) = runtime_harness();
        let mut other = runtime.origin.clone();
        other.run_id.push_str("-other");
        for (sid, origin) in [
            ("other", Some(other)),
            ("manual", None),
            ("ended", Some(runtime.origin.clone())),
            ("old", Some(runtime.origin.clone())),
        ] {
            runtime
                .manager
                .register_session_with_origin(sid, "wb", origin)
                .unwrap();
            register_opened_session(&runtime, sid, &id);
        }
        runtime
            .manager
            .set_status_for_test("ended", TerminalSessionStatus::Closed);
        runtime
            .opened_sessions
            .lock()
            .unwrap()
            .get_mut("old")
            .unwrap()
            .spec
            .host = "old.invalid".into();
        assert!(runtime.read_output("old", None).is_err());
        assert!(runtime.open_connection(&id, None, None).is_err());
    }

    #[test]
    fn opened_sessions_registry_stays_bounded_across_many_ended_sessions() {
        // Open far more than the capacity: each session dies after close, so
        // the capacity sweep evicts dead entries and the registry never grows
        // past the bound. Live sessions (at most MAX_TERMINAL_SESSIONS=8) can
        // never be evicted.
        let (runtime, id, _temp) = runtime_harness();
        for i in 0..(OPENED_SESSIONS_CAPACITY * 2) {
            let session_id = format!("sess-cycle-{i}");
            runtime
                .manager
                .register_session_with_origin(&session_id, "wb", Some(runtime.origin.clone()))
                .unwrap();
            register_opened_session(&runtime, &session_id, &id);
            runtime.manager.close(&session_id).unwrap();
            runtime.evict_ended_opened_sessions();
        }
        let registry = runtime.opened_sessions.lock().unwrap();
        assert!(
            registry.len() <= OPENED_SESSIONS_CAPACITY,
            "explicit closes keep the registry well under the bound: {}",
            registry.len()
        );
    }

    #[test]
    fn opened_sessions_capacity_sweep_evicts_only_ended_sessions() {
        // Fill the registry past capacity with dead sessions plus a few live
        // ones; the next open's sweep must shrink the registry without
        // dropping any live session's entry.
        let (runtime, id, _temp) = runtime_harness();
        // Dead-but-registered entries: the session ends without an explicit
        // close (failure / natural exit), so the registry entry lingers —
        // exactly the residue the capacity sweep exists to collect.
        for i in 0..OPENED_SESSIONS_CAPACITY {
            let session_id = format!("sess-dead-{i}");
            runtime
                .manager
                .register_session_with_origin(&session_id, "wb", Some(runtime.origin.clone()))
                .unwrap();
            register_opened_session(&runtime, &session_id, &id);
            runtime.manager.close(&session_id).unwrap();
        }
        // Three live sessions that must survive the sweep.
        let live_ids: Vec<String> = (0..3).map(|i| format!("sess-live-{i}")).collect();
        for session_id in &live_ids {
            runtime
                .manager
                .register_session_with_origin(session_id, "wb", Some(runtime.origin.clone()))
                .unwrap();
            register_opened_session(&runtime, session_id, &id);
        }
        assert_eq!(
            runtime.opened_sessions.lock().unwrap().len(),
            OPENED_SESSIONS_CAPACITY + 3,
            "set up: registry is past capacity"
        );

        // The sweep runs on the next open; trigger it directly (open itself
        // fails against the harness's unreachable port, which is fine — the
        // sweep happens before the dial).
        runtime.evict_ended_opened_sessions();

        let registry = runtime.opened_sessions.lock().unwrap();
        assert!(
            registry.len() <= OPENED_SESSIONS_CAPACITY / 2,
            "the sweep shrank the registry: {}",
            registry.len()
        );
        for session_id in &live_ids {
            assert!(
                registry.contains_key(session_id),
                "live session `{session_id}` survived the sweep"
            );
        }
    }

    #[test]
    fn capacity_sweep_evicts_sessions_that_ended_without_explicit_close() {
        // R3-2 (review round 3): a remote SSH session that exits NATURALLY
        // keeps its manager entry (`on_shell_exit` flips `status` to Closed
        // instead of removing the entry), so the old live-set — bare
        // id-membership in `manager.list()` — saw it as alive and its
        // opened-sessions registry entry was never swept. The sweep must use
        // the same definition as `session_is_open`: only a non-Closed status
        // counts as live.
        //
        // Asserted on the JUDGEMENT (`ended_opened_session_ids`) rather than
        // the sweep's removal outcome: the sweep stops once the registry
        // drops below half capacity and iterates a HashMap in unspecified
        // order, so "this specific dead entry was among the removed ones" is
        // not deterministic in a single pass.
        let (runtime, id, _temp) = runtime_harness();
        // A session that ended naturally: registered, then flipped to Closed
        // WITHOUT an explicit close (the entry stays in the manager).
        runtime
            .manager
            .register_session_with_origin("sess-natural-exit", "wb", Some(runtime.origin.clone()))
            .unwrap();
        runtime
            .manager
            .set_status_for_test("sess-natural-exit", TerminalSessionStatus::Closed);
        register_opened_session(&runtime, "sess-natural-exit", &id);
        // A genuinely live session that must never be judged ended.
        runtime
            .manager
            .register_session_with_origin("sess-live", "wb", Some(runtime.origin.clone()))
            .unwrap();
        register_opened_session(&runtime, "sess-live", &id);
        // Filler entries with no manager session at all: also ended.
        {
            let mut registry = runtime.opened_sessions.lock().unwrap();
            registry.insert("sess-filler".to_string(), runtime.owner.opened(spec()));
        }

        let registry = runtime.opened_sessions.lock().unwrap();
        let ended = runtime.ended_opened_session_ids(&registry);
        assert!(
            ended.contains(&"sess-natural-exit".to_string()),
            "a session that ended naturally (status Closed, entry lingering) is judged ended: {ended:?}"
        );
        assert!(
            ended.contains(&"sess-filler".to_string()),
            "a registry entry with no manager session is judged ended: {ended:?}"
        );
        assert!(
            !ended.contains(&"sess-live".to_string()),
            "a genuinely live session is never judged ended: {ended:?}"
        );
    }

    #[test]
    fn poisoned_registry_yields_an_explicit_error_not_session_not_owned() {
        // P2-2: a poisoned registry lock is a permanent, global failure — the
        // ownership check must surface it as a distinct "registry unusable"
        // error instead of masquerading as session-not-owned (which tells the
        // agent to re-open a session it cannot possibly operate).
        let (runtime, id, _temp) = runtime_harness();
        runtime
            .manager
            .register_session_with_origin("sess-poison", "wb", Some(runtime.origin.clone()))
            .unwrap();
        register_opened_session(&runtime, "sess-poison", &id);
        // Poison the registry: lock, poison a panic inside, drop.
        {
            let poison_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut guard = runtime.opened_sessions.lock().unwrap();
                guard.insert("sess-poison".to_string(), runtime.owner.opened(spec()));
                panic!("poison the registry lock");
            }));
            assert!(poison_result.is_err(), "the poisoning panic must propagate");
        }

        let error = runtime.read_output("sess-poison", None).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("opened-sessions lock poisoned"),
            "a poisoned registry is an explicit, distinct error: {message}"
        );
        assert!(
            !message.contains("terminal.session-not-owned"),
            "the error must NOT masquerade as session-not-owned: {message}"
        );
    }

    // ── Settle returns the freshest session view ──

    #[test]
    fn settle_terminal_session_returns_the_latest_view_after_status_change() {
        // The view captured at open time says Connecting; by the time the
        // settle window ends the session reached Connected. The settle result
        // must carry the FRESH view, not the stale open-time snapshot.
        let manager = Arc::new(TerminalSessionManager::new(
            Arc::new(|_| {}),
            std::env::temp_dir().join("connection-mcp-settle-fresh-known-hosts"),
        ));
        manager
            .register_session_with_origin("sess-fresh", "wb", None)
            .unwrap();
        // The entry registers as Connected; move it back to Connecting so the
        // settle loop has to observe a transition.
        manager.set_status_for_test("sess-fresh", TerminalSessionStatus::Connecting);
        // A background thread flips the status to Connected shortly after the
        // settle loop starts polling.
        let late_manager = Arc::clone(&manager);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            late_manager.set_status_for_test("sess-fresh", TerminalSessionStatus::Connected);
        });

        let view =
            settle_terminal_session(&manager, "sess-fresh", std::time::Duration::from_secs(2))
                .expect("settle succeeds once the session is connected");
        assert_eq!(
            view.status,
            TerminalSessionStatus::Connected,
            "the returned view reflects the latest manager state"
        );
        assert_eq!(view.session_id, "sess-fresh");
    }

    #[test]
    fn settle_terminal_session_returns_awaiting_auth_view() {
        // AwaitingAuth is a meaningful settle outcome: the returned view must
        // say so (the agent relies on it to prompt for the OTP).
        let manager = Arc::new(TerminalSessionManager::new(
            Arc::new(|_| {}),
            std::env::temp_dir().join("connection-mcp-settle-auth-known-hosts"),
        ));
        manager
            .register_session_with_origin("sess-auth", "wb", None)
            .unwrap();
        manager.set_status_for_test("sess-auth", TerminalSessionStatus::AwaitingAuth);

        let view =
            settle_terminal_session(&manager, "sess-auth", std::time::Duration::from_secs(2))
                .expect("AwaitingAuth is a settle success");
        assert_eq!(view.status, TerminalSessionStatus::AwaitingAuth);
    }

    #[test]
    fn settle_terminal_session_returns_connecting_view_on_timeout() {
        // Timeout while still connecting: the fresh view honestly says
        // Connecting instead of the caller reusing an older snapshot.
        let manager = Arc::new(TerminalSessionManager::new(
            Arc::new(|_| {}),
            std::env::temp_dir().join("connection-mcp-settle-timeout-known-hosts"),
        ));
        manager
            .register_session_with_origin("sess-slow", "wb", None)
            .unwrap();
        manager.set_status_for_test("sess-slow", TerminalSessionStatus::Connecting);

        let view =
            settle_terminal_session(&manager, "sess-slow", std::time::Duration::from_millis(120))
                .expect("timeout is still a settle success with a fresh view");
        assert_eq!(
            view.status,
            TerminalSessionStatus::Connecting,
            "the timeout path returns the current (still connecting) state"
        );
    }
}

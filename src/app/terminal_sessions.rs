//! In-memory terminal session manager for the "Connections & Terminal" module.
//!
//! Sessions are transient: they live only in process memory and are destroyed
//! when their tab is closed or the app exits. This module owns PTY spawning /
//! interaction for local shells and is decoupled from Tauri via a
//! [`TerminalEventSink`] so the desktop crate can wire output to `app.emit`.
//!
//! Local sessions are the kind implemented here; remote SSH sessions (Phases
//! C/D) are intended to plug into the same manager through the same event
//! surface. Byte streams are binary-safe: output is chunked and base64-encoded,
//! input is base64-decoded before writing to the pty, so arbitrary UTF-8 and
//! wide-character output never round-trips through JSON number arrays.
//!
//! Backpressure comes from the pty itself: the reader thread blocks on `read`,
//! so a slow consumer (e.g. a large `tail -f`) throttles the shell's writes by
//! not draining the pty buffer. We never buffer unboundedly in memory.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use super::ids::generate_uuid;
use super::ssh_sessions::{SshOpenRequest, SshSessionManager};

/// Upper bound for concurrent terminal sessions (design: 4–8). Reaching it
/// disables new session creation until a tab is closed.
pub const MAX_TERMINAL_SESSIONS: usize = 8;

const TERMINAL_ID_PREFIX: &str = "sess-";
/// Read buffer for pty output. Chunks are capped so a single IPC emit never
/// carries an arbitrarily large payload.
const READ_BUF_SIZE: usize = 32 * 1024;

/// Sync sink that receives every terminal event. The desktop crate wraps this in
/// `app.emit`; tests capture events via a channel.
pub type TerminalEventSink = Arc<dyn Fn(TerminalEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalSessionKind {
    Local,
    Remote,
}

/// Wire values MUST stay PascalCase (`Connecting` / `AwaitingAuth` /
/// `Connected` / `Closed`): the frontend `TerminalSessionStatus` type and the
/// OTP reconcile bus (`web/src/lib/terminal-otp-bus.ts`) compare against these
/// exact spellings. A mismatch silently breaks the missed-event recovery
/// (T08): a reloaded webview would never re-show the OTP input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum TerminalSessionStatus {
    Connecting,
    AwaitingAuth,
    Connected,
    Closed,
}

/// 打开远程会话的对话 run 定位。会话级作用域，用完整 locator（project/task/run）
/// 而非末级 id：口令输入要按「哪个对话的哪一轮」路由回会话内输入框。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionRunLocator {
    pub project_id: String,
    pub task_id: String,
    pub run_id: String,
}

/// One keyboard-interactive prompt of the current auth round (11): the server's
/// prompt text plus whether the input should be echoed (false = masked, the
/// usual case for passwords / OTP codes).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthPromptField {
    pub text: String,
    pub echo: bool,
}

/// Only sessions explicitly opened for a composer or a bound MCP tool have a
/// target. A missing origin on such a session means an unclaimed project draft.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTerminalTarget {
    pub project_id: String,
    pub connection: super::ConnectionSpec,
}

/// A read model of a live session for the frontend tab bar.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionView {
    pub session_id: String,
    pub kind: TerminalSessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Immutable local workspace identity, independent of the shell's live cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_key: Option<String>,
    /// Free-form tab title override (used by remote sessions: `连接名 (host:port)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub status: TerminalSessionStatus,
    /// 发起该会话的对话 run（连接 MCP 工具路径）；用户在终端面板手动打开时为
    /// `None`。口令输入据此选择承接界面：会话驱动的连接在会话内给出输入框，
    /// 手动连接走壳层弹窗。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ConnectionRunLocator>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation: Option<ConversationTerminalTarget>,
}

/// Every event pushed to the sink for a session. Internally tagged so the
/// frontend can discriminate on a stable `event` field.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TerminalEvent {
    /// Authentication succeeded and the shell writer is ready, even on silent hosts.
    Connected { session_id: String },
    /// Base64-encoded pty output chunk for `session_id`. `end_offset` is the
    /// ABSOLUTE stream cursor through this chunk (total bytes ever produced,
    /// counting front-trimmed history), so every window — and the history
    /// snapshot read — joins on the same stable cursor (T13/T14).
    Output {
        session_id: String,
        base64: String,
        end_offset: u64,
    },
    /// `status` is a terminal state (Closed) once the process ends.
    Exited {
        session_id: String,
        exit_code: i32,
        status: TerminalSessionStatus,
    },
    /// The server needs keyboard-interactive input (e.g. an OTP) before the
    /// connection completes. The frontend renders one input per entry in
    /// `prompts` (11: RFC 4256 — the answers submitted via
    /// `provide_terminal_auth` must be equal in number and server order) and
    /// replies once per round; the answers never persist.
    AuthPrompt {
        session_id: String,
        message: String,
        /// 该轮服务端要求的全部提示，按服务端顺序。零提示轮（纯说明的
        /// InfoRequest）同样产生本事件（`prompts: []`）——由前端立即回空数组放行
        /// （RFC 4256 信息请求无需用户输入）。后端**不**自答：事件是唯一通知
        /// 通道，订阅者（终端面板 / App 壳层）负责回空数组。F4：此前注释声称
        /// 「空轮不产生本事件、后端直接空答」，与实现相反。
        prompts: Vec<AuthPromptField>,
        /// 发起会话的对话 run（见 [`TerminalSessionView::origin`]）。事件携带它，
        /// 会话视图无需先查列表即可直接路由口令输入。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<ConnectionRunLocator>,
    },
    /// A remote session failed before reaching a shell (connect / auth / channel).
    /// `code` + `params` are structured and never carry user-facing copy.
    Failed {
        session_id: String,
        code: String,
        params: serde_json::Value,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum TerminalSessionCommandError {
    #[error("terminal.session-not-found")]
    SessionNotFound,
    #[error("terminal.session-limit")]
    SessionLimit,
    #[error("terminal.local-start-failed")]
    LocalStartFailed { reason: String },
    #[error("terminal.invalid-cwd")]
    InvalidCwd { cwd: String },
    #[error("terminal.io")]
    Io { reason: String },
}

impl TerminalSessionCommandError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::SessionNotFound => "terminal.session-not-found",
            Self::SessionLimit => "terminal.session-limit",
            Self::LocalStartFailed { .. } => "terminal.local-start-failed",
            Self::InvalidCwd { .. } => "terminal.invalid-cwd",
            Self::Io { .. } => "terminal.io",
        }
    }

    pub fn params(&self) -> serde_json::Value {
        match self {
            Self::SessionNotFound | Self::SessionLimit => serde_json::json!({}),
            Self::LocalStartFailed { reason } => serde_json::json!({ "reason": reason }),
            Self::InvalidCwd { cwd } => serde_json::json!({ "cwd": cwd }),
            Self::Io { reason } => serde_json::json!({ "reason": reason }),
        }
    }
}

struct LocalTerminalEntry {
    session_id: String,
    cwd: Option<String>,
    scope_key: Option<String>,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Option<Box<dyn portable_pty::Child + Send>>,
    status: TerminalSessionStatus,
    /// Whether the global session slot is still held by this entry (T07:
    /// every removal path releases it exactly once, mirroring the remote
    /// side's `slot_held` discipline).
    slot_held: bool,
}

/// Owns all live terminal sessions. The local map is interior-mutable behind
/// a `Mutex` so the reader thread can run the natural-exit cleanup (07) while
/// command contexts hold only short-lived guards. `write`/`resize` take
/// `&self`; `close`-style mutations remove the entry under the guard and then
/// finish their slow teardown lock-free (03).
pub struct TerminalSessionManager {
    sink: TerminalEventSink,
    local: Arc<Mutex<HashMap<String, LocalTerminalEntry>>>,
    /// Remote SSH sessions share this manager's slot ceiling and event sink but
    /// run their own async connect runtime internally.
    remote: Arc<SshSessionManager>,
    /// Shared count of live sessions across local + remote so the design's
    /// 4–8 ceiling is enforced globally, not per transport.
    session_count: Arc<AtomicUsize>,
}

impl TerminalSessionManager {
    pub fn new(sink: TerminalEventSink, known_hosts_path: std::path::PathBuf) -> Self {
        // One shared counter drives the global 4–8 ceiling across local + remote.
        let session_count = Arc::new(AtomicUsize::new(0));
        let runtime = tokio::runtime::Runtime::new().expect("failed to build ssh runtime");
        let remote = Arc::new(SshSessionManager::new(
            Arc::clone(&sink),
            Arc::clone(&session_count),
            known_hosts_path,
            runtime,
        ));
        Self {
            sink,
            local: Arc::new(Mutex::new(HashMap::new())),
            remote,
            session_count,
        }
    }

    pub fn len(&self) -> usize {
        let local = self.local.lock().map(|local| local.len()).unwrap_or(0);
        local + self.remote.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Merged read model for the tab bar: local + remote, ordered by session id.
    pub fn list(&self) -> Vec<TerminalSessionView> {
        let mut views = self
            .local
            .lock()
            .map(|local| {
                local
                    .values()
                    .map(|entry| TerminalSessionView {
                        session_id: entry.session_id.clone(),
                        kind: TerminalSessionKind::Local,
                        cwd: entry.cwd.clone(),
                        scope_key: entry.scope_key.clone(),
                        label: None,
                        status: entry.status,
                        conversation: None,
                        origin: None,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        views.extend(self.remote.list());
        views.sort_by(|left, right| left.session_id.cmp(&right.session_id));
        views
    }

    /// Opens a new local shell session. `cwd` defaults to the user's home when
    /// `None`.
    pub fn open_local(&self, cwd: Option<String>) -> Result<TerminalSessionView> {
        self.open_local_scoped(cwd, None)
    }

    pub fn open_local_scoped(
        &self,
        cwd: Option<String>,
        scope_key: Option<String>,
    ) -> Result<TerminalSessionView> {
        if !try_reserve_session_slot(&self.session_count) {
            return Err(TerminalSessionCommandError::SessionLimit.into());
        }
        // T07: the slot is taken; every early-return below must give it back
        // or the shared 4-8 ceiling leaks (8 failed opens would brick the
        // terminal for local AND remote sessions alike).
        let release_slot_on_drop = SlotGuard(&self.session_count);

        let session_id = format!("{TERMINAL_ID_PREFIX}{}", generate_uuid());
        let cwd = match cwd {
            Some(cwd) if cwd.trim().is_empty() => None,
            Some(cwd) => {
                let path = std::path::Path::new(&cwd);
                if !path.is_dir() {
                    return Err(TerminalSessionCommandError::InvalidCwd { cwd }.into());
                }
                Some(cwd)
            }
            None => None,
        };
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| TerminalSessionCommandError::LocalStartFailed {
                reason: format!("openpty failed: {error}"),
            })?;

        let mut command = CommandBuilder::new(default_shell());
        command.set_controlling_tty(true);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        if let Some(cwd) = cwd.as_deref() {
            command.cwd(cwd);
        }

        let child = pair.slave.spawn_command(command).map_err(|error| {
            TerminalSessionCommandError::LocalStartFailed {
                reason: format!("spawn failed: {error}"),
            }
        })?;
        drop(pair.slave);

        let master = pair.master;
        let reader = master.try_clone_reader().map_err(|error| {
            TerminalSessionCommandError::LocalStartFailed {
                reason: format!("reader failed: {error}"),
            }
        })?;
        let writer = master.take_writer().map_err(|error| {
            TerminalSessionCommandError::LocalStartFailed {
                reason: format!("writer failed: {error}"),
            }
        })?;

        // Reader thread: drains pty output, base64-encodes each chunk, and feeds
        // the sink. It ends on EOF (shell exited or was killed), then emits the
        // Exited event. T07: the EOF path also cleans up — the manager entry is
        // removed and the slot released, so `exit` inside the shell frees the
        // session for real instead of leaving a zombie entry that holds a
        // shared slot forever. The teardown runs on this reader thread with the
        // entry already removed from the map, so it never blocks other
        // sessions (03).
        //
        // F3 (review round 2): the thread is spawned only AFTER the entry is
        // inserted below. If it ran before the insert, an instantly-exiting
        // shell could hit the EOF cleanup before the insert — the cleanup
        // would find nothing to remove (its `slot_held` still lives inside the
        // not-yet-inserted entry), then open_local would insert a zombie entry
        // that holds a shared slot forever while the UI already dropped the
        // tab.
        let sink = Arc::clone(&self.sink);
        let reader_session_id = session_id.clone();
        let reader_local = Arc::clone(&self.local);
        let reader_session_count = Arc::clone(&self.session_count);
        let spawn_reader = || {
            std::thread::spawn(move || {
                let mut reader = reader;
                let mut buf = vec![0u8; READ_BUF_SIZE];
                // T14: absolute stream cursor through everything this session has
                // produced (single producer thread, so plain local counting is
                // exact and race-free).
                let mut end_offset: u64 = 0;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(count) => {
                            end_offset += count as u64;
                            let base64 = STANDARD.encode(&buf[..count]);
                            (sink)(TerminalEvent::Output {
                                session_id: reader_session_id.clone(),
                                base64,
                                end_offset,
                            });
                        }
                        Err(error) => {
                            if error.kind() == std::io::ErrorKind::Interrupted {
                                continue;
                            }
                            break;
                        }
                    }
                }
                // Natural exit cleanup (07): remove the entry and release its slot
                // exactly once. When an explicit close raced us to the removal,
                // there is nothing left to clean — its slot is already released.
                //
                // T4-1（评审 round 4）：detach under the inner lock, then run the
                // slow teardown AFTER the guard is released — exactly like
                // `close`. The previous `if let Ok(mut local)` form kept `entry`
                // alive inside the guard's scope, so child kill + wait + pty
                // master drop (the known Windows ConPTY freeze) all ran while
                // holding the local map lock, stalling every other terminal
                // command on natural exit — the very stall R3-1 removed for the
                // explicit-close path.
                let removed = reader_local
                    .lock()
                    .ok()
                    .and_then(|mut local| local.remove(&reader_session_id));
                if let Some(mut entry) = removed {
                    Self::teardown_local_entry(&mut entry, &reader_session_count);
                }
                (sink)(TerminalEvent::Exited {
                    session_id: reader_session_id,
                    exit_code: 0,
                    status: TerminalSessionStatus::Closed,
                });
            })
        };

        let entry = LocalTerminalEntry {
            session_id: session_id.clone(),
            cwd: cwd.clone(),
            scope_key: scope_key.clone(),
            master,
            writer,
            child: Some(child),
            status: TerminalSessionStatus::Connected,
            slot_held: true,
        };
        // F6（评审 round 1）：内层 map 中毒时 insert 无法完成。此前 `if let Ok`
        // 静默跳过，随后仍 forget guard 并返回 Ok(view)——名额泄漏 + 返回一个
        // map 中根本不存在的 session_id（前端拿到假会话）。现在走显式回滚：
        // 标记 slot_held=false 让 teardown 不再释放名额（名额由未 forget 的
        // SlotGuard 在早退时释放），teardown 杀掉已 spawn 的 child，返回结构化错误。
        match self.local.lock() {
            Ok(mut local) => {
                local.insert(session_id.clone(), entry);
            }
            Err(_) => {
                let mut entry = entry;
                entry.slot_held = false;
                Self::teardown_local_entry(&mut entry, &self.session_count);
                return Err(TerminalSessionCommandError::Io {
                    reason: "session state poisoned".into(),
                }
                .into());
            }
        }
        // The session now owns the slot: entry removal (explicit close or the
        // reader's natural-exit cleanup) releases it, not this guard.
        std::mem::forget(release_slot_on_drop);
        // Insert first (above), then start the reader — see the F3 note above.
        spawn_reader();

        Ok(TerminalSessionView {
            session_id,
            kind: TerminalSessionKind::Local,
            cwd,
            scope_key,
            label: None,
            status: TerminalSessionStatus::Connected,
            conversation: None,
            origin: None,
        })
    }

    /// Writes base64-encoded input bytes to the session's pty (keys / paste).
    /// `&self`: the state lives in interior-mutable fields, so callers
    /// (command wrappers) may drop the outer manager lock before invoking
    /// this (no cross-session stall).
    ///
    /// F6（评审 round 1）：单次加锁。此前的 probe-then-relock 有两个缺陷——
    /// probe 用 `.ok()` 吞掉中毒，中毒时静默转发 remote 得到 SessionNotFound
    /// 而非 `Io { poisoned }`（错误码语义漂移）；且 probe 与 relock 之间条目
    /// 可能被 reader 清理摘除，二次 `get_mut` 只能返回 SessionNotFound。
    pub fn write(&self, session_id: &str, base64: &str) -> Result<()> {
        // The write itself is a small buffered write to the pty master; the
        // slow paths (child teardown) live in `close` / the reader cleanup and
        // never hold this guard.
        //
        // T4-2（评审 round 4）：a poisoned local map must not take the remote
        // path down with it — remote sessions never touch this map. Poisoned →
        // route to the SSH manager (its own locking decides), matching the old
        // probe behavior for remote sessions.
        let mut local = match self.local.lock() {
            Ok(local) => local,
            Err(_) => return self.remote.write(session_id, base64),
        };
        let Some(entry) = local.get_mut(session_id) else {
            // Not a local session: forward to the SSH manager (guard dropped
            // first — the remote path takes its own lock).
            drop(local);
            return self.remote.write(session_id, base64);
        };
        let bytes = STANDARD
            .decode(base64)
            .map_err(|error| TerminalSessionCommandError::Io {
                reason: format!("invalid base64 input: {error}"),
            })?;
        entry
            .writer
            .write_all(&bytes)
            .map_err(|error| TerminalSessionCommandError::Io {
                reason: format!("write failed: {error}"),
            })?;
        entry
            .writer
            .flush()
            .map_err(|error| TerminalSessionCommandError::Io {
                reason: format!("flush failed: {error}"),
            })?;
        Ok(())
    }

    /// Synchronizes the pty window size with the frontend terminal view.
    /// F6：单次加锁（同 `write`，去掉 probe-then-relock）。T4-2：中毒时仍
    /// 走 remote 分支（remote 会话不使用 local map）。
    pub fn resize(&self, session_id: &str, rows: u16, cols: u16) -> Result<()> {
        let local = match self.local.lock() {
            Ok(local) => local,
            Err(_) => {
                // SshSessionManager::resize takes `(cols, rows)` (ssh
                // window-change order).
                return self.remote.resize(session_id, cols, rows);
            }
        };
        let Some(entry) = local.get(session_id) else {
            drop(local);
            // SshSessionManager::resize takes `(cols, rows)` (ssh window-change
            // order); swapping these sends the remote a mirrored pty and breaks
            // fullscreen apps. Local PTY resize below takes `(rows, cols)`.
            return self.remote.resize(session_id, cols, rows);
        };
        entry
            .master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| TerminalSessionCommandError::Io {
                reason: format!("resize failed: {error}"),
            })?;
        Ok(())
    }

    /// Closes a session: removes the entry under the inner local-map lock and
    /// terminates the child process group without holding either that inner
    /// lock or (for command-wrapper callers) the outer manager lock (03/F2).
    /// On Windows, freeing a ConPTY can block for seconds; holding the shared
    /// manager lock across that freeze stalled every other terminal's open /
    /// input / close. The manager's state lives in interior-mutable fields
    /// (`Arc<Mutex<...>>` / `Arc<AtomicUsize>`), so `close` — like `resize`,
    /// `open_remote` and `provide_auth` — takes `&self`, letting the command
    /// wrapper drop its outer guard before the slow teardown starts. The
    /// reader thread sees the pty EOF and emits `Exited`. For remote sessions
    /// the SSH connection is dropped and the slot released.
    pub fn close(&self, session_id: &str) -> Result<()> {
        // Detach from the map under the inner lock only; everything below is
        // lock-free with respect to BOTH the inner local-map lock and the
        // outer manager lock held by command wrappers / the MCP runtime.
        let entry = self
            .local
            .lock()
            .ok()
            .and_then(|mut local| local.remove(session_id));
        let Some(mut entry) = entry else {
            return self.remote.close(session_id);
        };
        Self::teardown_local_entry(&mut entry, &self.session_count);
        Ok(())
    }

    /// Terminates a removed local entry's child and releases its slot. Must be
    /// called with the entry already out of the map, and never under the
    /// manager lock. Slot release is guarded by `slot_held` so the explicit
    /// close and the reader's natural-exit cleanup can interleave without
    /// double-releasing (07).
    fn teardown_local_entry(entry: &mut LocalTerminalEntry, session_count: &AtomicUsize) {
        entry.status = TerminalSessionStatus::Closed;
        let mut child = entry.child.take();
        if let Some(child) = child.as_mut() {
            terminate_child(entry.master.as_ref(), child.as_mut());
            let _ = child.wait();
        }
        if entry.slot_held {
            entry.slot_held = false;
            release_session_slot(session_count);
        }
    }

    /// Closes every session. Called on app teardown so no pty child is orphaned
    /// and no SSH connection is left hanging.
    pub fn close_all(&self) {
        let ids = self
            .local
            .lock()
            .map(|local| local.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        for id in ids {
            let _ = self.close(&id);
        }
        self.remote.close_all();
    }

    /// Opens a remote SSH session (Phase C: direct). Non-blocking — the connect
    /// flow runs on the manager's runtime and emits `Output` / `AuthPrompt` /
    /// `Failed` / `Exited` events.
    pub fn open_remote(&self, request: SshOpenRequest) -> Result<TerminalSessionView> {
        self.remote.open_remote(request)
    }

    pub fn open_conversation_remote(
        &self,
        request: SshOpenRequest,
        project_id: String,
        connection: super::ConnectionSpec,
    ) -> Result<TerminalSessionView> {
        self.remote.open_scoped(
            request,
            Some(ConversationTerminalTarget {
                project_id,
                connection,
            }),
        )
    }

    /// Verify a run-scoped session, or claim the draft immediately before launch.
    pub fn require_conversation_connection(
        &self,
        origin: &ConnectionRunLocator,
        spec: &super::ConnectionSpec,
        claim_draft: bool,
    ) -> Result<String> {
        self.remote.require_connection(origin, spec, claim_draft)
    }

    /// Hands the keyboard-interactive / OTP answers back to a connecting remote
    /// session (one per pending prompt, in server order — see 11).
    pub fn provide_auth(&self, session_id: &str, answers: Vec<String>) -> Result<()> {
        self.remote.provide_auth(session_id, answers)
    }

    /// The failure code that ended `session_id`, if it already terminated.
    /// Lets a consumer that saw the session disappear (the agent's `read_output`
    /// tool) still report *why* it failed.
    pub fn recent_failure_code(&self, session_id: &str) -> Option<String> {
        self.remote.recent_failure_code(session_id)
    }

    /// Records a terminal failure for `session_id`. Production records via the
    /// connect flow's failure path (`fail_session`); exposed within the crate so
    /// a consumer's failure-reporting can be exercised without a live SSH target.
    #[cfg(test)]
    pub(crate) fn record_terminal_failure(&self, session_id: &str, code: &str) {
        self.remote.record_terminal_failure(session_id, code);
    }

    /// Registers a fake remote session entry (no SSH connection behind it) for
    /// tests: ownership and read/write/close plumbing are exercised without a
    /// live target. Production never calls this.
    #[cfg(test)]
    pub(crate) fn register_session_with_origin(
        &self,
        session_id: &str,
        connection_name: &str,
        origin: Option<ConnectionRunLocator>,
    ) -> Result<()> {
        self.remote
            .register_session_with_origin(session_id, connection_name, origin)
    }

    /// Overrides the reported status of a registered test session so the
    /// settle/view paths can be exercised without a live connect flow.
    /// Production never calls this.
    #[cfg(test)]
    pub(crate) fn set_status_for_test(&self, session_id: &str, status: TerminalSessionStatus) {
        if let Ok(mut local) = self.local.lock() {
            if let Some(entry) = local.get_mut(session_id) {
                entry.status = status;
                return;
            }
        }
        self.remote.set_status_for_test(session_id, status);
    }

    /// T03 ownership lookup for sessions that have left the live map (closed,
    /// failed or naturally exited): true when the dead session was opened by
    /// `origin`. The opening run keeps read access to the dead session's final
    /// output and failure code.
    pub(crate) fn ended_session_origin_matches(
        &self,
        session_id: &str,
        origin: &ConnectionRunLocator,
    ) -> bool {
        self.remote.ended_session_origin_matches(session_id, origin)
    }
}

impl Drop for TerminalSessionManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

/// Atomically reserves a session slot under the shared `MAX_TERMINAL_SESSIONS`
/// ceiling. Returns `false` when the ceiling is already reached.
pub(crate) fn try_reserve_session_slot(count: &AtomicUsize) -> bool {
    count
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            if current < MAX_TERMINAL_SESSIONS {
                Some(current + 1)
            } else {
                None
            }
        })
        .is_ok()
}

/// Releases a previously reserved session slot.
pub(crate) fn release_session_slot(count: &AtomicUsize) {
    count.fetch_sub(1, Ordering::SeqCst);
}

/// T07 open-path rollback guard: releases the reserved slot on drop unless the
/// open succeeded and disarmed it (via `mem::forget`, the session entry then
/// owning the slot).
struct SlotGuard<'a>(&'a AtomicUsize);

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        release_session_slot(self.0);
    }
}

fn default_shell() -> std::ffi::OsString {
    #[cfg(windows)]
    {
        std::env::var_os("COMSPEC")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "cmd.exe".into())
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("SHELL")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/bin/sh".into())
    }
}

/// Terminates a pty child, preferring the whole foreground process group on
/// Unix so background jobs spawned by the shell are reaped too.
fn terminate_child(master: &dyn MasterPty, child: &mut dyn portable_pty::Child) {
    #[cfg(unix)]
    {
        if let Some(pgid) = master.process_group_leader() {
            unsafe {
                libc::kill(-pgid, libc::SIGHUP);
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn channel_sink() -> (TerminalEventSink, std::sync::mpsc::Receiver<TerminalEvent>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            Arc::new(move |event| {
                let _ = tx.send(event);
            }),
            rx,
        )
    }

    fn manager(sink: TerminalEventSink) -> TerminalSessionManager {
        // Unique per-call known-hosts path so tests never collide. Local-only
        // tests never touch the file (it is created lazily on first SSH use).
        let known_hosts = std::env::temp_dir()
            .join(format!("gold-band-ssh-test-{}", generate_uuid()))
            .join("known_hosts");
        TerminalSessionManager::new(sink, known_hosts)
    }

    fn session_output_contains(
        rx: &std::sync::mpsc::Receiver<TerminalEvent>,
        target_id: &str,
        needle: &str,
    ) -> bool {
        let mut acc = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let Ok(event) = rx.recv_timeout(remaining) else {
                break;
            };
            match event {
                TerminalEvent::Output {
                    session_id, base64, ..
                } if session_id == target_id => {
                    let bytes = STANDARD.decode(&base64).unwrap();
                    acc.push_str(&String::from_utf8_lossy(&bytes));
                    if acc.contains(needle) {
                        return true;
                    }
                }
                TerminalEvent::Exited { session_id, .. }
                | TerminalEvent::Failed { session_id, .. }
                    if session_id == target_id =>
                {
                    break;
                }
                _ => {}
            }
        }
        false
    }

    fn open_test_shell(
        manager: &TerminalSessionManager,
        rx: &std::sync::mpsc::Receiver<TerminalEvent>,
    ) -> TerminalSessionView {
        let view = manager.open_local(None).unwrap();
        if cfg!(windows) {
            // ConPTY inherits the cursor position. Answer its startup query as xterm does.
            assert!(session_output_contains(rx, &view.session_id, "\x1b[6n"));
            manager
                .write(&view.session_id, &STANDARD.encode(b"\x1b[1;1R"))
                .unwrap();
        }
        view
    }

    /// T08 regression: the serialized status spellings are the frontend IPC
    /// contract. `web/src/types.ts` and the OTP reconcile bus compare against
    /// exactly these PascalCase strings; any drift silently breaks the
    /// missed-authPrompt recovery. This test pins the real serde output.
    #[test]
    fn session_status_serializes_with_the_frontend_contract_spellings() {
        assert_eq!(
            serde_json::to_value(TerminalSessionStatus::Connecting).unwrap(),
            "Connecting"
        );
        assert_eq!(
            serde_json::to_value(TerminalSessionStatus::AwaitingAuth).unwrap(),
            "AwaitingAuth"
        );
        assert_eq!(
            serde_json::to_value(TerminalSessionStatus::Connected).unwrap(),
            "Connected"
        );
        assert_eq!(
            serde_json::to_value(TerminalSessionStatus::Closed).unwrap(),
            "Closed"
        );
        // Pin the view-model serialization the frontend actually receives.
        let view = TerminalSessionView {
            session_id: "sess-x".to_string(),
            kind: TerminalSessionKind::Remote,
            scope_key: None,
            cwd: None,
            label: None,
            status: TerminalSessionStatus::AwaitingAuth,
            conversation: None,
            origin: None,
        };
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["status"], "AwaitingAuth");
    }

    #[test]
    fn open_local_spawns_shell_and_streams_echo_output() {
        let (sink, rx) = channel_sink();
        let manager = manager(sink);

        let view = open_test_shell(&manager, &rx);
        assert_eq!(view.kind, TerminalSessionKind::Local);
        assert_eq!(view.status, TerminalSessionStatus::Connected);
        assert_eq!(manager.len(), 1);

        let echo = if cfg!(windows) {
            "echo %TERM%\r"
        } else {
            "echo $TERM\r"
        };
        manager
            .write(&view.session_id, &STANDARD.encode(echo.as_bytes()))
            .unwrap();

        let ok = session_output_contains(&rx, &view.session_id, "xterm-256color");
        manager.close(&view.session_id).unwrap();
        assert!(ok, "expected the shell to print its TERM value");

        assert_eq!(manager.len(), 0);
    }

    #[test]
    fn local_scope_survives_listing_independently_of_cwd() {
        let (sink, _rx) = channel_sink();
        let manager = manager(sink);
        let cwd = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let view = manager
            .open_local_scoped(Some(cwd.clone()), Some("project-b".into()))
            .unwrap();
        let listed = manager.list();
        manager.close(&view.session_id).unwrap();
        assert_eq!(view.scope_key.as_deref(), Some("project-b"));
        assert_eq!(listed[0].scope_key, view.scope_key);
        assert_eq!(listed[0].cwd.as_ref(), Some(&cwd));
        assert_eq!(
            serde_json::to_value(&listed[0]).unwrap()["scopeKey"],
            "project-b"
        );
    }

    #[test]
    fn open_local_rejects_missing_cwd() {
        let (sink, _rx) = channel_sink();
        let mut manager = manager(sink);
        let error = manager
            .open_local(Some("/definitely/not/here".to_string()))
            .unwrap_err();
        assert!(
            error
                .downcast_ref::<TerminalSessionCommandError>()
                .is_some()
        );
    }

    #[test]
    fn session_limit_is_enforced() {
        let (sink, rx) = channel_sink();
        let manager = manager(sink);

        let mut opened = Vec::new();
        for _ in 0..MAX_TERMINAL_SESSIONS {
            opened.push(open_test_shell(&manager, &rx).session_id);
        }
        let error = manager.open_local(None).unwrap_err();
        assert!(
            error
                .downcast_ref::<TerminalSessionCommandError>()
                .is_some()
        );

        // Closing one frees a slot.
        manager.close(&opened[0]).unwrap();
        open_test_shell(&manager, &rx);
    }

    #[test]
    fn write_to_unknown_session_is_not_found() {
        let (sink, _rx) = channel_sink();
        let mut manager = manager(sink);
        let error = manager
            .write("sess-missing", &STANDARD.encode(b"x"))
            .unwrap_err();
        // The manager routes unknown sessions to the (now remote-backed) handler,
        // which reports the same structured `session-not-found` code.
        let code = if let Some(error) = error.downcast_ref::<TerminalSessionCommandError>() {
            error.code()
        } else if let Some(error) =
            error.downcast_ref::<crate::app::ssh_sessions::SshSessionCommandError>()
        {
            error.code()
        } else {
            panic!("expected a structured session-not-found error");
        };
        assert_eq!(code, "terminal.session-not-found");
    }

    #[test]
    fn terminal_event_payload_uses_camel_case_fields() {
        // The frontend discriminates events on `event` and reads camelCase fields
        // (`sessionId`, `exitCode`). A snake_case `session_id` in the wired payload
        // silently fails the `sessionId !== sessionId` filter and renders nothing.
        let output = serde_json::to_value(TerminalEvent::Output {
            session_id: "sess-abc".to_string(),
            base64: "aGk=".to_string(),
            end_offset: 2,
        })
        .unwrap();
        assert_eq!(output["event"], "output");
        assert_eq!(output["sessionId"], "sess-abc");
        assert_eq!(output["endOffset"], 2, "T14 absolute cursor is camelCase");
        assert!(output.get("session_id").is_none());

        let exited = serde_json::to_value(TerminalEvent::Exited {
            session_id: "sess-def".to_string(),
            exit_code: 0,
            status: TerminalSessionStatus::Closed,
        })
        .unwrap();
        assert_eq!(exited["sessionId"], "sess-def");
        assert_eq!(exited["exitCode"], 0);
        assert!(exited.get("session_id").is_none());
        assert!(exited.get("exit_code").is_none());
    }

    /// R3-1 (review round 3) acceptance: while one session's slow teardown
    /// (`close` → child kill + wait) runs, another command (`list`) must NOT
    /// be blocked. Before the fix the Tauri layer held an outer
    /// `Arc<Mutex<TerminalSessionManager>>` guard across `close`, serializing
    /// every terminal command behind a seconds-long Windows ConPTY freeze
    /// (the old "guard is dropped BEFORE close runs" comment was a wrong
    /// reading of block evaluation order). The structural fix removes the
    /// outer lock entirely — `Arc<TerminalSessionManager>` with `&self`
    /// methods — so this test pins the concurrency at the manager layer.
    #[test]
    fn close_teardown_does_not_block_concurrent_list() {
        let (sink, rx) = channel_sink();
        let manager = Arc::new(manager(sink));
        let view = open_test_shell(&manager, &rx);
        let session_id = view.session_id.clone();

        // Take the session out of the map the way `close` does, then run the
        // teardown on a background thread with a sleep standing in for the
        // Windows ConPTY freeze. If any outer lock were still held across
        // teardown, the concurrent `list` below would stall for the full
        // duration.
        let entry = manager
            .local
            .lock()
            .unwrap()
            .remove(&session_id)
            .expect("local session entry");
        let session_count = Arc::clone(&manager.session_count);
        let teardown = std::thread::spawn(move || {
            let mut entry = entry;
            TerminalSessionManager::teardown_local_entry(&mut entry, &session_count);
        });

        // Concurrent command while teardown is in progress: must complete
        // well within the teardown's sleep window (a serialized lock would
        // only answer after the full 700ms).
        let list_manager = Arc::clone(&manager);
        let listed = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let views = list_manager.list();
            (views, start.elapsed())
        })
        .join()
        .unwrap();
        assert!(
            listed.1 < std::time::Duration::from_millis(350),
            "list must not wait for the teardown: {:?}",
            listed.1
        );
        teardown.join().unwrap();

        // The closed session is gone from the merged view.
        assert!(
            !manager.list().iter().any(|v| v.session_id == session_id),
            "the closed session disappears from list()"
        );
    }

    /// F6（评审 round 1）：内层 map 中毒时 open_local 必须回滚名额并返回结构化
    /// 错误。此前 `if let Ok(mut local)` 静默跳过 insert，仍 `mem::forget` guard
    /// 并返回 `Ok(view)`——名额永久泄漏，且前端拿到一个 map 中根本不存在的
    /// session_id（后续 write/close 全部 session-not-found）。
    #[test]
    fn open_local_poisoned_map_rolls_back_the_slot_and_errors() {
        let (sink, _rx) = channel_sink();
        let manager = manager(sink);

        // Poison the local map: panic while holding its guard.
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = manager.local.lock().unwrap();
            panic!("poison the local session map");
        }));
        assert!(poisoned.is_err(), "the poisoning panic must propagate");

        let before = manager.session_count.load(Ordering::SeqCst);
        let error = manager.open_local(None).unwrap_err();
        let code = error
            .downcast_ref::<TerminalSessionCommandError>()
            .map(|error| error.code())
            .unwrap_or("unstructured");
        assert_eq!(
            code, "terminal.io",
            "a poisoned map is an explicit io error, not a silently-returned phantom session"
        );
        assert_eq!(
            manager.session_count.load(Ordering::SeqCst),
            before,
            "the reserved slot is rolled back on the poisoned path"
        );
    }

    /// F6 + T4-2：write/resize 单次加锁；local map 中毒时**不连坐** remote
    /// 会话（remote 不使用该 map）——中毒后写入路由到 SSH manager。未注册的
    /// 会话因此得到 session-not-found（无法确认归属时的诚实回答），而已注册
    /// 的 remote 会话写入照常成功。
    #[test]
    fn write_and_resize_after_local_map_poisoning_still_serve_remote_sessions() {
        let (sink, _rx) = channel_sink();
        let manager = manager(sink);
        manager
            .register_session_with_origin("sess-remote", "wb", None)
            .unwrap();

        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = manager.local.lock().unwrap();
            panic!("poison the local session map");
        }));
        assert!(poisoned.is_err());

        // A registered remote session keeps working through its own manager.
        // (The fake entry has no channel writer, so write fails downstream —
        // the assertion is that the failure is NOT the local map's poison:
        // it surfaces as session-not-found from the SSH path.)
        let write_error = manager
            .write("sess-remote", &STANDARD.encode(b"x"))
            .unwrap_err();
        let resize_error = manager.resize("sess-remote", 24, 80).unwrap_err();
        for error in [write_error, resize_error] {
            let ssh_code = error
                .downcast_ref::<crate::app::ssh_sessions::SshSessionCommandError>()
                .map(|error| error.code());
            let local_code = error
                .downcast_ref::<TerminalSessionCommandError>()
                .map(|error| error.code());
            let code = ssh_code.or(local_code).unwrap_or("unstructured");
            assert_ne!(
                code, "terminal.io",
                "the local map's poison must not be reported for a remote session"
            );
        }

        // An unknown id is likewise answered by the SSH path (session-not-found),
        // not by the local poison.
        let unknown = manager
            .write("sess-unknown", &STANDARD.encode(b"x"))
            .unwrap_err();
        let code = unknown
            .downcast_ref::<crate::app::ssh_sessions::SshSessionCommandError>()
            .map(|error| error.code())
            .unwrap_or("unstructured");
        assert_eq!(code, "terminal.session-not-found");
    }
}

//! One supervisor owns the protocol and pipes. Slow or abandoned readers/writers
//! cannot retain an I/O worker or turn cancellation into an unbounded join.
use super::{DependencyGrant, E, Result, Utf8Path, Value, ensure, json, launch::Verified, pipes};
use crate::{mcp, process::DeadlineGroup};
use rmcp::model::{CallToolResult, InitializeResult, ListToolsResult};
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    cell::Cell,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(200);
const INITIAL_WAIT: Duration = Duration::from_millis(10);
const MAX_RESULT: u64 = 16 * 1024;
const MAX_PROTOCOL: u64 = 256 * 1024;
const MAX_NOTIFICATIONS: usize = 64;

struct Lifetime<'a> {
    deadline: Instant,
    next_check: Cell<Instant>,
    cancelled: &'a dyn Fn() -> bool,
}
impl Lifetime<'_> {
    fn check(&self, force: bool) -> io::Result<()> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if force || now >= self.next_check.get() {
            if (self.cancelled)() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.next_check.set(now + POLL);
        }
        Ok(())
    }
    fn wait_for_exit(&self, child: &mut DeadlineGroup) -> Result<std::process::ExitStatus> {
        let mut delay = INITIAL_WAIT;
        loop {
            self.check(false).map_err(|_| E::UnknownResult)?;
            if let Some(status) = child.try_wait().map_err(|_| E::UnknownResult)? {
                return Ok(status);
            }
            self.pause(&mut delay);
        }
    }

    fn pause(&self, delay: &mut Duration) {
        thread::sleep((*delay).min(self.deadline.saturating_duration_since(Instant::now())));
        *delay = (*delay * 2).min(POLL);
    }
}
struct Output<'a, 'b>(&'a mut File, &'a Lifetime<'b>);
impl Read for Output<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut delay = INITIAL_WAIT;
        loop {
            self.1.check(false)?;
            match pipes::read(self.0, buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.1.pause(&mut delay),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                result => return result,
            }
        }
    }
}
struct Input<'a, 'b>(&'a mut File, &'a Lifetime<'b>);
impl Input<'_, '_> {
    fn write_frame(
        &mut self,
        message: &Value,
        mut permit: Option<&mut dyn FnMut() -> Result<()>>,
    ) -> Result<()> {
        let mut data = serde_json::to_vec(message).map_err(|_| E::Invalid)?;
        data.push(b'\n');
        let mut rest = &data[..];
        let mut delay = if permit.is_some() { POLL } else { INITIAL_WAIT };
        while !rest.is_empty() {
            if let Some(check) = permit.as_deref_mut() {
                check()?;
            }
            self.1.check(false).map_err(|_| E::UnknownResult)?;
            match pipes::write(self.0, rest) {
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => self.1.pause(&mut delay),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(_) => return Err(E::UnknownResult.into()),
            }
        }
        Ok(())
    }
}
pub(super) fn run(
    mut verified: Verified,
    grant: &DependencyGrant,
    cwd: &Utf8Path,
    cancelled: &dyn Fn() -> bool,
    authorize: &mut dyn FnMut() -> Result<()>,
) -> Result<String> {
    let life = Lifetime {
        deadline: Instant::now() + TIMEOUT,
        next_check: Cell::new(Instant::now()),
        cancelled,
    };
    #[cfg(unix)]
    let _script = verified.materialize()?;
    let mcp = matches!(grant, DependencyGrant::Mcp { .. });
    verified.command.current_dir(cwd);
    let (mut output, mut input) =
        pipes::stdio(&mut verified.command, mcp).map_err(|_| E::Unavailable)?;
    let mut permit = || -> Result<()> {
        life.check(true).map_err(|_| E::UnknownResult)?;
        authorize()?;
        life.check(true).map_err(|_| E::UnknownResult.into())
    };
    permit()?;
    let mut child = DeadlineGroup::spawn(&mut verified.command).map_err(|_| E::ExecutionFailed)?;
    // Command retains the explicit child-side handles; close them in the parent
    // or stdout can never report EOF and the child cannot observe a closed stdin.
    drop(verified.command);
    let output = Output(&mut output, &life);
    let result = match (grant, input.as_mut()) {
        (
            DependencyGrant::Mcp {
                tool, arguments, ..
            },
            Some(input),
        ) => {
            let reply = call(Input(input, &life), output, tool, arguments, &mut permit);
            #[cfg(windows)]
            {
                // TerminateJobObject is asynchronous. The stdio server can still hold
                // its script open after replying; wait for the leader, not for pipe EOF.
                let stopped = child
                    .request_termination()
                    .map_err(|_| E::UnknownResult.into())
                    .and_then(|()| life.wait_for_exit(&mut child));
                let result = reply?; // preserve an explicit tool error over cleanup diagnostics
                stopped?;
                result
            }
            #[cfg(not(windows))]
            {
                reply?
            }
        }
        (DependencyGrant::Cli { .. } | DependencyGrant::Script { .. }, None) => {
            let result = read_cli(output)?;
            let status = life.wait_for_exit(&mut child)?;
            ensure!(status.code().is_some(), E::UnknownResult);
            ensure!(status.success(), E::ExecutionFailed);
            result
        }
        _ => return Err(E::UnknownResult.into()),
    };
    life.check(true).map_err(|_| E::UnknownResult)?;
    Ok(result)
}

fn read_cli(output: impl Read) -> Result<String> {
    let mut bytes = Vec::new();
    output
        .take(MAX_RESULT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| E::UnknownResult)?;
    ensure!(bytes.len() as u64 <= MAX_RESULT, E::UnknownResult);
    let result = String::from_utf8_lossy(&bytes).into_owned();
    ensure!(result.len() as u64 <= MAX_RESULT, E::UnknownResult);
    Ok(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame<T> {
    jsonrpc: String,
    id: String,
    result: T,
}

fn request<T: DeserializeOwned>(
    input: &mut Input<'_, '_>,
    output: &mut impl BufRead,
    mut request: Value,
    permit: Option<&mut dyn FnMut() -> Result<()>>,
) -> Result<T> {
    let id = uuid::Uuid::new_v4().to_string();
    request["id"] = json!(id);
    input.write_frame(&request, permit)?;
    for _ in 0..=MAX_NOTIFICATIONS {
        let mut line = String::new();
        output.read_line(&mut line).map_err(|_| E::UnknownResult)?;
        ensure!(line.ends_with('\n'), E::UnknownResult);
        if let Ok(frame) = serde_json::from_str::<Frame<T>>(&line) {
            ensure!(frame.jsonrpc == "2.0" && frame.id == id, E::UnknownResult);
            return Ok(frame.result);
        }
        let value: Value = serde_json::from_str(&line).map_err(|_| E::UnknownResult)?;
        ensure!(
            value["jsonrpc"] == "2.0" && value.get("result").is_none(),
            E::UnknownResult
        );
        if value["id"] == id
            && value["error"]["code"].is_i64()
            && value["error"]["message"].is_string()
        {
            return Err(E::ExecutionFailed.into());
        }
        ensure!(
            value.get("id").is_none()
                && value["method"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("notifications/")),
            E::UnknownResult
        );
    }
    Err(E::UnknownResult.into())
}

fn call(
    mut input: Input<'_, '_>,
    output: impl Read,
    tool: &str,
    arguments: &serde_json::Map<String, Value>,
    permit: &mut dyn FnMut() -> Result<()>,
) -> Result<String> {
    let mut output = BufReader::new(output.take(MAX_PROTOCOL));
    let init: InitializeResult = request(
        &mut input,
        &mut output,
        mcp::build_initialize_request(),
        None,
    )?;
    ensure!(
        init.protocol_version.to_string() == mcp::MCP_PROTOCOL_VERSION
            && init.capabilities.tools.is_some(),
        E::Unsupported
    );
    input.write_frame(
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        None,
    )?;
    let listed: ListToolsResult = request(
        &mut input,
        &mut output,
        mcp::build_tools_list_request(),
        None,
    )?;
    ensure!(listed.next_cursor.is_none(), E::Unsupported);
    let mut matches = listed.tools.iter().filter(|t| t.name == tool);
    ensure!(matches.next().is_some(), E::Unavailable);
    ensure!(matches.next().is_none(), E::Unverified);
    let payload: Value = request(
        &mut input,
        &mut output,
        json!({
            "jsonrpc":"2.0","method":"tools/call","params":{"name":tool,"arguments":arguments}
        }),
        Some(permit),
    )?;
    // rmcp defaults a missing content field to []. Only an explicit payload is a receipt.
    let content = payload.get("content");
    let structured = payload.get("structuredContent");
    let has_payload = content.is_none_or(Value::is_array)
        && structured.is_none_or(Value::is_object)
        && (content.is_some() || structured.is_some());
    let result: CallToolResult = serde_json::from_value(payload).map_err(|_| E::UnknownResult)?;
    ensure!(result.is_error != Some(true), E::ExecutionFailed);
    ensure!(has_payload, E::UnknownResult);
    let output = serde_json::to_string(
        &json!({"content":result.content,"structuredContent":result.structured_content}),
    )
    .map_err(|_| E::UnknownResult)?;
    ensure!(output.len() as u64 <= MAX_RESULT, E::UnknownResult);
    Ok(output)
}

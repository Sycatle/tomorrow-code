//! JSON-RPC 2.0 with a language server over its stdin and stdout, framed by `Content-Length`
//! headers. The server's own requests are answered by an [`Inbound`]; its process is killed when
//! the connection is dropped.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

/// The error code of a request whose document changed while the server answered.
pub(super) const CONTENT_MODIFIED: i64 = -32801;
const METHOD_NOT_FOUND: i64 = -32601;
/// A body larger than this is a broken stream, not a message.
const MAX_BODY: usize = 256 << 20;

/// What a request got instead of its result.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RpcError {
    code: Option<i64>,
    message: String,
    timed_out: bool,
}

impl RpcError {
    fn new(code: Option<i64>, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            timed_out: false,
        }
    }

    fn timeout(limit: Duration) -> Self {
        Self {
            timed_out: true,
            ..Self::new(None, format!("no response after {}ms", limit.as_millis()))
        }
    }

    /// No answer came in time.
    pub(super) fn timed_out(&self) -> bool {
        self.timed_out
    }

    pub(super) fn code(&self) -> Option<i64> {
        self.code
    }

    pub(super) fn message(&self) -> &str {
        &self.message
    }
}

/// What takes the diagnostics a server publishes.
pub(super) type OnDiagnostics = Box<dyn Fn(&Value) + Send + Sync>;

/// How the client answers what the server asks of it, and takes what it tells.
pub(super) struct Inbound {
    /// What `workspace/configuration` reads, from the server's `settings`.
    settings: Option<Value>,
    diagnostics: Option<OnDiagnostics>,
}

impl Inbound {
    /// `diagnostics` takes the params of each `textDocument/publishDiagnostics`; without it,
    /// they are dropped.
    pub(super) fn new(settings: Option<Value>, diagnostics: Option<OnDiagnostics>) -> Self {
        Self {
            settings,
            diagnostics,
        }
    }

    /// A notification of the server: only its diagnostics are used.
    fn notified(&self, method: &str, params: &Value) {
        if method == "textDocument/publishDiagnostics"
            && let Some(diagnostics) = &self.diagnostics
        {
            diagnostics(params);
        }
    }

    /// As Claude Code answers: each `workspace/configuration` item is the section of the
    /// settings it names; capability registrations are taken and ignored; anything else is a
    /// method the client does not have.
    fn answer(&self, method: &str, params: &Value) -> Result<Value, RpcError> {
        match method {
            "workspace/configuration" => {
                let items = params["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                Ok(Value::Array(
                    items
                        .iter()
                        .map(|item| self.section(item["section"].as_str()))
                        .collect(),
                ))
            }
            "client/registerCapability" | "client/unregisterCapability" => Ok(Value::Null),
            _ => Err(RpcError::new(
                Some(METHOD_NOT_FOUND),
                format!("Unhandled method {method}"),
            )),
        }
    }

    fn section(&self, section: Option<&str>) -> Value {
        let Some(mut value) = self.settings.as_ref() else {
            return Value::Null;
        };
        for key in section
            .unwrap_or_default()
            .split('.')
            .filter(|key| !key.is_empty())
        {
            match value.get(key) {
                Some(inner) => value = inner,
                None => return Value::Null,
            }
        }
        value.clone()
    }
}

/// What starts a server's process.
pub(super) struct Launch<'a> {
    pub(super) command: &'a str,
    pub(super) args: &'a [String],
    /// The session's variables, then the server's own.
    pub(super) base_env: &'a HashMap<String, String>,
    pub(super) env: &'a BTreeMap<String, String>,
    pub(super) cwd: &'a Path,
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

/// A running server and the requests waiting for its answers.
pub(super) struct Connection {
    name: String,
    outgoing: mpsc::UnboundedSender<Vec<u8>>,
    pending: Pending,
    next_id: AtomicU64,
    /// Why the process ended, once it has.
    ended: watch::Receiver<Option<String>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Connection {
    /// Starts the server `name`. Its stderr is dropped, as Claude Code only logs it.
    pub(super) fn spawn(
        name: &str,
        launch: &Launch<'_>,
        inbound: Inbound,
    ) -> std::io::Result<Self> {
        let mut command = Command::new(launch.command);
        command.args(launch.args);
        // Under the memory cap of the commands when `CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE` says so.
        let mut child = tmrw_sandbox::MemoryCap::confined(tmrw_sandbox::ProcessClass::Lsp, command)
            .env_clear()
            .envs(launch.base_env)
            .envs(launch.env)
            .current_dir(launch.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| spawn_error(launch.command, error))?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::Error::other(
                "LSP server process stdio not available",
            ));
        };
        let (outgoing, mut queue) = mpsc::unbounded_channel::<Vec<u8>>();
        let pending = Pending::default();
        let (end, ended) = watch::channel(None);
        let writer = tokio::spawn(async move {
            while let Some(message) = queue.recv().await {
                if stdin.write_all(&message).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let reader = tokio::spawn(read_messages(
            stdout,
            pending.clone(),
            outgoing.clone(),
            inbound,
        ));
        let waiter = tokio::spawn(watch_exit(name.to_owned(), child, pending.clone(), end));
        Ok(Self {
            name: name.to_owned(),
            outgoing,
            pending,
            next_id: AtomicU64::new(1),
            ended,
            tasks: vec![writer, reader, waiter],
        })
    }

    /// Why the process ended, if it has.
    pub(super) fn ended(&self) -> Option<String> {
        self.ended.borrow().clone()
    }

    /// The result of `method`, or its error; `timeout` ends the wait.
    pub(super) async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, RpcError> {
        if let Some(reason) = self.ended() {
            return Err(RpcError::new(None, reason));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        self.lock().insert(id, answer);
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let waited = match timeout {
            Some(limit) => tokio::time::timeout(limit, answered).await.ok(),
            None => Some(answered.await),
        };
        match waited {
            Some(Ok(result)) => result,
            Some(Err(_)) => Err(RpcError::new(
                None,
                self.ended()
                    .unwrap_or_else(|| format!("LSP server {} connection closed", self.name)),
            )),
            None => {
                self.lock().remove(&id);
                Err(RpcError::timeout(timeout.unwrap_or_default()))
            }
        }
    }

    /// Asks the server to stop, as Claude Code does: `shutdown`, then `exit`, all within
    /// `timeout`, the process killed after that if it is still there.
    pub(super) async fn stop(&self, timeout: Duration) {
        let mut ended = self.ended.clone();
        let _ = tokio::time::timeout(timeout, async {
            let _ = self.request("shutdown", Value::Null, None).await;
            self.notify("exit", Value::Null);
            let _ = ended.wait_for(Option::is_some).await;
        })
        .await;
    }

    pub(super) fn notify(&self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn send(&self, message: Value) {
        // A closed queue means the process is gone: `ended` says so to the next request.
        let _ = self.outgoing.send(frame(&message));
    }

    fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Connection {
    /// The waiter holds the process: aborting it kills the server.
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Node's words for a command that cannot be run, which Claude Code's tool reports.
fn spawn_error(command: &str, error: std::io::Error) -> std::io::Error {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        _ => return error,
    };
    std::io::Error::new(error.kind(), format!("spawn {command} {code}"))
}

fn frame(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    let mut framed = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    framed.extend_from_slice(body.as_bytes());
    framed
}

/// Reads the server's messages until its stdout closes or breaks the framing.
async fn read_messages(
    stdout: ChildStdout,
    pending: Pending,
    outgoing: mpsc::UnboundedSender<Vec<u8>>,
    inbound: Inbound,
) {
    let mut stdout = BufReader::new(stdout);
    while let Some(message) = read_message(&mut stdout).await {
        let id = message.get("id").cloned();
        match (message["method"].as_str(), id) {
            (Some(method), Some(id)) => {
                let reply = match inbound.answer(method, &message["params"]) {
                    Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    Err(error) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": error.code, "message": error.message },
                    }),
                };
                let _ = outgoing.send(frame(&reply));
            }
            (Some(method), None) => inbound.notified(method, &message["params"]),
            (None, Some(id)) => {
                let Some(id) = id.as_u64() else { continue };
                let answer = pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
                let Some(answer) = answer else { continue };
                let result = match message.get("error") {
                    Some(error) => Err(RpcError::new(
                        error["code"].as_i64(),
                        error["message"].as_str().unwrap_or("unknown error"),
                    )),
                    None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = answer.send(result);
            }
            (None, None) => {}
        }
    }
}

/// One message, `None` at the end of the stream or on a broken frame. Lines before the headers
/// that are not headers, as a server may print, are skipped.
async fn read_message(stdout: &mut BufReader<ChildStdout>) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if stdout.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            match length {
                Some(_) => break,
                None => continue,
            }
        }
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length.filter(|length| *length <= MAX_BODY)?;
    let mut body = vec![0; length];
    stdout.read_exact(&mut body).await.ok()?;
    serde_json::from_slice(&body).ok()
}

/// Waits for the process to end, then fails what still waits with the reason.
async fn watch_exit(
    name: String,
    mut child: Child,
    pending: Pending,
    end: watch::Sender<Option<String>>,
) {
    let reason = match child.wait().await {
        Ok(status) => match (status.code(), exit_signal(&status)) {
            (Some(0), _) => format!("LSP server {name} connection closed"),
            (Some(code), _) => format!("LSP server {name} crashed with exit code {code}"),
            (None, Some(signal)) => {
                format!("LSP server {name} crashed with killed by signal {signal}")
            }
            (None, None) => format!("LSP server {name} crashed"),
        },
        Err(error) => format!("LSP server {name} crashed: {error}"),
    };
    let _ = end.send(Some(reason.clone()));
    let waiting = std::mem::take(&mut *pending.lock().unwrap_or_else(PoisonError::into_inner));
    for (_, answer) in waiting {
        let _ = answer.send(Err(RpcError::new(None, reason.clone())));
    }
}

#[cfg(unix)]
fn exit_signal(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    let signal = status.signal()?;
    Some(
        nix::sys::signal::Signal::try_from(signal)
            .map_or_else(|_| signal.to_string(), |signal| signal.as_str().to_owned()),
    )
}

#[cfg(not(unix))]
fn exit_signal(_status: &std::process::ExitStatus) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_items_read_the_sections_of_the_settings() {
        let inbound = Inbound::new(Some(json!({ "rust": { "check": { "all": true } } })), None);
        let answer = inbound
            .answer(
                "workspace/configuration",
                &json!({ "items": [{ "section": "rust.check" }, { "section": "go" }, {}] }),
            )
            .unwrap();
        assert_eq!(
            answer,
            json!([{ "all": true }, null, { "rust": { "check": { "all": true } } }])
        );
        assert_eq!(
            Inbound::new(None, None).answer("client/registerCapability", &json!({})),
            Ok(Value::Null)
        );
        let unknown = Inbound::new(None, None)
            .answer("window/showDocument", &json!({}))
            .unwrap_err();
        assert_eq!(unknown.code(), Some(METHOD_NOT_FOUND));
    }
}

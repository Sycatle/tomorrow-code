//! Starts one server over its transport, runs the MCP handshake and lists its tools.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rmcp::model::{Prompt, Tool};
use rmcp::service::{ClientInitializeError, RunningService};
use rmcp::transport::auth::AuthClient;
use rmcp::transport::streamable_http_client::{
    AuthRequiredError, StreamableHttpClientTransportConfig,
};
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::task::JoinHandle;

use crate::handler::Handler;
use crate::oauth;
use crate::sse::SseTransport;
use crate::transport::{Remote, ServerTransport};

pub(crate) type Client = RunningService<RoleClient, Handler>;

pub(crate) struct Connected {
    pub(crate) client: Client,
    pub(crate) tools: Vec<Tool>,
    /// Those of a server that declares prompts; one that fails to list them has none.
    pub(crate) prompts: Vec<Prompt>,
}

/// Why a server did not connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The server wants a sign-in (HTTP 401): `tmrw mcp login`.
    NeedsAuth,
    Failed(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsAuth => f.write_str("needs authentication"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/// What Claude Code says of a server that rejects the fields of the elicitation capability.
const BARE_ELICITATION: &str = "This server (Java MCP SDK 0.17.0 or older) rejected Claude \
Code's elicitation capability. Set \"bareElicitationCapability\": true for it, or upgrade to \
Java MCP SDK 0.17.1+ (Spring AI 1.0.7+ or 1.1.6+).";

impl Failure {
    /// A handshake that the server refused over `form` or `url` of the elicitation capability
    /// (`Unrecognized field "form" (class ...ClientCapabilities$Elicitation)`): what to set.
    fn elicitation_rejected(self) -> Self {
        match self {
            Self::Failed(why)
                if why.contains("ClientCapabilities$Elicitation")
                    && (why.contains("Unrecognized field \"form\"")
                        || why.contains("Unrecognized field \"url\"")
                        || why.contains("Unrecognized field \\\"form\\\"")
                        || why.contains("Unrecognized field \\\"url\\\"")) =>
            {
                Self::Failed(format!("{BARE_ELICITATION}\n{why}"))
            }
            other => other,
        }
    }

    /// A handshake that failed: a 401 anywhere in its causes, or in those of the transport,
    /// asks for a sign-in.
    fn of(error: &ClientInitializeError) -> Self {
        let mut cause: Option<&(dyn std::error::Error + 'static)> = match error {
            ClientInitializeError::TransportError { error, .. } => Some(&*error.error),
            other => Some(other),
        };
        while let Some(error) = cause {
            if error.downcast_ref::<AuthRequiredError>().is_some() {
                return Self::NeedsAuth;
            }
            cause = error.source();
        }
        Self::Failed(error.to_string())
    }
}

const HELPER_TIMEOUT: Duration = Duration::from_secs(10);
const STDERR_LINES: usize = 8;
const STDERR_DRAIN: Duration = Duration::from_millis(200);

/// Connects within `timeout` (`MCP_TIMEOUT`), which covers the start, the handshake and the tool list.
pub(crate) async fn connect(
    name: &str,
    transport: &dyn ServerTransport,
    handler: Handler,
    timeout: Duration,
) -> Result<Connected, Failure> {
    tokio::time::timeout(timeout, async {
        let client = transport.open(name, handler).await?;
        let tools = client
            .peer()
            .list_all_tools()
            .await
            .map_err(|error| format!("cannot list the tools: {error}"))?;
        let prompts = list_prompts(client.peer()).await;
        Ok(Connected {
            client,
            tools,
            prompts,
        })
    })
    .await
    .map_err(|_| {
        Failure::Failed(format!(
            "timed out after {} ms (raise MCP_TIMEOUT)",
            timeout.as_millis()
        ))
    })?
    .map_err(Failure::elicitation_rejected)
}

pub(crate) async fn list_prompts(peer: &rmcp::service::Peer<RoleClient>) -> Vec<Prompt> {
    let declared = peer
        .peer_info()
        .is_some_and(|info| info.capabilities.prompts.is_some());
    if !declared {
        return Vec::new();
    }
    peer.list_all_prompts().await.unwrap_or_default()
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| error.to_string())
}

pub(crate) async fn stdio(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    handler: Handler,
) -> Result<Client, String> {
    let mut process = tokio::process::Command::new(command);
    // `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` withholds tmrw's credentials; the server's own `env`
    // still reaches it.
    tmrw_tools::EnvScrub::process().apply(&mut process);
    process.args(args).envs(env);
    // Under the memory cap of the commands when `CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE` says so.
    let mut process = tmrw_tools::MemoryCap::confined(tmrw_tools::ProcessClass::Mcp, process);
    process.kill_on_drop(true);
    let (child, stderr) = TokioChildProcess::builder(process)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start `{command}`: {error}"))?;
    let tail = StderrTail::follow(stderr);
    match handler.serve(child).await {
        Ok(client) => Ok(client),
        Err(error) => Err(tail.explain(error.to_string()).await),
    }
}

/// Streamable HTTP. A server signed in to has its requests signed, and its tokens refreshed.
pub(crate) async fn http(name: &str, remote: &Remote, handler: Handler) -> Result<Client, Failure> {
    let http = http_client()?;
    let headers = headers(name, remote).await?;
    let config = StreamableHttpClientTransportConfig::with_uri(remote.url.as_str())
        .custom_headers(headers.into_iter().collect::<HashMap<_, _>>());
    let signed = oauth::signed_in(remote.credentials.as_ref(), name, &remote.url).await?;
    let served = match signed {
        Some(manager) => {
            let client = AuthClient::new(http, manager);
            handler
                .serve(StreamableHttpClientTransport::with_client(client, config))
                .await
        }
        None => {
            handler
                .serve(StreamableHttpClientTransport::with_client(http, config))
                .await
        }
    };
    served.map_err(|error| Failure::of(&error))
}

/// Legacy SSE. A server signed in to gets its access token, refreshed when it has expired, in the
/// `Authorization` header of each request.
pub(crate) async fn sse(name: &str, remote: &Remote, handler: Handler) -> Result<Client, Failure> {
    let http = http_client()?;
    let headers = headers(name, remote)
        .await?
        .into_iter()
        .collect::<HeaderMap>();
    let auth = oauth::signed_in(remote.credentials.as_ref(), name, &remote.url)
        .await?
        .map(|manager| AuthClient::new((), manager));
    let sse = SseTransport::connect(http, &remote.url, headers, auth).await?;
    handler
        .serve(sse)
        .await
        .map_err(|error| Failure::Failed(error.to_string()))
}

/// WebSocket, as the IDEs serve MCP.
pub(crate) async fn ws(name: &str, remote: &Remote, handler: Handler) -> Result<Client, Failure> {
    let headers = headers(name, remote)
        .await?
        .into_iter()
        .collect::<HeaderMap>();
    let ws = crate::ws::WsTransport::connect(&remote.url, headers).await?;
    handler
        .serve(ws)
        .await
        .map_err(|error| Failure::Failed(error.to_string()))
}

/// The last lines a server wrote on stderr, which say why it failed to start.
struct StderrTail {
    lines: Arc<Mutex<VecDeque<String>>>,
    reader: Option<JoinHandle<()>>,
}

impl StderrTail {
    fn follow(stderr: Option<tokio::process::ChildStderr>) -> Self {
        let lines = Arc::new(Mutex::new(VecDeque::new()));
        let reader = stderr.map(|stderr| {
            let lines = lines.clone();
            tokio::spawn(async move {
                let mut input = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = input.next_line().await {
                    let mut lines = lines.lock().unwrap_or_else(PoisonError::into_inner);
                    lines.push_back(line);
                    if lines.len() > STDERR_LINES {
                        lines.pop_front();
                    }
                }
            })
        });
        Self { lines, reader }
    }

    /// The error with what the server said before it failed. A server that died has closed its
    /// stderr, so the reader is done within moments; one still alive is not waited for longer.
    async fn explain(self, error: String) -> String {
        if let Some(reader) = self.reader {
            let _ = tokio::time::timeout(STDERR_DRAIN, reader).await;
        }
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.is_empty() {
            return error;
        }
        let lines = lines.iter().map(String::as_str).collect::<Vec<_>>();
        format!("{error}; stderr: {}", lines.join(" | "))
    }
}

/// The configured headers, plus those printed by `headersHelper` (which win).
async fn headers(name: &str, remote: &Remote) -> Result<Vec<(HeaderName, HeaderValue)>, String> {
    let mut all = remote.headers.clone();
    if let Some(helper) = &remote.headers_helper {
        all.extend(run_helper(name, &remote.url, helper).await?);
    }
    all.iter()
        .map(|(name, value)| {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("invalid header name {name:?}"))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| format!("invalid value for the header {name}"))?;
            Ok((name, value))
        })
        .collect()
}

async fn run_helper(
    name: &str,
    url: &str,
    helper: &str,
) -> Result<BTreeMap<String, String>, String> {
    let output = tokio::time::timeout(
        HELPER_TIMEOUT,
        tokio::process::Command::new("bash")
            .args(["-c", helper])
            .env("CLAUDE_CODE_MCP_SERVER_NAME", name)
            .env("CLAUDE_CODE_MCP_SERVER_URL", url)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "headersHelper timed out".to_string())?
    .map_err(|error| format!("cannot run headersHelper: {error}"))?;
    if !output.status.success() {
        return Err(format!("headersHelper exited with {}", output.status));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|_| "headersHelper must print a JSON object of strings".to_string())
}

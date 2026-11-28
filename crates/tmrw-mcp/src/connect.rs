//! Starts one server over its transport, runs the MCP handshake and lists its tools.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use rmcp::model::{ClientCapabilities, ClientConfig, Implementation, Tool};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::config::{Remote, Transport};
use crate::sse::SseTransport;

pub type Client = RunningService<RoleClient, ClientConfig>;

pub struct Connected {
    pub client: Client,
    pub tools: Vec<Tool>,
}

const HELPER_TIMEOUT: Duration = Duration::from_secs(10);
const STDERR_LINES: usize = 8;

/// Connects within `timeout` (`MCP_TIMEOUT`), which covers the start, the handshake and the tool list.
pub async fn connect(
    name: &str,
    transport: &Transport,
    timeout: Duration,
) -> Result<Connected, String> {
    tokio::time::timeout(timeout, open(name, transport))
        .await
        .map_err(|_| {
            format!(
                "timed out after {} ms (raise MCP_TIMEOUT)",
                timeout.as_millis()
            )
        })?
}

async fn open(name: &str, transport: &Transport) -> Result<Connected, String> {
    let info = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("tmrw", env!("CARGO_PKG_VERSION")),
    );
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| error.to_string())?;
    let client = match transport {
        Transport::Stdio { command, args, env } => {
            let mut process = tokio::process::Command::new(command);
            process.args(args).envs(env).kill_on_drop(true);
            let (child, stderr) = TokioChildProcess::builder(process)
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| format!("cannot start `{command}`: {error}"))?;
            let tail = tail_of(stderr);
            info.serve(child)
                .await
                .map_err(|error| with_stderr(error.to_string(), &tail))?
        }
        Transport::Http(remote) => {
            let headers = headers(name, remote).await?;
            let config = StreamableHttpClientTransportConfig::with_uri(remote.url.as_str())
                .custom_headers(headers.into_iter().collect::<HashMap<_, _>>());
            info.serve(StreamableHttpClientTransport::with_client(http, config))
                .await
                .map_err(|error| error.to_string())?
        }
        Transport::Sse(remote) => {
            let headers = headers(name, remote)
                .await?
                .into_iter()
                .collect::<HeaderMap>();
            let sse = SseTransport::connect(http, &remote.url, headers).await?;
            info.serve(sse).await.map_err(|error| error.to_string())?
        }
    };
    let tools = client
        .peer()
        .list_all_tools()
        .await
        .map_err(|error| format!("cannot list the tools: {error}"))?;
    Ok(Connected { client, tools })
}

/// The last lines a server wrote on stderr, which say why it failed to start.
fn tail_of(stderr: Option<tokio::process::ChildStderr>) -> Arc<Mutex<VecDeque<String>>> {
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    if let Some(stderr) = stderr {
        let tail = tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
                tail.push_back(line);
                if tail.len() > STDERR_LINES {
                    tail.pop_front();
                }
            }
        });
    }
    tail
}

fn with_stderr(error: String, tail: &Mutex<VecDeque<String>>) -> String {
    let tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
    if tail.is_empty() {
        return error;
    }
    let lines = tail.iter().map(String::as_str).collect::<Vec<_>>();
    format!("{error}; stderr: {}", lines.join(" | "))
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

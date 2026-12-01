#![allow(dead_code)]

use futures::StreamExt;
use serde_json::Value;
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tmrw_provider::{
    AccountSwitch, AnthropicConfig, AnthropicProvider, AuthStore, ContentBlock, Message,
    OAuthEndpoints, OAuthTokens, Provider, ProviderError, Request, Role, Secret, StreamEvent,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub struct Reply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
    pub headers: Vec<(String, String)>,
}

impl Reply {
    pub fn sse(body: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: body.into(),
            headers: Vec::new(),
        }
    }

    pub fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.into(),
            headers: Vec::new(),
        }
    }

    pub fn with_headers(mut self, headers: &[(&str, &str)]) -> Self {
        self.headers = headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        self
    }

    pub fn api_error(status: u16, kind: &str, message: &str) -> Self {
        Self::json(
            status,
            &format!(r#"{{"type":"error","error":{{"type":"{kind}","message":"{message}"}}}}"#),
        )
    }
}

pub struct Recorded {
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

/// A minimal HTTP/1.1 server that answers each connection with the next canned reply and records
/// what it received.
pub struct TestServer {
    pub url: String,
    recorded: Arc<Mutex<Vec<Recorded>>>,
}

impl TestServer {
    pub async fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(
            replies
                .into_iter()
                .collect::<std::collections::VecDeque<_>>(),
        ));
        let seen = recorded.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let (seen, replies) = (seen.clone(), replies.clone());
                tokio::spawn(async move {
                    let request = read_request(&mut socket).await;
                    seen.lock().unwrap().push(request);
                    let reply = replies.lock().unwrap().pop_front().unwrap_or(Reply::json(
                        500,
                        r#"{"error":{"type":"api_error","message":"no reply queued"}}"#,
                    ));
                    let extra: String = reply
                        .headers
                        .iter()
                        .map(|(name, value)| format!("{name}: {value}\r\n"))
                        .collect();
                    let head = format!(
                        "HTTP/1.1 {} X\r\ncontent-type: {}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n",
                        reply.status,
                        reply.content_type,
                        reply.body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(reply.body.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { url, recorded }
    }

    pub fn requests(&self) -> Vec<Recorded> {
        std::mem::take(&mut *self.recorded.lock().unwrap())
    }
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Recorded {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head_end, length) = loop {
        let read = socket.read(&mut chunk).await.unwrap();
        data.extend_from_slice(&chunk[..read]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |value| value.trim().parse().unwrap());
            break (end + 4, length);
        }
        assert!(read > 0, "connection closed before the request head");
    };
    while data.len() < head_end + length {
        let read = socket.read(&mut chunk).await.unwrap();
        assert!(read > 0, "connection closed before the request body");
        data.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.lines();
    let path = lines.next().unwrap().split(' ').nth(1).unwrap().to_owned();
    let headers = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
        .collect();
    Recorded {
        path,
        headers,
        body: String::from_utf8_lossy(&data[head_end..head_end + length]).into_owned(),
    }
}

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "tmrw-provider-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn endpoints(server: &TestServer) -> OAuthEndpoints {
    OAuthEndpoints {
        authorize_url: "https://auth.example.test/authorize".into(),
        token_url: format!("{}/oauth/token", server.url),
        redirect_uri: "https://auth.example.test/callback".into(),
    }
}

/// A provider wired to the test server, with no credential anywhere until the test adds one. All
/// paths are under the temporary directory, never the real home.
pub fn config(server: &TestServer, dir: &TempDir) -> AnthropicConfig {
    AnthropicConfig {
        base_url: server.url.clone(),
        oauth: endpoints(server),
        tmrw_auth: AuthStore::new(dir.join("tmrw/auth.json")),
        fork_auth_path: dir.join("fork/auth.json"),
        claude_credentials_path: dir.join("claude/.credentials.json"),
        accounts: None,
        api_key_helper: None,
    }
}

/// Far in the future, in milliseconds.
pub const FAR: u64 = 4_102_444_800_000;

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

pub fn fixture(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(format!("tests/fixtures/{name}")).unwrap())
        .unwrap()
}

pub fn fixture_text(name: &str) -> String {
    std::fs::read_to_string(format!("tests/fixtures/{name}")).unwrap()
}

pub fn write_json(path: &Path, value: &Value, mode: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

pub fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The fork's `auth.json` with an OAuth login, from the fake fixture.
pub fn write_fork(config: &AnthropicConfig, access: &str, refresh: &str, expires: u64, mode: u32) {
    let mut file = fixture("fork_auth.json");
    file["anthropic"]["access"] = access.into();
    file["anthropic"]["refresh"] = refresh.into();
    file["anthropic"]["expires"] = expires.into();
    write_json(&config.fork_auth_path, &file, mode);
}

/// Claude Code's `.credentials.json`, from the fake fixture.
pub fn write_claude(
    config: &AnthropicConfig,
    access: &str,
    refresh: &str,
    expires: u64,
    mode: u32,
) {
    let mut file = fixture("claude_credentials.json");
    file["claudeAiOauth"]["accessToken"] = access.into();
    file["claudeAiOauth"]["refreshToken"] = refresh.into();
    file["claudeAiOauth"]["expiresAt"] = expires.into();
    write_json(&config.claude_credentials_path, &file, mode);
}

pub fn tokens(access: &str, refresh: &str, expires: u64) -> OAuthTokens {
    OAuthTokens {
        access: Secret::new(access),
        refresh: Secret::new(refresh),
        expires,
    }
}

pub fn request() -> Request {
    Request {
        model: "claude-sonnet-4-5".into(),
        system: "Be brief.".into(),
        messages: vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "Weather in Paris?".into(),
                }],
            }
            .into(),
        ]
        .into(),
        tools: vec![].into(),
        max_tokens: 1024,
        ..Request::default()
    }
}

/// The bytes of [`pasted`]: not a real picture, the adapters never look inside.
pub const PICTURE: &[u8] = b"\x89PNG not really";

/// A request whose only message is an image followed by a question, as the core records a prompt.
pub fn pasted(model: &str) -> Request {
    Request {
        model: model.into(),
        messages: vec![
            Message {
                role: Role::User,
                content: vec![
                    ContentBlock::Image {
                        source: tmrw_provider::ImageSource::base64("image/png", PICTURE),
                    },
                    ContentBlock::Text {
                        text: "What is this?".into(),
                    },
                ],
            }
            .into(),
        ]
        .into(),
        ..request()
    }
}

/// [`PICTURE`] in base64.
pub fn picture_base64() -> String {
    tmrw_provider::ImageSource::base64("image/png", PICTURE)
        .data()
        .to_owned()
}

pub async fn collect(provider: &AnthropicProvider) -> Vec<Result<StreamEvent, ProviderError>> {
    provider.stream(request()).collect().await
}

/// The account switches a request's stream carried.
#[allow(dead_code)]
pub fn switches(events: &[Result<StreamEvent, ProviderError>]) -> Vec<AccountSwitch> {
    events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::AccountSwitch(switch)) => Some(switch.clone()),
            _ => None,
        })
        .collect()
}

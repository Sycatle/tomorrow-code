//! HTTP test servers for the two MCP HTTP transports, answering with `handler`.

#![allow(dead_code)]

pub mod handler;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

pub struct Recorded {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
}

/// Streamable HTTP on `/mcp` (answers in JSON) and legacy SSE on `/sse` and `/messages`. With
/// OAuth, both want `Authorization: Bearer good-token`, and the server is its own authorization
/// server: discovery, client registration, `/authorize` (which redirects at once with a code) and
/// `/token`.
pub struct HttpServer {
    pub url: String,
    recorded: Arc<Mutex<Vec<Recorded>>>,
    stream: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
}

/// The token the fake authorization server hands out, and the MCP endpoints want with OAuth.
pub const TOKEN: &str = "good-token";

impl HttpServer {
    pub async fn start(extra_tools: usize) -> Self {
        Self::launch(extra_tools, false).await
    }

    pub async fn with_oauth() -> Self {
        Self::launch(0, true).await
    }

    async fn launch(extra_tools: usize, oauth: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let stream = Arc::new(Mutex::new(None::<mpsc::UnboundedSender<String>>));
        let seen = recorded.clone();
        let open = stream.clone();
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let base = url_of(&listener);
                tokio::spawn(serve(
                    socket,
                    seen.clone(),
                    open.clone(),
                    extra_tools,
                    oauth.then_some(base),
                ));
            }
        });
        Self {
            url,
            recorded,
            stream,
        }
    }

    /// Ends the open SSE stream: the client sees its transport close.
    pub fn close_stream(&self) {
        self.stream.lock().unwrap().take();
    }

    pub fn requests(&self) -> Vec<Recorded> {
        std::mem::take(&mut *self.recorded.lock().unwrap())
    }
}

fn url_of(listener: &TcpListener) -> String {
    format!("http://{}", listener.local_addr().unwrap())
}

async fn serve(
    mut socket: TcpStream,
    recorded: Arc<Mutex<Vec<Recorded>>>,
    stream: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    extra: usize,
    oauth: Option<String>,
) {
    let (request, body) = read_request(&mut socket).await;
    let path = request.path.split('?').next().unwrap_or("").to_owned();
    let route = (request.method.as_str(), path.as_str());
    recorded.lock().unwrap().push(request.clone_head());
    if let Some(base) = &oauth
        && authorize(&mut socket, base, &request, route).await
    {
        return;
    }
    match route {
        ("POST", "/mcp") => {
            let message = serde_json::from_str::<Value>(&body).unwrap();
            match handler::handle(&message, extra).response {
                Some(response) => {
                    reply(&mut socket, 200, "application/json", &response.to_string()).await
                }
                None => reply(&mut socket, 202, "text/plain", "").await,
            }
        }
        ("GET", "/mcp") => reply(&mut socket, 405, "text/plain", "").await,
        ("DELETE", "/mcp") => reply(&mut socket, 200, "text/plain", "").await,
        ("GET", "/sse") => {
            let (sender, mut events) = mpsc::unbounded_channel::<String>();
            *stream.lock().unwrap() = Some(sender);
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\n\r\n";
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket
                .write_all(b"event: endpoint\ndata: /messages?session=1\n\n")
                .await;
            while let Some(event) = events.recv().await {
                if socket
                    .write_all(format!("event: message\ndata: {event}\n\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
        ("POST", "/messages") => {
            let message = serde_json::from_str::<Value>(&body).unwrap();
            if let Some(response) = handler::handle(&message, extra).response {
                let sender = stream.lock().unwrap().clone().expect("the stream is open");
                sender.send(response.to_string()).unwrap();
            }
            reply(&mut socket, 202, "text/plain", "Accepted").await;
        }
        _ => reply(&mut socket, 404, "text/plain", "").await,
    }
}

/// Answers the routes of the authorization server, and refuses an MCP request without the token.
/// Returns whether it answered.
async fn authorize(
    socket: &mut TcpStream,
    base: &str,
    request: &Head,
    route: (&str, &str),
) -> bool {
    let json = |value: Value| value.to_string();
    match route {
        ("GET", path) if path.starts_with("/.well-known/oauth-protected-resource") => {
            let body = json(serde_json::json!({
                "resource": base,
                "authorization_servers": [base],
            }));
            reply(socket, 200, "application/json", &body).await;
        }
        ("GET", path)
            if path.starts_with("/.well-known/oauth-authorization-server")
                || path.starts_with("/.well-known/openid-configuration") =>
        {
            let body = json(serde_json::json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "registration_endpoint": format!("{base}/register"),
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["none"],
            }));
            reply(socket, 200, "application/json", &body).await;
        }
        ("POST", "/register") => {
            let body = json(serde_json::json!({
                "client_id": "client-1",
                "redirect_uris": [],
                "token_endpoint_auth_method": "none",
            }));
            reply(socket, 201, "application/json", &body).await;
        }
        ("GET", "/authorize") => {
            let query = request.path.split_once('?').map_or("", |(_, query)| query);
            let param = |key: &str| {
                query
                    .split('&')
                    .filter_map(|pair| pair.split_once('='))
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| value.to_owned())
                    .unwrap_or_default()
            };
            let redirect = percent_decode(&param("redirect_uri"));
            let location = format!("{redirect}?code=the-code&state={}", param("state"));
            reply_with(socket, 302, &[("location", &location)], "text/plain", "").await;
        }
        ("POST", "/token") => {
            let body = json(serde_json::json!({
                "access_token": TOKEN,
                "token_type": "Bearer",
                "expires_in": 3600,
                "refresh_token": "refresh",
            }));
            reply(socket, 200, "application/json", &body).await;
        }
        _ if request.headers.get("authorization").map(String::as_str)
            == Some(&format!("Bearer {TOKEN}")) =>
        {
            return false;
        }
        _ => {
            let challenge =
                format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\"");
            reply_with(
                socket,
                401,
                &[("www-authenticate", &challenge)],
                "text/plain",
                "",
            )
            .await;
        }
    }
    true
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

async fn reply(socket: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    reply_with(socket, status, &[], content_type, body).await;
}

async fn reply_with(
    socket: &mut TcpStream,
    status: u16,
    headers: &[(&str, &str)],
    content_type: &str,
    body: &str,
) {
    let extra = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect::<String>();
    let head = format!(
        "HTTP/1.1 {status} X\r\n{extra}content-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(body.as_bytes()).await;
    let _ = socket.shutdown().await;
}

struct Head {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

impl Head {
    fn clone_head(&self) -> Recorded {
        Recorded {
            method: self.method.clone(),
            path: self.path.clone(),
            headers: self.headers.clone(),
        }
    }
}

async fn read_request(socket: &mut TcpStream) -> (Head, String) {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head_end, length) = loop {
        let read = socket.read(&mut chunk).await.unwrap();
        data.extend_from_slice(&chunk[..read]);
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map_or(0, |value| value.trim().parse().unwrap());
            break (end + 4, length);
        }
        assert!(read > 0, "the connection closed before the request head");
    };
    while data.len() < head_end + length {
        let read = socket.read(&mut chunk).await.unwrap();
        assert!(read > 0, "the connection closed before the request body");
        data.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.lines();
    let mut start = lines.next().unwrap().split(' ');
    let method = start.next().unwrap().to_owned();
    let path = start.next().unwrap().to_owned();
    let headers = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
        .collect();
    let body = String::from_utf8_lossy(&data[head_end..head_end + length]).into_owned();
    (
        Head {
            method,
            path,
            headers,
        },
        body,
    )
}

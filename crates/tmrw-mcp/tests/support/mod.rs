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

/// Streamable HTTP on `/mcp` (answers in JSON) and legacy SSE on `/sse` and `/messages`.
pub struct HttpServer {
    pub url: String,
    recorded: Arc<Mutex<Vec<Recorded>>>,
}

impl HttpServer {
    pub async fn start(extra_tools: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let stream = Arc::new(Mutex::new(None::<mpsc::UnboundedSender<String>>));
        let seen = recorded.clone();
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(serve(socket, seen.clone(), stream.clone(), extra_tools));
            }
        });
        Self { url, recorded }
    }

    pub fn requests(&self) -> Vec<Recorded> {
        std::mem::take(&mut *self.recorded.lock().unwrap())
    }
}

async fn serve(
    mut socket: TcpStream,
    recorded: Arc<Mutex<Vec<Recorded>>>,
    stream: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    extra: usize,
) {
    let (request, body) = read_request(&mut socket).await;
    let route = (
        request.method.as_str(),
        request.path.split('?').next().unwrap_or(""),
    );
    recorded.lock().unwrap().push(request.clone_head());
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

async fn reply(socket: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let head = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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

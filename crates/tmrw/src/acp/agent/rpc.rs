//! JSON-RPC 2.0 in newline-delimited JSON on stdio, the transport of ACP. Written here rather than
//! taken from the ACP crate, whose `serde_json/preserve_order` would reorder every JSON object of
//! the workspace and move the bytes of the cached prefix.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

/// A JSON-RPC error object.
#[derive(Debug, Clone)]
pub struct Error {
    code: i64,
    message: &'static str,
    data: Option<Value>,
}

impl Error {
    pub fn invalid_params(data: impl Into<Value>) -> Self {
        Self::new(-32602, "Invalid params", data)
    }

    pub fn internal(data: impl Into<Value>) -> Self {
        Self::new(-32603, "Internal error", data)
    }

    fn method_not_found(method: &str) -> Self {
        Self::new(-32601, "Method not found", method)
    }

    fn new(code: i64, message: &'static str, data: impl Into<Value>) -> Self {
        Self {
            code,
            message,
            data: Some(data.into()),
        }
    }

    fn to_value(&self) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(data) = &self.data {
            error["data"] = data.clone();
        }
        error
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.data {
            Some(Value::String(data)) => write!(f, "{}: {data}", self.message),
            _ => f.write_str(self.message),
        }
    }
}

/// What the client sent.
pub enum Incoming {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, Error>>>>>;

/// The side of the connection that writes: answers, notifications and requests to the client.
#[derive(Clone)]
pub struct Peer {
    out: mpsc::UnboundedSender<String>,
    pending: Pending,
    next: Arc<AtomicU64>,
}

impl Peer {
    pub fn respond(&self, id: Value, outcome: Result<Value, Error>) {
        let message = match outcome {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error.to_value() }),
        };
        self.send(&message);
    }

    pub fn method_not_found(&self, id: Value, method: &str) {
        self.respond(id, Err(Error::method_not_found(method)));
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), Error> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
        Ok(())
    }

    /// Sends a request and waits for the client's answer.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        rx.await
            .unwrap_or_else(|_| Err(Error::internal("the client has gone")))
    }

    fn send(&self, message: &Value) {
        let _ = self.out.send(message.to_string());
    }

    fn answered(&self, id: u64, outcome: Result<Value, Error>) {
        let waiting = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        if let Some(waiting) = waiting {
            let _ = waiting.send(outcome);
        }
    }
}

/// The side that reads: the client's requests and notifications, its answers routed to the
/// requests waiting for them.
pub struct Connection<R> {
    lines: tokio::io::Lines<R>,
    peer: Peer,
}

impl<R: AsyncBufRead + Unpin> Connection<R> {
    /// A connection over `reader` and `writer`, the writer drained by a task of its own.
    pub fn new<W: AsyncWrite + Unpin + Send + 'static>(reader: R, mut writer: W) -> Self {
        let (out, mut lines) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                let written = async {
                    writer.write_all(line.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                    writer.flush().await
                };
                if written.await.is_err() {
                    break;
                }
            }
        });
        Self {
            lines: reader.lines(),
            peer: Peer {
                out,
                pending: Pending::default(),
                next: Arc::new(AtomicU64::new(0)),
            },
        }
    }

    pub fn peer(&self) -> Peer {
        self.peer.clone()
    }

    /// The next request or notification; `None` once the client closed the stream.
    pub async fn next(&mut self) -> Option<Incoming> {
        while let Ok(Some(line)) = self.lines.next_line().await {
            let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let params = message["params"].take();
            match (message["method"].as_str(), message.get("id")) {
                (Some(method), Some(id)) => {
                    return Some(Incoming::Request {
                        id: id.clone(),
                        method: method.to_owned(),
                        params,
                    });
                }
                (Some(method), None) => {
                    return Some(Incoming::Notification {
                        method: method.to_owned(),
                        params,
                    });
                }
                (None, Some(id)) => {
                    let Some(id) = id.as_u64() else { continue };
                    let outcome = match message.get("error") {
                        Some(error) => Err(Error::internal(error.clone())),
                        None => Ok(message["result"].take()),
                    };
                    self.peer.answered(id, outcome);
                }
                (None, None) => {}
            }
        }
        None
    }
}

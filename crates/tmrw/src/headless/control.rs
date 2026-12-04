//! `--permission-prompt-tool stdio`: the SDK client on the other end of a `stream-json` run answers
//! the calls that would ask. tmrw writes a `control_request` of subtype `can_use_tool` on stdout
//! and reads the `control_response` that names its `request_id` on stdin, as Claude Code does.
//! The same channel carries the `mcp_message` requests of the servers the client hosts.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// The questions waiting for their answer, by `request_id`; `None` once stdin is closed.
type Pending = Arc<Mutex<Option<HashMap<String, oneshot::Sender<Value>>>>>;

const CLOSED: &str = "stdin closed before the SDK client answered";

/// Where the messages of each server the SDK client hosts go, by name.
type Servers = Arc<Mutex<HashMap<String, mpsc::Sender<Value>>>>;

/// What the session holds to put a question to the client; clones share the client.
#[derive(Debug, Clone)]
pub struct Asking {
    requests: mpsc::UnboundedSender<Value>,
    pending: Pending,
    servers: Servers,
}

impl Asking {
    /// Puts `request` (the `request` object of a `control_request`) to the client and returns
    /// the `response` object of its answer.
    ///
    /// # Errors
    /// The client answered with an error, or stdin closed before it answered.
    pub async fn ask(&self, request: Value) -> Result<Value, String> {
        self.put(request).await
    }

    /// [`Self::ask`], with the request written at once: the future only waits for the answer.
    fn put(&self, request: Value) -> impl Future<Output = Result<Value, String>> + use<> {
        let id = crate::session::uuid();
        let (answer, answered) = oneshot::channel();
        let sent = match self.lock().as_mut() {
            Some(pending) => {
                pending.insert(id.clone(), answer);
                let line =
                    json!({ "type": "control_request", "request_id": id, "request": request });
                self.requests.send(line).is_ok()
            }
            None => false,
        };
        async move {
            if !sent {
                return Err(CLOSED.to_owned());
            }
            let response = answered.await.map_err(|_| CLOSED.to_owned())?;
            match response["subtype"].as_str() {
                Some("error") => Err(response["error"]
                    .as_str()
                    .unwrap_or("the SDK client answered with an error")
                    .to_owned()),
                _ => Ok(response["response"].clone()),
            }
        }
    }

    /// A `mcp_message` the client sends: the message of a server it hosts, handed to the
    /// session's connection to it, and acknowledged.
    pub(super) fn server_message(&self, line: &Value) {
        let request = &line["request"];
        let name = request["server_name"].as_str().unwrap_or_default();
        let sender = self
            .servers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(name)
            .cloned();
        let delivered =
            sender.is_some_and(|sender| sender.try_send(request["message"].clone()).is_ok());
        let response = match delivered {
            true => json!({ "subtype": "success", "request_id": line["request_id"] }),
            false => json!({
                "subtype": "error",
                "request_id": line["request_id"],
                "error": format!("SDK MCP server not connected: {name}"),
            }),
        };
        let _ = self
            .requests
            .send(json!({ "type": "control_response", "response": response }));
    }

    /// Hands a `control_response` line to the question it answers; a line that answers none is
    /// left.
    pub(super) fn resolve(&self, line: &Value) {
        let response = &line["response"];
        let Some(id) = response["request_id"].as_str() else {
            return;
        };
        if let Some(answer) = self.lock().as_mut().and_then(|pending| pending.remove(id)) {
            let _ = answer.send(response.clone());
        }
    }

    /// Stdin closed: every question still waiting is refused.
    pub(super) fn close(&self) {
        *self.lock() = None;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<HashMap<String, oneshot::Sender<Value>>>> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl tmrw_mcp::SdkHost for Asking {
    fn deliver(&self, server: &str, message: Value) -> BoxFuture<'static, Result<Value, String>> {
        let request =
            json!({ "subtype": "mcp_message", "server_name": server, "message": message });
        let answer = self.put(request);
        Box::pin(async move { Ok(answer.await?["mcp_response"].clone()) })
    }

    fn attach(&self, server: &str, messages: mpsc::Sender<Value>) {
        self.servers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(server.to_owned(), messages);
    }
}

impl tmrw_hooks::HostCaller for Asking {
    /// A `hook_callback` request: the host's answer is the JSON the hook prints.
    fn call(&self, id: &str, input: Value) -> BoxFuture<'static, Result<String, String>> {
        let asking = self.clone();
        let request = json!({ "subtype": "hook_callback", "callback_id": id, "input": input });
        Box::pin(async move { asking.ask(request).await.map(|answer| answer.to_string()) })
    }
}

/// The hooks the SDK host declared in `initialize`, with what calls them back.
#[derive(Clone)]
pub struct HostHooks {
    pub hooks: Value,
    pub caller: Arc<dyn tmrw_hooks::HostCaller>,
}

/// The run's end of the channel: the `control_request` lines to write on stdout.
#[derive(Debug)]
pub struct Control {
    asking: Asking,
    requests: mpsc::UnboundedReceiver<Value>,
}

impl Control {
    pub fn new() -> Self {
        let (sender, requests) = mpsc::unbounded_channel();
        Self {
            asking: Asking {
                requests: sender,
                pending: Arc::new(Mutex::new(Some(HashMap::new()))),
                servers: Servers::default(),
            },
            requests,
        }
    }

    pub fn asking(&self) -> Asking {
        self.asking.clone()
    }

    /// The next `control_request` line to write; never resolves once none can come.
    pub async fn next(&mut self) -> Value {
        match self.requests.recv().await {
            Some(line) => line,
            None => std::future::pending().await,
        }
    }
}

/// Waits for the next line of `control`, forever without one.
pub async fn next_request(control: &mut Option<Control>) -> Value {
    match control {
        Some(control) => control.next().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use tmrw_mcp::SdkHost;

    use super::*;

    #[tokio::test]
    async fn a_server_of_the_client_is_reached_by_mcp_message_both_ways() {
        let mut control = Control::new();
        let asking = control.asking();
        let reply = asking.deliver(
            "echo",
            json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }),
        );
        let line = control.next().await;
        assert_eq!(line["request"]["subtype"], "mcp_message");
        assert_eq!(line["request"]["server_name"], "echo");
        assert_eq!(line["request"]["message"]["method"], "ping");
        let pong = json!({ "jsonrpc": "2.0", "id": 1, "result": {} });
        asking.resolve(&json!({ "type": "control_response", "response": {
            "subtype": "success",
            "request_id": line["request_id"],
            "response": { "mcp_response": pong },
        }}));
        assert_eq!(reply.await.unwrap(), pong);

        let (sender, mut messages) = mpsc::channel(4);
        asking.attach("echo", sender);
        let changed = json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" });
        asking.server_message(
            &json!({ "type": "control_request", "request_id": "c1", "request": {
                "subtype": "mcp_message", "server_name": "echo", "message": changed,
            }}),
        );
        assert_eq!(messages.recv().await.unwrap(), changed);
        let ack = control.next().await;
        assert_eq!(ack["response"]["subtype"], "success");
        assert_eq!(ack["response"]["request_id"], "c1");

        asking.server_message(
            &json!({ "type": "control_request", "request_id": "c2", "request": {
                "subtype": "mcp_message", "server_name": "other", "message": changed,
            }}),
        );
        assert_eq!(control.next().await["response"]["subtype"], "error");
    }
}

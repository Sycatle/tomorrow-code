//! `--permission-prompt-tool stdio`: the SDK client on the other end of a `stream-json` run answers
//! the calls that would ask. tmrw writes a `control_request` of subtype `can_use_tool` on stdout
//! and reads the `control_response` that names its `request_id` on stdin, as Claude Code does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// The questions waiting for their answer, by `request_id`; `None` once stdin is closed.
type Pending = Arc<Mutex<Option<HashMap<String, oneshot::Sender<Value>>>>>;

const CLOSED: &str = "stdin closed before the SDK client answered";

/// What the session holds to put a question to the client; clones share the client.
#[derive(Debug, Clone)]
pub struct Asking {
    requests: mpsc::UnboundedSender<Value>,
    pending: Pending,
}

impl Asking {
    /// Puts `request` (the `request` object of a `control_request`) to the client and returns
    /// the `response` object of its answer.
    ///
    /// # Errors
    /// The client answered with an error, or stdin closed before it answered.
    pub async fn ask(&self, request: Value) -> Result<Value, String> {
        let id = crate::session::uuid();
        let (answer, answered) = oneshot::channel();
        match self.lock().as_mut() {
            Some(pending) => pending.insert(id.clone(), answer),
            None => return Err(CLOSED.into()),
        };
        let line = json!({ "type": "control_request", "request_id": id, "request": request });
        if self.requests.send(line).is_err() {
            return Err(CLOSED.into());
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

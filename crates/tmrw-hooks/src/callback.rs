//! The hooks an SDK host declares in `initialize`: tmrw sends the host a `hook_callback` request
//! when one fires, and its answer is read as a command's stdout.

use std::fmt::{self, Debug};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

use crate::handler::{Call, Handler, Launch, Response};

/// What carries a hook's event to the SDK host that declared the callback and brings back its
/// answer.
pub trait HostCaller: Send + Sync {
    /// The JSON the callback `id` answered on `input`, the event's JSON, or why it could not.
    fn call(&self, id: &str, input: Value) -> BoxFuture<'static, Result<String, String>>;
}

pub(crate) struct CallbackHook {
    id: String,
    caller: Arc<dyn HostCaller>,
}

impl CallbackHook {
    pub(crate) fn new(id: String, caller: Arc<dyn HostCaller>) -> Self {
        Self { id, caller }
    }
}

impl Debug for CallbackHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallbackHook")
            .field("id", &self.id)
            .finish()
    }
}

impl Handler for CallbackHook {
    fn label(&self) -> &str {
        &self.id
    }

    fn key(&self) -> String {
        format!("callback\0{}", self.id)
    }

    fn run<'a>(&'a self, call: Call<'a>, _launch: &'a Launch) -> BoxFuture<'a, Response> {
        Box::pin(async move {
            let input = serde_json::from_str::<Value>(call.input).unwrap_or_default();
            match self.caller.call(&self.id, input).await {
                Ok(stdout) => Response::Exited {
                    code: Some(0),
                    stdout,
                    stderr: String::new(),
                },
                Err(error) => Response::Failed(error),
            }
        })
    }
}

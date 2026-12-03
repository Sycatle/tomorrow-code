//! The core's protocol, JSON-RPC 2.0 strict, independent of its transport (ADR 0002): a
//! [`Command`] is the params of a `command` request, an [`Event`] the params of an `event`
//! notification, and `initialize` fixes the version. A transport reads one message at a time into
//! [`Rpc::receive`] and writes what it answers and what [`Rpc::notification`] gives.

use serde_json::{Value, json};

use crate::{Command, Event};

/// The version of the protocol `initialize` answers with.
pub const PROTOCOL_VERSION: u32 = 1;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const NOT_INITIALIZED: i64 = -32002;

/// What one incoming message asks of the transport.
#[derive(Debug, Default, PartialEq)]
pub struct Received {
    /// The message to write back, if the call had an id or could not be read.
    pub reply: Option<String>,
    /// The command to send to the session.
    pub command: Option<Command>,
}

/// One connection's side of the protocol.
#[derive(Debug, Default)]
pub struct Rpc {
    initialized: bool,
}

impl Rpc {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads one message (a line, without its terminator).
    pub fn receive(&mut self, message: &str) -> Received {
        let Ok(value) = serde_json::from_str::<Value>(message) else {
            return Received::replying(Self::failure(Value::Null, PARSE_ERROR, "parse error"));
        };
        let id = value.get("id").cloned();
        let (Some("2.0"), Some(method)) = (
            value.get("jsonrpc").and_then(Value::as_str),
            value.get("method").and_then(Value::as_str),
        ) else {
            return Received::replying(Self::failure(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "invalid request",
            ));
        };
        let params = value.get("params").cloned().unwrap_or(Value::Null);
        let (outcome, command) = match method {
            "initialize" => {
                self.initialized = true;
                let result = json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "server": { "name": "tmrw", "version": env!("CARGO_PKG_VERSION") },
                });
                (Ok(result), None)
            }
            "command" if !self.initialized => (Err((NOT_INITIALIZED, "not initialized")), None),
            "command" => match serde_json::from_value::<Command>(params) {
                Ok(command) => (Ok(Value::Null), Some(command)),
                Err(_) => (Err((INVALID_PARAMS, "invalid params")), None),
            },
            _ => (Err((METHOD_NOT_FOUND, "method not found")), None),
        };
        // A message without an id is a notification: nothing answers it.
        let reply = id.map(|id| match outcome {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
            Err((code, text)) => Self::failure(id, code, text),
        });
        Received { reply, command }
    }

    /// The notification that carries `event`.
    pub fn notification(event: &Event) -> String {
        json!({ "jsonrpc": "2.0", "method": "event", "params": event }).to_string()
    }

    fn failure(id: Value, code: i64, text: &str) -> String {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": text } })
            .to_string()
    }
}

impl Received {
    fn replying(reply: String) -> Self {
        Self {
            reply: Some(reply),
            command: None,
        }
    }
}

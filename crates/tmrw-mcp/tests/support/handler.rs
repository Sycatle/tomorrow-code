//! The JSON-RPC side of a small MCP server, shared by the stdio binary and the HTTP and SSE test
//! servers.

use serde_json::{Value, json};

pub struct Outcome {
    pub response: Option<Value>,
    /// The server dies after answering (the `crash` tool).
    pub exit: bool,
}

/// `echo`, `pid`, `crash`, `big`, `fail`, `approve`, then `extra` filler tools; the resources
/// `fake://notes` (text) and `fake://logo` (binary) and an MCP Apps interface, unless
/// `FAKE_MCP_NO_RESOURCES` is set.
pub fn handle(request: &Value, extra: usize) -> Outcome {
    let id = request["id"].clone();
    let params = &request["params"];
    let mut exit = false;
    let result = match request["method"].as_str() {
        Some("initialize") => {
            let capabilities = match std::env::var_os("FAKE_MCP_NO_RESOURCES") {
                Some(_) => json!({ "tools": {} }),
                None => json!({ "tools": {}, "resources": {} }),
            };
            json!({
                "protocolVersion": params["protocolVersion"],
                "capabilities": capabilities,
                "serverInfo": { "name": "fake", "version": "1" },
            })
        }
        Some("tools/list") => json!({ "tools": tools(extra) }),
        Some("resources/list") => json!({ "resources": [
            { "uri": "fake://notes", "name": "notes", "description": "Some notes", "mimeType": "text/plain" },
            { "uri": "fake://logo", "name": "logo", "mimeType": "image/png" },
            { "uri": "ui://fake/panel", "name": "panel", "mimeType": "text/html" },
        ] }),
        Some("resources/read") => match params["uri"].as_str() {
            Some("fake://notes") => json!({ "contents": [
                { "uri": "fake://notes", "mimeType": "text/plain", "text": "the notes" },
            ] }),
            // The eight bytes that open a PNG file.
            Some("fake://logo") => json!({ "contents": [
                { "uri": "fake://logo", "mimeType": "image/png", "blob": "iVBORw0KGgo=" },
            ] }),
            _ => {
                return Outcome {
                    response: Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32002, "message": "Resource not found" },
                    })),
                    exit: false,
                };
            }
        },
        Some("tools/call") => {
            let arguments = &params["arguments"];
            match params["name"].as_str() {
                Some("echo") => text(&format!(
                    "echo: {}",
                    arguments["text"].as_str().unwrap_or("")
                )),
                Some("pid") => text(&std::process::id().to_string()),
                Some("crash") => {
                    exit = true;
                    text("bye")
                }
                Some("big") => text(&"x".repeat(arguments["size"].as_u64().unwrap_or(0) as usize)),
                Some("fail") => {
                    json!({ "content": [{ "type": "text", "text": "nope" }], "isError": true })
                }
                // A `--permission-prompt-tool`: allows the call, unless its input mentions
                // `deny`; a command is changed to also echo the id of the call.
                Some("approve") => {
                    let input = &arguments["input"];
                    let verdict = if input.to_string().contains("deny") {
                        json!({ "behavior": "deny", "message": "no deny files" })
                    } else {
                        let mut updated = input.clone();
                        if input["command"].is_string() {
                            updated["command"] = json!(format!(
                                "echo approved {}",
                                arguments["tool_use_id"].as_str().unwrap_or_default()
                            ));
                        }
                        json!({ "behavior": "allow", "updatedInput": updated })
                    };
                    text(&verdict.to_string())
                }
                other => text(&format!("unknown tool {other:?}")),
            }
        }
        Some("ping") => json!({}),
        // Notifications have no id and get no answer.
        _ if id.is_null() => {
            return Outcome {
                response: None,
                exit: false,
            };
        }
        _ => {
            return Outcome {
                response: Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "method not found" },
                })),
                exit: false,
            };
        }
    };
    Outcome {
        response: Some(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
        exit,
    }
}

fn text(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

fn tools(extra: usize) -> Vec<Value> {
    let schema = |property: &str| {
        json!({
            "type": "object",
            "properties": { property: { "type": "string" } },
        })
    };
    let base = [
        ("echo", "Echo the given text back", schema("text")),
        (
            "pid",
            "Report the process id of the server",
            schema("unused"),
        ),
        (
            "crash",
            "Answer, then exit the server process",
            schema("unused"),
        ),
        (
            "big",
            "Return `size` characters",
            json!({ "type": "object", "properties": { "size": { "type": "number" } } }),
        ),
        ("fail", "Always fail", schema("unused")),
        (
            "approve",
            "Answer a permission prompt",
            json!({ "type": "object", "properties": { "tool_name": { "type": "string" } } }),
        ),
    ];
    base.into_iter()
        .map(|(name, description, schema)| {
            json!({ "name": name, "description": description, "inputSchema": schema })
        })
        .chain((0..extra).map(|index| {
            json!({
                "name": format!("filler_{index}"),
                "description": format!("Filler tool number {index} about topic{index}"),
                "inputSchema": schema("value"),
            })
        }))
        .collect()
}

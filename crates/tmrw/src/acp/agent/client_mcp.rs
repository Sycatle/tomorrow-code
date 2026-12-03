//! The `mcpServers` of a `session/new` (and of load, resume, fork), as an `--mcp-config` document.

use serde_json::{Map, Value, json};

/// The config of the servers the client gave: one document, or none.
pub fn config(servers: &Value) -> Vec<String> {
    let mut found = Map::new();
    for server in servers.as_array().map(Vec::as_slice).unwrap_or_default() {
        let Some(name) = server["name"].as_str() else {
            continue;
        };
        let entry = match server["type"].as_str() {
            Some(kind @ ("http" | "sse")) => json!({
                "type": kind,
                "url": server["url"],
                "headers": pairs(&server["headers"]),
            }),
            _ if server["command"].is_string() => json!({
                "command": server["command"],
                "args": server["args"],
                "env": pairs(&server["env"]),
            }),
            _ => continue,
        };
        found.insert(name.to_owned(), entry);
    }
    match found.is_empty() {
        true => Vec::new(),
        false => vec![json!({ "mcpServers": found }).to_string()],
    }
}

/// `[{ "name": …, "value": … }]` as an object.
fn pairs(list: &Value) -> Value {
    Value::Object(
        list.as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|pair| Some((pair["name"].as_str()?.to_owned(), pair["value"].clone())))
            .collect(),
    )
}

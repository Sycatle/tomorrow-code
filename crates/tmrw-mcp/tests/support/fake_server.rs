//! A stdio MCP server for tests. `FAKE_MCP_LOG` is a file that gets a line per start,
//! `FAKE_MCP_ONCE` makes every start after the first one exit at once, `FAKE_MCP_TOOLS` adds
//! filler tools. `FAKE_MCP_LIVE` adds `roots`, which asks the client for its roots and answers
//! them with the count of `notifications/roots/list_changed` received, and `grow`, which adds the
//! tool `grown` and the prompt `later` and says so with `notifications/tools/list_changed` and
//! `notifications/prompts/list_changed`; it also serves the prompt `review <file> [focus]`.

mod handler;

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    if let Some(log) = std::env::var_os("FAKE_MCP_LOG") {
        let before = std::fs::read_to_string(&log).unwrap_or_default();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        writeln!(file, "start").unwrap();
        if std::env::var_os("FAKE_MCP_ONCE").is_some() && !before.is_empty() {
            eprintln!("fake-mcp: refusing to start twice");
            std::process::exit(1);
        }
    }
    let extra = std::env::var("FAKE_MCP_TOOLS")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(0);
    let live = std::env::var_os("FAKE_MCP_LIVE").is_some();
    let (mut grown, mut roots_changed) = (false, 0);
    let mut out = std::io::stdout();
    let mut lines = std::io::stdin().lock().lines();
    while let Some(line) = lines.next() {
        let Ok(request) = serde_json::from_str::<Value>(&line.unwrap()) else {
            continue;
        };
        if live {
            let reply =
                |result: Value| json!({ "jsonrpc": "2.0", "id": request["id"], "result": result });
            let text = |text: String| json!({ "content": [{ "type": "text", "text": text }] });
            let send = |out: &mut std::io::Stdout, message: Value| {
                writeln!(out, "{message}").unwrap();
                out.flush().unwrap();
            };
            match (
                request["method"].as_str(),
                request["params"]["name"].as_str(),
            ) {
                (Some("notifications/roots/list_changed"), _) => {
                    roots_changed += 1;
                    continue;
                }
                (Some("tools/call"), Some("roots")) => {
                    let ask = json!({ "jsonrpc": "2.0", "id": "roots-1", "method": "roots/list" });
                    send(&mut out, ask);
                    let answer = loop {
                        let line = lines.next().unwrap().unwrap();
                        let message = serde_json::from_str::<Value>(&line).unwrap();
                        if message["id"] == "roots-1" {
                            break message;
                        }
                        if message["method"] == "notifications/roots/list_changed" {
                            roots_changed += 1;
                        }
                    };
                    let said =
                        json!({ "roots": answer["result"]["roots"], "changed": roots_changed });
                    send(&mut out, reply(text(said.to_string())));
                    continue;
                }
                (Some("tools/call"), Some(asked @ ("form" | "page"))) => {
                    let params = if asked == "form" {
                        json!({
                            "mode": "form",
                            "message": "Set up the deploy",
                            "requestedSchema": {
                                "type": "object",
                                "properties": {
                                    "env": { "type": "string", "title": "Environment", "enum": ["dev", "prod"] },
                                    "replicas": { "type": "integer", "description": "How many" },
                                    "notify": { "type": "boolean" },
                                    "note": { "type": "string" },
                                },
                                "required": ["env", "replicas", "notify"],
                            },
                        })
                    } else {
                        json!({
                            "mode": "url",
                            "message": "Sign in to continue",
                            "url": "https://example.test/sign-in",
                            "elicitationId": "e1",
                        })
                    };
                    let ask = json!({ "jsonrpc": "2.0", "id": "ask-1", "method": "elicitation/create", "params": params });
                    send(&mut out, ask);
                    let answer = loop {
                        let line = lines.next().unwrap().unwrap();
                        let message = serde_json::from_str::<Value>(&line).unwrap();
                        if message["id"] == "ask-1" {
                            break message;
                        }
                    };
                    send(&mut out, reply(text(answer["result"].to_string())));
                    continue;
                }
                (Some("tools/call"), Some("grow")) => {
                    grown = true;
                    send(&mut out, reply(text("grown".into())));
                    for list in ["tools", "prompts"] {
                        let method = format!("notifications/{list}/list_changed");
                        send(&mut out, json!({ "jsonrpc": "2.0", "method": method }));
                    }
                    continue;
                }
                (Some("initialize"), _) => {
                    let mut answer = handler::handle(&request, extra).response.unwrap();
                    answer["result"]["capabilities"]["prompts"] = json!({ "listChanged": true });
                    send(&mut out, answer);
                    continue;
                }
                (Some("prompts/list"), _) => {
                    let mut prompts = vec![json!({
                        "name": "review",
                        "description": "Review a file",
                        "arguments": [
                            { "name": "file", "required": true },
                            { "name": "focus" },
                        ],
                    })];
                    if grown {
                        prompts.push(json!({ "name": "later" }));
                    }
                    send(&mut out, reply(json!({ "prompts": prompts })));
                    continue;
                }
                (Some("prompts/get"), _) => {
                    let arguments = &request["params"]["arguments"];
                    let asked = format!(
                        "Review {} for {}",
                        arguments["file"].as_str().unwrap_or("?"),
                        arguments["focus"].as_str().unwrap_or("anything"),
                    );
                    let messages = json!([
                        { "role": "user", "content": { "type": "text", "text": asked } },
                        { "role": "user", "content": { "type": "resource", "resource": {
                            "uri": "fake://rules", "mimeType": "text/plain", "text": "the rules",
                        } } },
                    ]);
                    send(&mut out, reply(json!({ "messages": messages })));
                    continue;
                }
                (Some("tools/list"), _) => {
                    let mut listed = handler::handle(&request, extra).response.unwrap();
                    let tools = listed["result"]["tools"].as_array_mut().unwrap();
                    let schema = json!({ "type": "object", "properties": {} });
                    let mut names = vec!["roots", "grow", "form", "page"];
                    if grown {
                        names.push("grown");
                    }
                    for name in names {
                        tools.push(
                            json!({ "name": name, "description": name, "inputSchema": schema }),
                        );
                    }
                    send(&mut out, listed);
                    continue;
                }
                _ => {}
            }
        }
        let outcome = handler::handle(&request, extra);
        if let Some(response) = outcome.response {
            writeln!(out, "{response}").unwrap();
            out.flush().unwrap();
        }
        if outcome.exit {
            std::process::exit(0);
        }
    }
}

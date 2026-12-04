//! A fake IDE, as the extension of VS Code serves MCP over WebSocket: tmrw joins it, lists its
//! tools and calls `openDiff` and `close_tab` with the answers the extension gives.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tmrw_mcp::{Manager, Settings, Status};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::http::HeaderValue;

/// What the fake IDE was asked, by tool.
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// Serves one connection: answers the handshake, lists `openDiff` and `close_tab`, and answers
/// `openDiff` with `answer`.
async fn fake_ide(answer: Vec<&'static str>) -> (u16, Calls) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Calls::default();
    let seen = calls.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        // The extension speaks the `mcp` subprotocol, which tmrw asks for. The error type is
        // tungstenite's, as its callback requires.
        #[allow(clippy::result_large_err)]
        let subprotocol = |_: &Request, mut response: Response| {
            let mcp = HeaderValue::from_static("mcp");
            response.headers_mut().insert("Sec-WebSocket-Protocol", mcp);
            Ok(response)
        };
        let mut socket = tokio_tungstenite::accept_hdr_async(stream, subprotocol)
            .await
            .unwrap();
        while let Some(Ok(Message::Text(text))) = socket.next().await {
            let request: Value = serde_json::from_str(text.as_str()).unwrap();
            let Some(id) = request.get("id").cloned() else {
                continue;
            };
            let result = match request["method"].as_str() {
                Some("initialize") => json!({
                    "protocolVersion": request["params"]["protocolVersion"],
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "fake-ide", "version": "1" },
                }),
                Some("tools/list") => json!({ "tools": [
                    { "name": "openDiff", "inputSchema": { "type": "object" } },
                    { "name": "close_tab", "inputSchema": { "type": "object" } },
                ] }),
                Some("tools/call") => {
                    let name = request["params"]["name"].as_str().unwrap().to_owned();
                    let args = request["params"]["arguments"].clone();
                    seen.lock().unwrap().push((name.clone(), args));
                    let texts: Vec<&str> = match name.as_str() {
                        "openDiff" => answer.clone(),
                        _ => vec!["TAB_CLOSED"],
                    };
                    json!({ "content": texts.iter()
                        .map(|text| json!({ "type": "text", "text": text }))
                        .collect::<Vec<_>>() })
                }
                _ => json!({}),
            };
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            if socket.send(Message::text(reply.to_string())).await.is_err() {
                return;
            }
        }
    });
    (port, calls)
}

#[tokio::test]
async fn the_ide_shows_a_diff_and_tells_how_the_person_saved_it() {
    let (port, calls) = fake_ide(vec!["FILE_SAVED", "fn main() {}\n"]).await;
    let dir = tempfile::tempdir().unwrap();
    let env = HashMap::from([("HOME".to_owned(), dir.path().display().to_string())]);
    let mut settings = Settings::new(dir.path().to_path_buf(), env);
    settings.config = vec![
        json!({ "mcpServers": { "ide": {
            "type": "ws-ide",
            "url": format!("ws://127.0.0.1:{port}"),
            "ideName": "Fake",
        } } })
        .to_string(),
    ];
    let manager = Manager::start(settings).await.unwrap();
    assert_eq!(manager.status("ide"), Some(Status::Connected));
    let roster = manager.roster();

    let args = json!({
        "old_file_path": "/p/a.rs",
        "new_file_path": "/p/a.rs",
        "new_file_contents": "fn main() {}\n",
        "tab_name": "tab",
    });
    let answer = roster
        .call_hook_tool("ide", "openDiff", args.clone())
        .await
        .unwrap();
    assert_eq!(answer, "FILE_SAVED\nfn main() {}\n");
    roster
        .call_hook_tool("ide", "close_tab", json!({ "tab_name": "tab" }))
        .await
        .unwrap();
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls[0], ("openDiff".to_owned(), args));
    assert_eq!(calls[1].0, "close_tab");
    manager.shutdown().await;
}

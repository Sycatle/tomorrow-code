//! The tool against a fake server: this test binary itself, run as `fake_server` with
//! `TMRW_FAKE_LSP` set, so no script is written then executed.

use std::collections::HashMap;
use std::io::{BufRead, Write};

use serde_json::{Value, json};

use super::*;

const FAKE: &str = "TMRW_FAKE_LSP";

/// Answers as a small server would, on stdin and stdout. Hover gives the text the document has
/// now; a document whose text says `crash` ends the process; `workspace/symbol` echoes its
/// query; `textDocument/definition` points at the second line of the file it is asked about. A
/// document whose text says `bad` gets an error published at each version, and a save gets a
/// hint.
#[test]
#[ignore = "the fake language server: run by the other tests"]
fn fake_server() {
    if std::env::var_os(FAKE).is_none() {
        return;
    }
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut texts = HashMap::<String, String>::new();
    while let Some(message) = read(&mut input) {
        let params = &message["params"];
        let uri = params["textDocument"]["uri"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({ "capabilities": {} }),
            "textDocument/didOpen" => {
                let text = params["textDocument"]["text"].as_str().unwrap();
                publish_bad(&mut output, &uri, text, &params["textDocument"]["version"]);
                texts.insert(uri, text.into());
                continue;
            }
            "textDocument/didChange" => {
                let text = params["contentChanges"][0]["text"].as_str().unwrap();
                publish_bad(&mut output, &uri, text, &params["textDocument"]["version"]);
                texts.insert(uri, text.into());
                continue;
            }
            "textDocument/didSave" => {
                publish(&mut output, &uri, &Value::Null, "saved", 4);
                continue;
            }
            "textDocument/hover" => {
                let text = texts.get(&uri).cloned().unwrap_or_default();
                if text.contains("crash") {
                    std::process::exit(3);
                }
                json!({ "contents": { "kind": "plaintext", "value": text } })
            }
            "textDocument/definition" => json!([{
                "uri": uri,
                "range": { "start": { "line": 1, "character": 4 }, "end": { "line": 1, "character": 8 } },
            }]),
            "workspace/symbol" => json!([{
                "name": params["query"],
                "kind": 12,
                "location": { "uri": "file:///elsewhere/lib.rs", "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } } },
            }]),
            "textDocument/prepareCallHierarchy" => json!([]),
            _ if message.get("id").is_none() => continue,
            method => {
                write(
                    &mut output,
                    &json!({ "jsonrpc": "2.0", "id": message["id"], "error": { "code": -32601, "message": format!("no {method}") } }),
                );
                continue;
            }
        };
        write(
            &mut output,
            &json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }),
        );
    }
    std::process::exit(0);
}

fn publish_bad(output: &mut impl Write, uri: &str, text: &str, version: &Value) {
    if text.contains("bad") {
        publish(output, uri, version, "bad here", 1);
    }
}

fn publish(output: &mut impl Write, uri: &str, version: &Value, message: &str, severity: u64) {
    write(
        output,
        &json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": {
            "uri": uri,
            "version": version,
            "diagnostics": [{
                "range": { "start": { "line": 0, "character": 1 }, "end": { "line": 0, "character": 4 } },
                "severity": severity,
                "message": message,
                "source": "fake",
            }],
        } }),
    );
}

fn read(input: &mut impl BufRead) -> Option<Value> {
    let mut length = 0;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        match line.trim_end().split_once(": ") {
            Some((_, value)) => length = value.parse().ok()?,
            None => break,
        }
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn write(output: &mut impl Write, message: &Value) {
    let body = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    output.flush().unwrap();
}

fn fake(extension: &str) -> (String, LspServerConfig) {
    let exe = std::env::current_exe().unwrap();
    let config = LspServerConfig::from_json(&json!({
        "command": exe,
        "args": ["--quiet", "--ignored", "--exact", "lsp::tests::fake_server", "--test-threads=1"],
        "extensionToLanguage": { extension: "fake" },
        "env": { FAKE: "1" },
        "restartOnCrash": true,
        "maxRestarts": 1,
    }))
    .unwrap();
    ("plugin:fake:server".to_owned(), config)
}

fn tool(dir: &std::path::Path, declared: Vec<(String, LspServerConfig)>) -> Lsp {
    let env = std::env::vars().collect();
    Lsp::new(dir.to_path_buf(), env, declared, &mut Vec::new()).unwrap()
}

async fn call(lsp: &Lsp, input: Value) -> Result<String, String> {
    lsp.call(input).await
}

#[test]
fn no_server_declared_offers_no_tool() {
    assert!(
        Lsp::new(
            PathBuf::from("/"),
            HashMap::new(),
            Vec::new(),
            &mut Vec::new()
        )
        .is_none()
    );
}

#[test]
fn an_extension_two_servers_claim_goes_to_the_first() {
    let mut warnings = Vec::new();
    let (_, config) = fake(".rs");
    let lsp = Lsp::new(
        PathBuf::from("/"),
        HashMap::new(),
        vec![("a".into(), config.clone()), ("b".into(), config)],
        &mut warnings,
    )
    .unwrap();
    assert_eq!(
        lsp.servers.server_for(".rs").map(LspServer::name),
        Some("a")
    );
    assert_eq!(
        warnings,
        [r#"LSP: extension .rs already handled by "a"; "b" will not be used for .rs files"#]
    );
}

#[tokio::test]
async fn a_call_starts_the_server_and_answers_in_claude_codes_words() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.fk"), "first\nsecond\n").unwrap();
    std::fs::write(dir.path().join("notes.txt"), "x").unwrap();
    let lsp = tool(dir.path(), vec![fake(".FK")]);
    let at = |operation: &str, file: &str| json!({ "operation": operation, "filePath": file, "line": 1, "character": 1 });
    assert_eq!(
        call(&lsp, at("goToDefinition", "a.fk")).await.unwrap(),
        "Defined in a.fk:2:5"
    );
    assert_eq!(
        call(&lsp, at("hover", "a.fk")).await.unwrap(),
        "first\nsecond\n"
    );
    // The file changed on disk: the server is shown its new text.
    std::fs::write(dir.path().join("a.fk"), "third").unwrap();
    assert_eq!(call(&lsp, at("hover", "a.fk")).await.unwrap(), "third");
    let mut symbols = at("workspaceSymbol", "a.fk");
    symbols["query"] = json!("main");
    assert_eq!(
        call(&lsp, symbols).await.unwrap(),
        "Found 1 symbol in workspace:\n\n/elsewhere/lib.rs:\n  main (Function) - Line 1"
    );
    assert_eq!(
        call(&lsp, at("incomingCalls", "a.fk")).await.unwrap(),
        "No call hierarchy item found at this position"
    );
    assert_eq!(
        call(&lsp, at("findReferences", "a.fk")).await.unwrap(),
        "Error performing findReferences: LSP request 'textDocument/references' failed for server 'plugin:fake:server': no textDocument/references"
    );
    assert_eq!(
        call(&lsp, at("hover", "notes.txt")).await.unwrap(),
        "No LSP server available for file type: .txt"
    );
    assert_eq!(
        call(&lsp, at("hover", "missing.fk")).await.unwrap_err(),
        "File does not exist: missing.fk"
    );
    assert_eq!(
        call(&lsp, at("hover", ".")).await.unwrap_err(),
        "Path is not a file: ."
    );
    assert!(
        call(
            &lsp,
            json!({ "operation": "hover", "filePath": "a.fk", "line": 0, "character": 1 })
        )
        .await
        .unwrap_err()
        .contains("1-based")
    );
}

#[tokio::test]
async fn a_crashed_server_is_started_again_until_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.fk");
    std::fs::write(&file, "crash").unwrap();
    let lsp = tool(dir.path(), vec![fake(".fk")]);
    let hover = json!({ "operation": "hover", "filePath": file, "line": 1, "character": 1 });
    let crashed = "Error performing hover: LSP request 'textDocument/hover' failed for server 'plugin:fake:server': LSP server plugin:fake:server crashed with exit code 3";
    assert_eq!(call(&lsp, hover.clone()).await.unwrap(), crashed);
    // Started again: the crashes are counted from the last good start.
    std::fs::write(&file, "fine").unwrap();
    assert_eq!(call(&lsp, hover.clone()).await.unwrap(), "fine");
}

#[tokio::test]
async fn a_server_that_cannot_start_says_why_at_each_call() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.fk"), "x").unwrap();
    let config = LspServerConfig::from_json(&json!({
        "command": "/nonexistent/fake-ls",
        "extensionToLanguage": { ".fk": "fake" },
    }))
    .unwrap();
    let lsp = tool(dir.path(), vec![("plugin:p:s".into(), config)]);
    let hover = json!({ "operation": "hover", "filePath": "a.fk", "line": 1, "character": 1 });
    for _ in 0..2 {
        assert_eq!(
            call(&lsp, hover.clone()).await.unwrap(),
            "Error performing hover: spawn /nonexistent/fake-ls ENOENT"
        );
    }
}

#[tokio::test]
async fn a_server_that_exits_during_its_start_reports_its_crash() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.fk"), "x").unwrap();
    let config = LspServerConfig::from_json(&json!({
        "command": "/bin/sh",
        "args": ["-c", "exit 7"],
        "extensionToLanguage": { ".fk": "fake" },
    }))
    .unwrap();
    let lsp = tool(dir.path(), vec![("plugin:p:s".into(), config)]);
    let hover = json!({ "operation": "hover", "filePath": "a.fk", "line": 1, "character": 1 });
    assert_eq!(
        call(&lsp, hover).await.unwrap(),
        "Error performing hover: LSP server plugin:p:s crashed with exit code 7"
    );
}

#[tokio::test]
async fn locations_in_files_git_ignores_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status();
    if !git.is_ok_and(|status| status.success()) {
        return;
    }
    std::fs::write(dir.path().join(".gitignore"), "out/\n").unwrap();
    std::fs::create_dir(dir.path().join("out")).unwrap();
    std::fs::write(dir.path().join("out/b.fk"), "x").unwrap();
    std::fs::write(dir.path().join("a.fk"), "x").unwrap();
    let lsp = tool(dir.path(), vec![fake(".fk")]);
    let definition = |file: &str| json!({ "operation": "goToDefinition", "filePath": file, "line": 1, "character": 1 });
    assert_eq!(
        call(&lsp, definition("out/b.fk")).await.unwrap(),
        "No definition found. This may occur if the cursor is not on a symbol, or if the definition is in an external library not indexed by the LSP server."
    );
    assert_eq!(
        call(&lsp, definition("a.fk")).await.unwrap(),
        "Defined in a.fk:2:5"
    );
}

/// What the diagnostics tell within 10 s, until `wanted` is all there.
async fn told(diagnostics: &LspDiagnostics, wanted: &[&str]) -> String {
    let mut text = String::new();
    for _ in 0..200 {
        if let Some(new) = diagnostics.take() {
            text.push_str(&new);
        }
        if wanted.iter().all(|part| text.contains(part)) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    text
}

#[tokio::test]
async fn an_edited_file_is_shown_to_its_server_and_what_it_publishes_is_told_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.fk");
    std::fs::write(&file, "bad code").unwrap();
    let lsp = tool(dir.path(), vec![fake(".fk")]);
    let diagnostics = lsp.diagnostics();
    // The server starts at the edit, is shown the file, then told it was saved.
    diagnostics.edited(&file);
    let text = told(&diagnostics, &["bad here", "saved"]).await;
    assert!(text.starts_with(
        "<new-diagnostics>The following new diagnostic issues were detected:\na.fk:\n  \u{2718} [Line 1:2] bad here (fake)"
    ));
    assert!(text.contains("  \u{2605} [Line 1:2] saved (fake)"));
    // The same diagnostics, published again by the LSP tool's own view of the file, are not
    // told twice; an edit lets them be told again.
    let hover = json!({ "operation": "hover", "filePath": "a.fk", "line": 1, "character": 1 });
    std::fs::write(&file, "bad again").unwrap();
    call(&lsp, hover).await.unwrap();
    assert_eq!(diagnostics.take(), None);
    std::fs::write(&file, "still bad").unwrap();
    diagnostics.edited(&file);
    assert!(
        told(&diagnostics, &["bad here", "saved"])
            .await
            .contains("bad here")
    );
    // A file no server handles is only forgotten.
    diagnostics.edited(&dir.path().join("notes.txt"));
    assert_eq!(diagnostics.take(), None);
}

#[tokio::test]
async fn a_server_whose_diagnostics_are_off_tells_none() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.fk");
    std::fs::write(&file, "bad code").unwrap();
    let (name, config) = fake(".fk");
    let config = LspServerConfig::from_json(&json!({
        "command": config.command(),
        "args": config.args(),
        "extensionToLanguage": { ".fk": "fake" },
        "env": config.env(),
        "diagnostics": false,
    }))
    .unwrap();
    let lsp = tool(dir.path(), vec![(name, config)]);
    let hover = json!({ "operation": "hover", "filePath": "a.fk", "line": 1, "character": 1 });
    assert_eq!(call(&lsp, hover).await.unwrap(), "bad code");
    lsp.diagnostics().edited(&file);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(lsp.diagnostics().take(), None);
}

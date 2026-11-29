//! The real `tmrw` binary routes `--model gemini-…` to the Gemini adapter and an API-key account,
//! and `ollama/…` (or `--oss`) to a local OpenAI-compatible server with the profile of a small
//! model. The servers are local and the streams are the recordings of the provider tests.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const GEMINI: &str = include_str!("../../tmrw-provider/tests/fixtures/gemini_text.sse");
const CHAT: &str = include_str!("../../tmrw-provider/tests/fixtures/compat_deepseek_text.sse");
const KEY: &str = "AIza-test-gemini-key";

type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

/// Answers a stream to every request but `/api/show`, which answers like Ollama for a model that
/// supports tools and sets no `num_ctx`, and keeps what it received.
struct Server {
    url: String,
    seen: Seen,
}

impl Server {
    fn start(stream: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Seen::default();
        let record = seen.clone();
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut socket = connection.unwrap();
                let (path, head, body) = read_request(&mut socket);
                let (kind, text) = match path.as_str() {
                    "/api/show" => (
                        "application/json",
                        json!({
                            "model_info": { "qwen3.context_length": 40960 },
                            "capabilities": ["completion", "tools"],
                            "parameters": "stop \"<|im_end|>\"",
                        })
                        .to_string(),
                    ),
                    _ => ("text/event-stream", stream.to_owned()),
                };
                record.lock().unwrap().push((path, head, body));
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                    text.len()
                );
                socket.write_all(reply.as_bytes()).unwrap();
            }
        });
        Self { url, seen }
    }
}

fn read_request(socket: &mut std::net::TcpStream) -> (String, String, Value) {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = socket.read(&mut chunk).unwrap();
        assert!(
            read > 0,
            "connection closed before the request was complete"
        );
        data.extend_from_slice(&chunk[..read]);
        let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).to_string();
        let length = head
            .to_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("content-length:").map(str::to_owned))
            .map_or(0, |value| value.trim().parse::<usize>().unwrap());
        if data.len() >= end + 4 + length {
            let path = head.split_whitespace().nth(1).unwrap().to_owned();
            let body = serde_json::from_slice(&data[end + 4..end + 4 + length]).unwrap();
            return (path, head, body);
        }
    }
}

fn home() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["work", "data", "config", "home"] {
        std::fs::create_dir(dir.path().join(sub)).unwrap();
    }
    dir
}

fn tmrw(
    dir: &tempfile::TempDir,
    server: &Server,
    args: &[&str],
    stdin: &str,
) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tmrw"))
        .args(args)
        .current_dir(dir.path().join("work"))
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env("XDG_STATE_HOME", dir.path().join("data"))
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("HOME", dir.path().join("home"))
        .env("GEMINI_BASE_URL", &server.url)
        // Anthropic is not reachable: a run routed to it would fail.
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env_remove("GEMINI_CLI_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn tool_names(body: &Value) -> Vec<&str> {
    body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect()
}

/// An Ollama endpoint of `tmrw.jsonc` pointing at the fake server.
fn point_ollama_at(dir: &tempfile::TempDir, server: &Server) {
    let config = dir.path().join("config").join("tmrw");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("tmrw.jsonc"),
        format!(
            r#"{{ "endpoints": {{ "ollama": {{ "base_url": "{}/v1" }} }} }} // the rest is the preset"#,
            server.url
        ),
    )
    .unwrap();
}

#[test]
fn a_gemini_model_runs_on_the_gemini_adapter_with_the_stored_api_key() {
    let dir = home();
    let server = Server::start(GEMINI);

    let login = tmrw(
        &dir,
        &server,
        &[
            "login",
            "--provider",
            "gemini",
            "--api-key",
            "--account",
            "ai-studio",
        ],
        &format!("{KEY}\n"),
    );
    assert!(
        login.status.success(),
        "{}",
        String::from_utf8_lossy(&login.stderr)
    );

    let run = tmrw(
        &dir,
        &server,
        &[
            "-p",
            "dis ok",
            "--model",
            "gemini-2.5-flash",
            "--output-format",
            "json",
        ],
        "",
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let result: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], "Hello!");
    assert!(
        result["modelUsage"]["gemini-2.5-flash"].is_object(),
        "{result}"
    );

    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one request, and no Code Assist call");
    let (path, head, body) = &seen[0];
    assert_eq!(
        path,
        "/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
    );
    assert!(
        head.to_lowercase()
            .contains(&format!("x-goog-api-key: {KEY}").to_lowercase())
    );
    let names: Vec<&str> = body["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(
        names.contains(&"Edit") && names.contains(&"Write"),
        "{names:?}"
    );
    assert!(!names.contains(&"apply_patch"), "{names:?}");
}

#[test]
fn an_ollama_model_gets_the_core_tools_a_short_prompt_and_no_cost() {
    let dir = home();
    let server = Server::start(CHAT);
    point_ollama_at(&dir, &server);

    let run = tmrw(
        &dir,
        &server,
        &[
            "-p",
            "dis ok",
            "--model",
            "ollama/qwen3:8b",
            "--output-format",
            "json",
        ],
        "",
    );
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let result: Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(result["result"], "Hello!");
    assert_eq!(result["total_cost_usd"], 0.0);
    // The server reports no `num_ctx`: Ollama serves the model with its small default.
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("sets no num_ctx"), "{stderr}");
    assert!(!stderr.contains("tool support"), "{stderr}");

    let seen = server.seen.lock().unwrap();
    let paths: Vec<&str> = seen.iter().map(|(path, ..)| path.as_str()).collect();
    assert_eq!(paths, ["/api/show", "/v1/chat/completions"]);
    let (_, head, body) = &seen[1];
    assert!(!head.to_lowercase().contains("authorization"), "{head}");
    assert_eq!(body["model"], "qwen3:8b");
    let mut names = tool_names(body);
    names.sort_unstable();
    assert_eq!(names, ["Bash", "Edit", "Glob", "Grep", "Read", "Write"]);
    assert!(body["messages"][0]["content"].as_str().unwrap().len() < 1500);
}

#[test]
fn oss_sends_gpt_oss_to_ollama_and_a_bad_endpoint_file_is_an_error() {
    let dir = home();
    let server = Server::start(CHAT);
    point_ollama_at(&dir, &server);

    let run = tmrw(&dir, &server, &["-p", "dis ok", "--oss"], "");
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).contains("Hello!"));
    assert_eq!(server.seen.lock().unwrap()[1].2["model"], "gpt-oss:20b");

    let bare = tmrw(
        &dir,
        &server,
        &[
            "-p",
            "dis ok",
            "--local-provider",
            "ollama",
            "--model",
            "llama3.2",
        ],
        "",
    );
    assert!(bare.status.success());
    assert_eq!(
        server.seen.lock().unwrap().last().unwrap().2["model"],
        "llama3.2"
    );

    std::fs::write(
        dir.path().join("config").join("tmrw").join("tmrw.jsonc"),
        r#"{ "endpoints": [] }"#,
    )
    .unwrap();
    let broken = tmrw(&dir, &server, &["-p", "dis ok", "--model", "ollama/x"], "");
    assert!(!broken.status.success());
    assert!(
        String::from_utf8_lossy(&broken.stderr).contains("`endpoints` must be an object"),
        "{}",
        String::from_utf8_lossy(&broken.stderr)
    );
}

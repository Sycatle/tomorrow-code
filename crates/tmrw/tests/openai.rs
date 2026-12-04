//! The real `tmrw` binary routes `--model gpt-…` to the OpenAI adapter and an OpenAI account, and
//! speaks the Responses API to a local server. Nothing leaves the machine.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::Value;

const TEXT: &str = include_str!("../../tmrw-provider/tests/fixtures/openai_text.sse");
const KEY: &str = "sk-test-openai-key";

/// Answers every request with the recorded text stream and keeps what it received.
struct Server {
    url: String,
    seen: Arc<Mutex<Vec<(String, String, Value)>>>,
}

impl Server {
    fn start() -> Self {
        Self::answering(TEXT)
    }

    /// Answers every request with `stream`.
    fn answering(answer: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut socket = stream.unwrap();
                let (path, head, body) = read_request(&mut socket);
                record.lock().unwrap().push((path, head, body));
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                    answer.len()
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

fn tmrw(
    dir: &tempfile::TempDir,
    server: &Server,
    args: &[&str],
    stdin: &str,
) -> std::process::Output {
    tmrw_with(dir, server, "http://127.0.0.1:9", args, stdin)
}

fn tmrw_with(
    dir: &tempfile::TempDir,
    server: &Server,
    anthropic: &str,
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
        .env("OPENAI_BASE_URL", &server.url)
        // Unless a test serves it, Anthropic is not reachable: a run routed to it would fail.
        .env("ANTHROPIC_BASE_URL", anthropic)
        .env_remove("CODEX_HOME")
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

#[test]
fn a_gpt_model_runs_on_the_openai_adapter_with_the_openai_account() {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["work", "data", "config", "home"] {
        std::fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let server = Server::start();

    let login = tmrw(
        &dir,
        &server,
        &[
            "login",
            "--provider",
            "openai",
            "--api-key",
            "--account",
            "work-key",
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
            "gpt-5.5",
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
    assert_eq!(result["type"], "result");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], "Hello!");
    assert_eq!(result["modelUsage"].as_object().unwrap().len(), 1);
    assert!(result["modelUsage"]["gpt-5.5"].is_object(), "{result}");

    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one Responses request");
    let (path, head, body) = &seen[0];
    assert_eq!(path, "/responses");
    assert!(
        head.to_lowercase()
            .contains(&format!("authorization: bearer {KEY}"))
    );
    assert_eq!(body["model"], "gpt-5.5");
    assert_eq!(body["stream"], true);
    assert_eq!(body["reasoning"]["effort"], "medium");
    assert!(body["prompt_cache_key"].is_string());
    let tools = body["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"apply_patch"), "{names:?}");
    assert!(
        !names.contains(&"Edit") && !names.contains(&"Write"),
        "{names:?}"
    );
    assert!(
        body["instructions"]
            .as_str()
            .unwrap()
            .contains("apply_patch")
    );
}

/// A text answer of the Messages API.
const CLAUDE_TEXT: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-haiku-5-5\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Going on.\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":3}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

/// The switch of plan B to another provider: the session resumed on a model of another provider
/// takes the conversation over, its history sent to the new provider.
#[test]
fn a_session_resumed_on_another_provider_takes_its_conversation_over() {
    let dir = tempfile::tempdir().unwrap();
    for sub in ["work", "data", "config", "home"] {
        std::fs::create_dir(dir.path().join(sub)).unwrap();
    }
    let openai = Server::start();
    let claude = Server::answering(CLAUDE_TEXT);
    for (provider, key) in [("openai", KEY), ("anthropic", "sk-ant-test-key")] {
        let login = tmrw(
            &dir,
            &openai,
            &[
                "login",
                "--provider",
                provider,
                "--api-key",
                "--account",
                "key",
            ],
            &format!("{key}\n"),
        );
        assert!(
            login.status.success(),
            "{}",
            String::from_utf8_lossy(&login.stderr)
        );
    }
    let first = tmrw(
        &dir,
        &openai,
        &[
            "-p",
            "remember the word banana",
            "--model",
            "gpt-5.5",
            "--output-format",
            "json",
        ],
        "",
    );
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first: Value = serde_json::from_slice(&first.stdout).unwrap();
    let session = first["session_id"].as_str().unwrap().to_owned();

    let resumed = tmrw_with(
        &dir,
        &openai,
        &claude.url,
        &[
            "-p",
            "go on",
            "--resume",
            &session,
            "--model",
            "claude-haiku-5-5",
            "--output-format",
            "json",
        ],
        "",
    );
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let resumed: Value = serde_json::from_slice(&resumed.stdout).unwrap();
    assert_eq!(resumed["result"], "Going on.", "{resumed}");
    let seen = claude.seen.lock().unwrap();
    let (_, _, body) = seen
        .iter()
        .find(|(path, _, body)| path.starts_with("/v1/messages") && body["stream"] == true)
        .expect("the conversation reached the new provider");
    assert_eq!(body["model"], "claude-haiku-5-5");
    let sent = body["messages"].to_string();
    assert!(sent.contains("banana"), "the history went over: {sent}");
    assert!(
        sent.contains("Hello!"),
        "with the answer of the old provider: {sent}"
    );
}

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
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{TEXT}",
                    TEXT.len()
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_tmrw"))
        .args(args)
        .current_dir(dir.path().join("work"))
        .env("XDG_DATA_HOME", dir.path().join("data"))
        .env("XDG_STATE_HOME", dir.path().join("data"))
        .env("XDG_CONFIG_HOME", dir.path().join("config"))
        .env("HOME", dir.path().join("home"))
        .env("OPENAI_BASE_URL", &server.url)
        // Anthropic is not reachable: a run routed to it would fail.
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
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

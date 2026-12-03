//! The fallback of an executor whose adapter is missing or fails: `claude -p` with stream-json,
//! `codex exec --json`. The sandbox of tmrw surrounds the process; nothing can be intercepted
//! during the turn, the session is told so.

use std::path::Path;

use serde_json::{Value, json};
use tmrw_core::{ExecutorEnd, TurnIo};
use tmrw_provider::{StopReason, Usage};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::Target;
use super::confine::Confine;

/// What a line of the stream says.
#[derive(Debug, PartialEq)]
pub(crate) enum Frame {
    Text(String),
    End {
        usage: Usage,
        cost_usd: Option<f64>,
        error: Option<String>,
    },
}

/// Whether `command` can be started: a path that exists, or a name found in the `PATH`.
pub(crate) fn on_path(command: &str) -> bool {
    if command.contains('/') {
        return Path::new(command).is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(command).is_file()))
}

pub(crate) async fn run(
    target: &Target,
    confine: &Confine,
    prompt: String,
    io: &mut dyn TurnIo,
) -> ExecutorEnd {
    let claude = target.name == "claude-code";
    let program = if claude { "claude" } else { "codex" };
    let failed = |error: String| ExecutorEnd {
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
        cost_usd: None,
        error: Some(error),
    };
    if !on_path(program) {
        return failed(format!(
            "'{program}' not found: install Claude Code or Codex"
        ));
    }
    let mut args: Vec<String> = if claude {
        [
            "-p",
            "--output-format",
            "stream-json",
            "--input-format",
            "stream-json",
            "--verbose",
        ]
        .map(String::from)
        .into()
    } else {
        ["exec", "--json"].map(String::from).into()
    };
    if !target.model.is_empty() {
        args.push(if claude { "--model" } else { "-m" }.into());
        args.push(target.model.clone());
    }
    if !claude {
        args.push(prompt.clone());
    }
    let env: Vec<_> = target.spec.env.clone().into_iter().collect();
    let mut process = match confine.start(program, &args, &env).await {
        Ok(process) => process,
        Err(error) => return failed(format!("cannot start '{program}': {error}")),
    };
    if let Some(mut stdin) = process.child.stdin.take() {
        if claude {
            let line = json!({
                "type": "user",
                "message": { "role": "user", "content": [{ "type": "text", "text": prompt }] },
            });
            let _ = stdin.write_all(format!("{line}\n").as_bytes()).await;
        }
    }
    let Some(stdout) = process.child.stdout.take() else {
        return failed("no stdout".into());
    };
    let mut lines = BufReader::new(stdout).lines();
    let mut answer = String::new();
    while let Ok(Some(line)) = lines.next_line().await {
        match parse(claude, &line) {
            Some(Frame::Text(text)) => {
                answer.push_str(&text);
                io.text(text).await;
            }
            Some(Frame::End {
                mut usage,
                cost_usd,
                error,
            }) => {
                if usage == Usage::default() {
                    usage = estimate(&prompt, &answer);
                }
                return ExecutorEnd {
                    stop_reason: StopReason::EndTurn,
                    usage,
                    cost_usd,
                    error,
                };
            }
            None => {}
        }
    }
    let error = answer
        .is_empty()
        .then(|| format!("'{program}' ended without an answer"));
    ExecutorEnd {
        stop_reason: StopReason::EndTurn,
        usage: estimate(&prompt, &answer),
        cost_usd: None,
        error,
    }
}

/// The cost of a turn that does not report its usage: four characters to the token.
fn estimate(prompt: &str, answer: &str) -> Usage {
    Usage {
        input_tokens: prompt.chars().count() as u64 / 4,
        output_tokens: answer.chars().count() as u64 / 4,
        ..Usage::default()
    }
}

/// One line of the stream of `claude -p` (`claude`) or of `codex exec --json`.
pub(crate) fn parse(claude: bool, line: &str) -> Option<Frame> {
    let event: Value = serde_json::from_str(line).ok()?;
    if claude {
        claude_frame(&event)
    } else {
        codex_frame(&event)
    }
}

fn claude_frame(event: &Value) -> Option<Frame> {
    match event["type"].as_str()? {
        "assistant" => {
            let text: String = event["message"]["content"]
                .as_array()?
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect();
            (!text.is_empty()).then_some(Frame::Text(text))
        }
        "result" => {
            let usage = &event["usage"];
            let count = |key: &str| usage[key].as_u64().unwrap_or_default();
            Some(Frame::End {
                usage: Usage {
                    input_tokens: count("input_tokens"),
                    output_tokens: count("output_tokens"),
                    cache_read_input_tokens: count("cache_read_input_tokens"),
                    cache_creation_input_tokens: count("cache_creation_input_tokens"),
                    ..Usage::default()
                },
                cost_usd: event["total_cost_usd"].as_f64(),
                error: (event["is_error"] == true).then(|| {
                    event["result"]
                        .as_str()
                        .unwrap_or("the turn failed")
                        .to_owned()
                }),
            })
        }
        _ => None,
    }
}

fn codex_frame(event: &Value) -> Option<Frame> {
    match event["type"].as_str()? {
        "item.completed" if event["item"]["type"] == "agent_message" => {
            Some(Frame::Text(event["item"]["text"].as_str()?.to_owned()))
        }
        "turn.completed" => {
            let usage = &event["usage"];
            let count = |key: &str| usage[key].as_u64().unwrap_or_default();
            let cached = count("cached_input_tokens");
            Some(Frame::End {
                usage: Usage {
                    input_tokens: count("input_tokens").saturating_sub(cached),
                    output_tokens: count("output_tokens"),
                    cache_read_input_tokens: cached,
                    ..Usage::default()
                },
                cost_usd: None,
                error: None,
            })
        }
        "turn.failed" => Some(Frame::End {
            usage: Usage::default(),
            cost_usd: None,
            error: Some(
                event["error"]["message"]
                    .as_str()
                    .unwrap_or("the turn failed")
                    .to_owned(),
            ),
        }),
        _ => None,
    }
}

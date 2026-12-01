//! `tmrw -p`: the headless mode, compatible with `claude -p` (ADR 0005).
//!
//! `run` takes its provider and its environment as arguments, so tests drive it with a scripted
//! provider and a temporary journal.
//!
//! Differences from `claude -p` in this tranche:
//! - MCP: servers come from `.mcp.json`, `~/.claude.json`, `--mcp-config` and
//!   `--strict-mcp-config`, and `-p` waits for them to answer, up to their timeout, before the
//!   prompt goes (the terminal client connects them in the background). Their tools are deferred
//!   (`tmrw-mcp`): they are sent in
//!   `tools` with `defer_loading`, the model loads them with `ToolSearch` (a `tool_result` of
//!   `tool_reference` blocks), and the policy sees them as `mcp__srv__tool`. Subagents inherit
//!   them unless their `tools` list leaves them out.
//!   Servers of a project `.mcp.json` are used without an approval step, and OAuth is not supported.
//! - Permissions: `tmrw-policy` evaluates the `permissions` of `~/.claude/settings.json`,
//!   `.claude/settings.json` and `.claude/settings.local.json`, the `permissions` of
//!   `.tmrw/tmrw.local.jsonc` (ADR 0019), `--allowedTools`,
//!   `--disallowedTools` and `--permission-mode` (deny, then ask, then allow). `--tools` and the
//!   bare names of `--disallowedTools` take tools out of the request instead. A call that would
//!   ask is refused, as nobody can answer: the refusal is an error `tool_result` listed in
//!   `permission_denials`, and the run still exits 0. Reads inside the working directory need no
//!   rule; `acceptEdits` also allows file edits there but never Bash; `bypassPermissions` allows
//!   everything no deny or ask rule names. `claude -p` approves some filesystem commands
//!   (`touch`, `mkdir`, ...) in `acceptEdits` and a read-only command set in every mode: not here.
//! - Bash `run_in_background` writes the output to a file the model reads with `Read` and stops
//!   with `TaskStop` (Claude Code 2.1.326 has no `BashOutput` or `KillShell`). `claude -p` waits
//!   for such commands; tmrw kills the ones left when the run ends. There is no completion notice.
//! - `WebSearch` is the API's server tool, sent only when the policy allows it (default mode asks,
//!   so headless needs `--allowedTools WebSearch` or `bypassPermissions`). `Skill` is sent only
//!   when the `skills` of `.tmrw`, `.agents` or `.claude` (the project's, then the user's) hold a
//!   skill the model may invoke; `.tmrw` wins over `.agents`, which wins over `.claude`. Skills read
//!   `name`, `description`, `when_to_use` and `disable-model-invocation`, and `$ARGUMENTS`; the
//!   other frontmatter fields, `!` injection and plugin skills are not supported.
//! - `AGENTS.md` and `CLAUDE.md` (the first one first, once if one imports or links to the other,
//!   ADR 0019) are read once at the start (`tmrw_context::Instructions`: the user's, then each
//!   directory from the git root to the working directory, `@imports` followed) and sent as Claude
//!   Code does, in a `<system-reminder>` block at the head of the first user message (ADR 0015),
//!   so that the system prompt does not depend on the project. It is written to the journal once,
//!   as a message of its own, which a resume reads back unchanged; the Anthropic adapter puts a 1 h
//!   cache breakpoint on it. Subagents get it too. The `# currentDate` part is not sent.
//! - The prompt is read from stdin only when no prompt argument is given.
//! - `--input-format stream-json` reads stdin as `user` messages, one JSON line each (a text, or
//!   `text` and base64 `image` blocks, at most 5 MB each: the way to send images). Each message
//!   is a turn, the next one starting when the previous one has ended; the first turn that fails
//!   ends the run. `--output-format stream-json` prints the `result` of every turn, the other
//!   formats the one of the last turn (or of the failed one). Another type of line or another
//!   block is refused, before the model is called. The messages are all read before the first
//!   turn: a client cannot wait for an answer to write the next message.
//! - `total_cost_usd` and `costUSD` are 0 (no price list); `apiKeySource` is `none`;
//!   `slash_commands`, `skills`, `plugins`, `agents` and `mcp_servers` are empty; `usage` holds
//!   the four token counters only; `timestamp`, `tool_use_result` and `tool_result_meta` are
//!   not printed; `rate_limit_event` and `thinking_tokens` lines are never emitted.
//! - Subagents (`Task`): their messages are journaled under the session that launched them but
//!   not printed, and `stream-json` carries no `parent_tool_use_id`; a background subagent's
//!   report is announced by `Event::BackgroundResult` and the run waits for it before it ends.
//! - Named accounts: `--account`, then `tmrw.jsonc`, then the provider's default account. The
//!   account is in the `system/init` line (`account`) and in the journal; when its subscription
//!   window is exhausted the request moves to the next account of the failover order, with a
//!   warning on stderr and a journal row. `apiKeySource` stays `none`.
//! - `--model` takes Claude Code's aliases (`sonnet`, `opus`, `haiku`, `fable`, `best`,
//!   `default`), sent as the model they stand for; `opusplan` is not one. Its name picks the
//!   provider (`gpt-`, `codex-`, `chatgpt-` and `o3`-style names go to OpenAI,
//!   `gemini-` to Google, `endpoint/model` to the OpenAI-compatible endpoint of that name, the
//!   rest to Anthropic) unless `--provider` says otherwise, and its family decides the system
//!   prompt layer, the tools (`apply_patch` for GPT, `Edit` and `Write` for the others, the six
//!   core tools only for a small local model) and the default `--effort`; `init` and `result`
//!   keep the same shape. `--oss` and `--local-provider` send the model to Ollama or LM Studio.
//! - Error results use `error_during_execution`, `terminal_reason: "error"` and an HTTP-like
//!   `api_error_status` per error kind; Claude Code's exact values for them are not recorded.

mod output;

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tmrw_core::{Command, Event, MAX_TURNS};
use tmrw_provider::{ContentBlock, ImageSource, Message, Provider, StopReason, Usage};
use tokio::sync::mpsc;

use crate::cli::{Cli, InputFormat, OutputFormat};
use crate::session::{
    Audience, Connection, Harness, SessionInfo, SessionPlan, Started, Startup, is_uuid, uuid,
};
use output::Outcome;

pub use crate::session::Env;

/// Runs one prompt and returns the exit code: 0 on success, 1 on any error, as `claude -p`.
pub async fn run(
    cli: &Cli,
    env: Env,
    provider: Arc<dyn Provider>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let started = Instant::now();
    let inputs = match check_args(cli, &env) {
        Ok(inputs) => inputs,
        Err(message) => return fail(err, &message).unwrap_or(1),
    };
    let plan = match SessionPlan::resolve(cli, &env) {
        Ok(plan) => plan,
        Err(message) => return fail(err, &message).unwrap_or(1),
    };
    // `claude -p` waits for the MCP servers it starts with: the run begins when they have answered.
    let session = Harness::start(
        cli,
        env,
        plan,
        provider,
        Audience::Headless,
        Startup::Settled,
    );
    let session = match session.await {
        Ok(session) => session,
        Err(failure) => {
            let warned = show_warnings(err, &failure.warnings);
            return warned
                .and_then(|()| fail(err, &failure.message))
                .unwrap_or(1);
        }
    };
    let Started {
        harness,
        connection,
        info,
        warnings,
        progress,
    } = session;
    let problems = progress.borrow().problems();
    // A write failure means nobody reads the output (closed pipe): stop with the error code.
    let warned = show_warnings(err, &warnings).and_then(|()| show_warnings(err, &problems));
    let code = match warned {
        Ok(()) => {
            let job = Job { inputs, started };
            drive(cli, &harness, &info, connection, job, out, err)
                .await
                .unwrap_or(1)
        }
        Err(_) => 1,
    };
    // `claude -p` waits for its background commands; tmrw ends them with the session.
    harness.shutdown().await;
    code
}

/// What the run is for: the inputs, one turn each, and when the clock of the result started.
struct Job {
    inputs: Vec<Input>,
    started: Instant,
}

fn show_warnings(err: &mut impl Write, warnings: &[String]) -> io::Result<()> {
    warnings
        .iter()
        .try_for_each(|warning| writeln!(err, "Warning: {warning}"))
}

async fn drive(
    cli: &Cli,
    harness: &Harness,
    info: &SessionInfo,
    connection: Connection,
    job: Job,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let Job { inputs, started } = job;
    let Connection {
        commands,
        mut events,
    } = connection;
    if cli.output_format == OutputFormat::StreamJson {
        let init = output::init(
            &info.id,
            &info.cwd,
            info.tool_names.clone(),
            &info.model,
            info.permission_mode.name(),
            info.account.as_deref(),
        );
        emit(out, &init)?;
    }
    let mut commands = Some(commands);
    let mut inputs = inputs.into_iter().peekable();
    let mut started = started;
    let mut code = 0;
    // One turn per message, the next one starting when the previous one has ended; the first
    // turn that fails ends the run.
    while let Some(input) = inputs.next() {
        let last = inputs.peek().is_none();
        // The core stops by itself once the last turn ends and no command can follow.
        let sender = if last {
            commands.take()
        } else {
            commands.clone()
        };
        let sent = match sender {
            Some(commands) => commands
                .send(Command::Prompt {
                    text: input.text,
                    images: input.images,
                })
                .await
                .is_ok(),
            None => false,
        };
        if !sent {
            return fail(err, "the agent stopped before the run started");
        }
        let turn = Turn { started, last };
        code = run_turn(cli, harness, info, &mut events, turn, out, err).await?;
        if code != 0 {
            break;
        }
        started = Instant::now();
    }
    Ok(code)
}

/// A turn of the run: when its clock started, and whether it is the one that ends the run.
struct Turn {
    started: Instant,
    last: bool,
}

/// Reads the events of one turn up to its end, prints what the output format shows of it and
/// returns its exit code.
async fn run_turn(
    cli: &Cli,
    harness: &Harness,
    info: &SessionInfo,
    events: &mut mpsc::Receiver<Event>,
    turn: Turn,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let Turn { started, last } = turn;
    let session_id = info.id.clone();
    let model = info.model.clone();
    let format = cli.output_format;
    let mut text = String::new();
    let mut stats = Stats::default();
    let mut tool_calls = HashMap::<String, (String, Value)>::new();
    let mut denials = Vec::new();
    // How the turn ended: the error kind and message, or `None` for success.
    let mut failure = None;
    let mut finished = false;
    while let Some(event) = events.recv().await {
        match event {
            Event::TextDelta { text: delta, .. } => text.push_str(&delta),
            Event::ThinkingDelta { .. } => {}
            // The headless run has no one to ask: the permissions refuse before they would.
            Event::PermissionRequest { .. } => {}
            Event::CacheTurn { turn, .. } => {
                if format == OutputFormat::StreamJson {
                    emit(out, &output::cache_turn(&session_id, &turn))?;
                }
            }
            // Only a host that sends `Command::Context` gets the answer.
            Event::Context { .. } => {}
            // The decisions are in the journal; a run has no one to tell, and no command that
            // changes the settings.
            Event::ContextDecision { .. } | Event::ContextChanged { .. } => {}
            // A run is not interactive: it relays nothing, and has no `/full`.
            Event::Chapter { .. } | Event::ChapterAbandoned { .. } => {}
            // What the model said before the result is not the answer.
            Event::BackgroundResult { .. } => text.clear(),
            Event::AssistantMessage {
                message,
                usage,
                stop_reason,
                api_ms,
                ..
            } => {
                stats.answer = answer_after_search(
                    &message,
                    stats.stop_reason.as_ref() == Some(&StopReason::PauseTurn),
                );
                stats.calls += 1;
                stats.api_ms += u128::from(api_ms);
                stats.usage = stats.usage + usage;
                stats.cost_usd += usage.call_cost_usd(&model).unwrap_or(0.0);
                stats.stop_reason = Some(stop_reason);
                if format == OutputFormat::StreamJson {
                    let message_id = format!("msg_{}", &uuid().replace('-', "")[..24]);
                    for block in &message.content {
                        emit(
                            out,
                            &output::assistant(&session_id, &model, &message_id, block, &usage),
                        )?;
                    }
                }
            }
            // The summary request is billed like any call.
            Event::Compacted { usage, .. } => {
                stats.usage = stats.usage + usage;
                stats.cost_usd += usage.call_cost_usd(&model).unwrap_or(0.0);
            }
            Event::CompactionFailed { message, .. } => writeln!(
                err,
                "Warning: the conversation could not be compacted, going on with it as it is: {message}"
            )?,
            Event::ModelFallback { fallback, .. } => writeln!(
                err,
                "Warning: {} is busy or unavailable: {} answers this request.",
                fallback.from, fallback.to
            )?,
            Event::AccountSwitch { switch, .. } => writeln!(
                err,
                "Warning: account '{}' of {}: {}; switching to '{}'. The prompt cache of this conversation is read again on the new account.",
                switch.from, switch.provider, switch.reason, switch.to
            )?,
            Event::ToolCall {
                id, name, input, ..
            } => {
                tool_calls.insert(id, (name, input));
                // Text before a tool call is commentary, not the answer.
                text.clear();
            }
            Event::ToolResult {
                id,
                content,
                is_error,
                denied,
                ..
            } => {
                if denied {
                    let (name, input) = tool_calls.get(&id).cloned().unwrap_or_default();
                    denials.push(json!({
                        "tool_name": name,
                        "tool_use_id": id,
                        "tool_input": input,
                    }));
                }
                if format == OutputFormat::StreamJson {
                    emit(out, &output::user(&session_id, &id, &content, is_error))?;
                }
            }
            Event::TurnEnd { .. } => finished = true,
            Event::Error { kind, message, .. } => {
                failure = Some((Some(kind), message));
                finished = true;
            }
            Event::Interrupted { .. } => {
                failure = Some((None, "the run was interrupted".into()));
                finished = true;
            }
        }
        if let Some(error) = harness.journal_error() {
            writeln!(err, "Warning: the journal stopped recording: {error}")?;
        }
        if finished {
            break;
        }
    }
    if !finished {
        failure = Some((None, "the agent stopped without finishing the turn".into()));
    }

    let max_turns = failure
        .as_ref()
        .is_some_and(|(_, message)| message == MAX_TURNS);
    let (subtype, terminal_reason, api_error_status) = match &failure {
        None => ("success", "completed", None),
        Some(_) if max_turns => ("error_max_turns", "max_turns", None),
        Some((kind, _)) => (
            "error_during_execution",
            "error",
            kind.and_then(output::api_error_status),
        ),
    };
    let outcome = Outcome {
        session_id,
        model,
        is_error: failure.is_some(),
        subtype,
        terminal_reason,
        result: failure.is_none().then(|| stats.answer.unwrap_or(text)),
        errors: match (&failure, cli.max_turns) {
            (None, _) => Vec::new(),
            (Some(_), Some(max)) if max_turns => {
                vec![format!("Reached maximum number of turns ({max})")]
            }
            (Some((_, message)), _) => vec![message.clone()],
        },
        stop_reason: stats.stop_reason,
        api_error_status,
        // Claude Code counts the turn it refused to start.
        num_turns: stats.calls + u32::from(max_turns),
        duration_ms: started.elapsed().as_millis(),
        duration_api_ms: stats.api_ms,
        usage: stats.usage,
        cost_usd: stats.cost_usd,
        permission_denials: denials,
    };
    // `stream-json` gives the result of every turn; the other formats, the one that ends the run.
    if !last && !outcome.is_error && format != OutputFormat::StreamJson {
        return Ok(0);
    }
    match format {
        // Like `claude -p`: only the final answer, once the run is over.
        OutputFormat::Text => {
            if let Some(result) = &outcome.result {
                writeln!(out, "{result}")?;
            }
            if let Some(message) = outcome.errors.first() {
                writeln!(err, "Error: {message}")?;
            }
        }
        OutputFormat::Json | OutputFormat::StreamJson => emit(out, &output::result(&outcome))?,
    }
    Ok(i32::from(outcome.is_error))
}

/// What the user asks: a text, and the images that go with it.
#[derive(Debug, PartialEq, Eq)]
struct Input {
    text: String,
    images: Vec<ImageSource>,
}

impl Input {
    fn text(text: String) -> Self {
        Self {
            text,
            images: Vec::new(),
        }
    }

    /// The prompt of a `--input-format stream-json` run: one `user` message per line, as Claude
    /// Code reads them, whose `content` is a text or blocks of `text` and base64 `image`.
    ///
    /// # Errors
    /// A message for the user: a line that is no JSON, a message that is not a `user` one, a block
    /// other than text and base64 image, an image that cannot be sent, or no message at all. Each
    /// message is one turn of the run, in the order of the lines.
    fn from_stream(lines: &str) -> Result<Vec<Self>, String> {
        let inputs = lines
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(at, line)| Self::from_message(at + 1, line))
            .collect::<Result<Vec<_>, _>>()?;
        if inputs.is_empty() {
            return Err(NO_INPUT.into());
        }
        Ok(inputs)
    }

    /// The `user` message of line `line_number` of a stream.
    fn from_message(line_number: usize, line: &str) -> Result<Self, String> {
        let invalid = |reason: &str| format!("stream-json input, line {line_number}: {reason}");
        let value = serde_json::from_str::<Value>(line)
            .map_err(|error| invalid(&format!("not valid JSON ({error})")))?;
        if value["type"] != "user" {
            return Err(invalid("only messages of type \"user\" are supported"));
        }
        let mut input = Self::text(String::new());
        match &value["message"]["content"] {
            Value::String(text) => input.text.clone_from(text),
            Value::Array(blocks) => {
                let mut texts = Vec::new();
                for block in blocks {
                    match block["type"].as_str() {
                        Some("text") => texts.push(block["text"].as_str().unwrap_or_default()),
                        Some("image") => {
                            let image =
                                serde_json::from_value::<ImageSource>(block["source"].clone())
                                    .map_err(|_| invalid("an image must have a base64 source"))?;
                            image.check().map_err(|reason| invalid(&reason))?;
                            input.images.push(image);
                        }
                        other => {
                            return Err(invalid(&format!(
                                "unsupported content block {}: only text and image",
                                other.unwrap_or("without type")
                            )));
                        }
                    }
                }
                input.text = texts.join("\n");
            }
            _ => return Err(invalid("message.content must be a string or an array")),
        }
        if input.text.trim().is_empty() && input.images.is_empty() {
            return Err(NO_INPUT.into());
        }
        Ok(input)
    }
}

const NO_INPUT: &str =
    "Input must be provided either through stdin or as a prompt argument when using --print";

/// Validates the options and returns the prompts, one per turn.
fn check_args(cli: &Cli, env: &Env) -> Result<Vec<Input>, String> {
    if cli.output_format == OutputFormat::StreamJson && !cli.verbose {
        return Err("When using --print, --output-format=stream-json requires --verbose".into());
    }
    if let Some(id) = &cli.session_id {
        if !is_uuid(id) {
            return Err("Invalid session ID. Must be a valid UUID.".into());
        }
        if cli.resume.is_some() || cli.continue_session {
            return Err(
                "--session-id can only be used with --continue or --resume if --fork-session \
                 is also specified."
                    .into(),
            );
        }
    }
    if cli.input_format == InputFormat::StreamJson {
        // The prompt comes from stdin, as in `claude -p`; an argument is not read.
        return Input::from_stream(env.stdin.as_deref().unwrap_or_default());
    }
    cli.prompt
        .clone()
        .or_else(|| env.stdin.clone())
        .filter(|prompt| !prompt.trim().is_empty())
        .map(|prompt| vec![Input::text(prompt)])
        .ok_or_else(|| NO_INPUT.into())
}

/// What the run cost so far, summed over its model calls.
#[derive(Default)]
struct Stats {
    calls: u32,
    api_ms: u128,
    usage: Usage,
    /// List-price cost, call by call: a price tier is judged on each call.
    cost_usd: f64,
    stop_reason: Option<StopReason>,
    /// The final text of a run that searched the web, where the streamed text would also hold
    /// what the model said before and between the searches.
    answer: Option<String>,
}

/// A search is a server tool: no `ToolCall` event separates the model's commentary from its
/// answer, so the answer is the text after the last search result of the message. After a
/// `pause_turn` the message continues the paused one, whose text was only commentary.
fn answer_after_search(message: &Message, resumed: bool) -> Option<String> {
    let after = message
        .content
        .iter()
        .rposition(|block| matches!(block, ContentBlock::WebSearchToolResult { .. }))
        .map_or(0, |at| at + 1);
    let searched = after > 0;
    (searched || resumed).then(|| {
        message.content[after..]
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    })
}

fn emit(out: &mut impl Write, value: &Value) -> io::Result<()> {
    writeln!(out, "{value}")?;
    out.flush()
}

fn fail(err: &mut impl Write, message: &str) -> io::Result<i32> {
    writeln!(err, "Error: {message}")?;
    Ok(1)
}

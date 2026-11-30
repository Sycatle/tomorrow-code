//! `tmrw -p`: the headless mode, compatible with `claude -p` (ADR 0005).
//!
//! `run` takes its provider and its environment as arguments, so tests drive it with a scripted
//! provider and a temporary journal.
//!
//! Differences from `claude -p` in this tranche:
//! - MCP: servers come from `.mcp.json`, `~/.claude.json`, `--mcp-config` and
//!   `--strict-mcp-config`, and their tools are deferred (`tmrw-mcp`): they are sent in
//!   `tools` with `defer_loading`, the model loads them with `ToolSearch` (a `tool_result` of
//!   `tool_reference` blocks), and the policy sees them as `mcp__srv__tool`. Subagents inherit
//!   them unless their `tools` list leaves them out.
//!   Servers of a project `.mcp.json` are used without an approval step, and OAuth is not supported.
//! - Permissions: `tmrw-policy` evaluates the `permissions` of `~/.claude/settings.json`,
//!   `.claude/settings.json` and `.claude/settings.local.json`, `--allowedTools`,
//!   `--disallowedTools` and `--permission-mode` (deny, then ask, then allow). A call that would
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
//!   when `~/.claude/skills` or `.claude/skills` hold a skill the model may invoke. Skills read
//!   `name`, `description`, `when_to_use` and `disable-model-invocation`, and `$ARGUMENTS`; the
//!   other frontmatter fields, `!` injection and plugin skills are not supported.
//! - The prompt is read from stdin only when no prompt argument is given.
//! - `--input-format stream-json` is refused; only `text` is supported.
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
//! - `--model` is sent as is: Claude Code aliases such as `sonnet` are not expanded. Its name
//!   picks the provider (`gpt-`, `codex-`, `chatgpt-` and `o3`-style names go to OpenAI,
//!   `gemini-` to Google, `endpoint/model` to the OpenAI-compatible endpoint of that name, the
//!   rest to Anthropic) unless `--provider` says otherwise, and its family decides the system
//!   prompt layer, the tools (`apply_patch` for GPT, `Edit` and `Write` for the others, the six
//!   core tools only for a small local model) and the default `--effort`; `init` and `result`
//!   keep the same shape. `--oss` and `--local-provider` send the model to Ollama or LM Studio.
//! - Error results use `error_during_execution`, `terminal_reason: "error"` and an HTTP-like
//!   `api_error_status` per error kind; Claude Code's exact values for them are not recorded.

mod output;
mod permissions;
mod subagents;

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tmrw_context::Family;
use tmrw_core::{AgentConfig, Command, Core, Event, MAX_TURNS, ResumedHistory, SessionId};
use tmrw_mcp::{Manager, Settings, Status};
use tmrw_provider::{ContentBlock, Message, Provider, StopReason, Usage};
use tmrw_store::{Journal, Writer};
use tmrw_tools::Shells;

use crate::cli::{Cli, InputFormat, OutputFormat, PermissionMode};
use output::Outcome;
use permissions::{DENIED_PREFIX, Permissions};

const DEFAULT_SYSTEM: &str = "You are Tomorrow Code, a coding agent running in a terminal. \
Use the tools to read and search the code and to run commands, then answer concisely.";

pub struct Env {
    pub cwd: PathBuf,
    pub journal: PathBuf,
    /// The prompt piped on stdin, when the prompt is not an argument.
    pub stdin: Option<String>,
    /// The environment variables: `${VAR}` in MCP configs, `MCP_TIMEOUT`, `HOME`.
    pub vars: HashMap<String, String>,
    /// The account the run starts on, when the provider uses named accounts (ADR 0016).
    pub account: Option<String>,
    /// The model is served by a local server of the user's own, named in `tmrw.jsonc` or a
    /// preset: it gets the profile of a small local model.
    pub local: bool,
}

/// Runs one prompt and returns the exit code: 0 on success, 1 on any error, as `claude -p`.
pub async fn run(
    cli: &Cli,
    env: Env,
    provider: Arc<dyn Provider>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let mut mcp = None;
    let mut shells = None;
    // A write failure means nobody reads the output (closed pipe): stop with the error code.
    let code = run_inner(cli, env, provider, out, err, &mut mcp, &mut shells)
        .await
        .unwrap_or(1);
    // `claude -p` waits for its background commands; tmrw ends them with the session.
    if let Some(shells) = shells {
        shells.kill_all();
    }
    if let Some(manager) = mcp {
        manager.shutdown().await;
    }
    code
}

async fn run_inner(
    cli: &Cli,
    env: Env,
    provider: Arc<dyn Provider>,
    out: &mut impl Write,
    err: &mut impl Write,
    mcp: &mut Option<Manager>,
    shells: &mut Option<Arc<Shells>>,
) -> io::Result<i32> {
    let started = Instant::now();
    let cwd = env.cwd.to_string_lossy().into_owned();
    let prompt = match check_args(cli, &env) {
        Ok(prompt) => prompt,
        Err(message) => return fail(err, &message),
    };
    let journal = match Journal::open(&env.journal) {
        Ok(journal) => journal,
        Err(error) => return fail(err, &format!("cannot open the journal: {error}")),
    };
    let (session_id, history) = match resolve_session(cli, &journal, &cwd) {
        Ok(session) => session,
        Err(message) => return fail(err, &message),
    };
    if let Err(error) = journal.open_session_as(&session_id, &cwd, env.account.as_deref()) {
        return fail(err, &format!("cannot write the journal: {error}"));
    }
    drop(journal);
    // The sessions write through it from here on, the subagents included.
    let writer = match Writer::start(&env.journal) {
        Ok(writer) => writer,
        Err(error) => return fail(err, &format!("cannot open the journal: {error}")),
    };

    let model = cli.model_name();
    let mode = if cli.dangerously_skip_permissions {
        PermissionMode::BypassPermissions
    } else {
        cli.permission_mode
    };
    let permissions = Permissions::new(mode, &cli.allowed_tools, &cli.disallowed_tools, &env.cwd);
    let bash = match permissions.bash(env.cwd.clone(), err) {
        Ok(bash) => bash,
        Err(message) => return fail(err, &message),
    };
    // Read from the run's variables, not the process's, so that a test has its own skills.
    let config_dir = env
        .vars
        .get("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env.vars
                .get("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| PathBuf::from(home).join(".claude"))
        });
    let mut settings = Settings::new(env.cwd.clone(), env.vars);
    settings.config = cli.mcp_config.clone();
    settings.strict = cli.strict_mcp_config;
    let manager = match Manager::start(settings).await {
        Ok(manager) => mcp.insert(manager),
        Err(message) => return fail(err, &message),
    };
    for warning in &manager.warnings {
        writeln!(err, "Warning: {warning}")?;
    }
    for (name, _, status) in manager.servers() {
        if let Status::Failed(why) = status {
            writeln!(err, "Warning: MCP server {name} failed to connect: {why}")?;
        }
    }
    // `--provider` decides the family of a model whose name does not say; a model behind a local
    // endpoint of the user's is a small local model, whatever the endpoint is called.
    let profile = match (cli.provider, env.local) {
        (Some(provider), _) => tmrw_context::profile_of(Family::served_by(provider.name())),
        (None, true) => tmrw_context::Profile {
            fetch_model: None,
            ..tmrw_context::profile_of(Family::Local)
        },
        (None, false) => tmrw_context::profile(&model),
    };
    let (tools, started_shells) = subagents::registry(
        &env.cwd,
        config_dir.as_deref(),
        Some(Arc::new(writer.clone())),
        subagents::Target {
            provider: provider.clone(),
            model: model.clone(),
            profile,
            effort: cli.effort,
        },
        &permissions,
        bash,
        manager.tools(),
    );
    *shells = Some(started_shells);
    let system = manager.note().map_or_else(
        || system_prompt(cli, &cwd, profile.system_layer),
        |note| {
            format!(
                "{}\n\n{note}",
                system_prompt(cli, &cwd, profile.system_layer)
            )
        },
    );
    let tool_names = tools()
        .specs()
        .into_iter()
        .map(|spec| spec.name)
        .collect::<Vec<_>>();

    let core = Core::new(AgentConfig {
        provider,
        tools,
        model: model.clone(),
        system: system.into(),
        allowed_tools: None,
        effort: cli.effort.or(profile.effort),
        journal: Some(Arc::new(writer.clone())),
        max_turns: cli.max_turns,
    });
    let (commands, mut events) = core.open(SessionId(session_id.clone()), history);
    if commands
        .send(Command::Prompt { text: prompt })
        .await
        .is_err()
    {
        return fail(err, "the agent stopped before the run started");
    }
    // The core stops by itself once this turn ends and no command can follow.
    drop(commands);

    let format = cli.output_format;
    if format == OutputFormat::StreamJson {
        let init = output::init(
            &session_id,
            &cwd,
            tool_names,
            &model,
            mode.name(),
            env.account.as_deref(),
        );
        emit(out, &init)?;
    }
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
                ..
            } => {
                if is_error && content.text().starts_with(DENIED_PREFIX) {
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
        if let Some(error) = writer.take_error() {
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
        permission_denials: denials,
    };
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

/// Validates the options and returns the prompt.
fn check_args(cli: &Cli, env: &Env) -> Result<String, String> {
    if cli.input_format == InputFormat::StreamJson {
        return Err("--input-format=stream-json is not supported by tmrw yet".into());
    }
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
    cli.prompt
        .clone()
        .or_else(|| env.stdin.clone())
        .filter(|prompt| !prompt.trim().is_empty())
        .ok_or_else(|| {
            "Input must be provided either through stdin or as a prompt argument when using --print"
                .into()
        })
}

/// The session id and the history to start from. Resuming keeps the session id, as Claude Code.
fn resolve_session(
    cli: &Cli,
    journal: &Journal,
    cwd: &str,
) -> Result<(String, ResumedHistory), String> {
    let store_error = |error: tmrw_store::Error| format!("cannot read the journal: {error}");
    let id = if let Some(id) = &cli.resume {
        if !journal.has_session(id).map_err(store_error)? {
            return Err(format!("No conversation found with session ID: {id}"));
        }
        id.clone()
    } else if cli.continue_session {
        journal
            .latest_session(cwd)
            .map_err(store_error)?
            .ok_or("No conversation found to continue")?
    } else {
        let id = cli.session_id.clone().unwrap_or_else(uuid);
        if journal.has_session(&id).map_err(store_error)? {
            return Err(format!("Session ID {id} is already in use."));
        }
        return Ok((id, ResumedHistory::default()));
    };
    let rows = journal.messages(&id).map_err(store_error)?;
    let history = ResumedHistory::parse(&SessionId(id.clone()), rows)
        .map_err(|error| format!("cannot read the journal: {error}"))?;
    Ok((id, history))
}

/// `layer` is the family's addition to the default prompt: a `--system-prompt` replaces both.
fn system_prompt(cli: &Cli, cwd: &str, layer: &str) -> String {
    let base = cli.system_prompt.clone().unwrap_or_else(|| {
        let layer = if layer.is_empty() {
            String::new()
        } else {
            format!("\n\n{layer}")
        };
        format!("{DEFAULT_SYSTEM}{layer}\n\nWorking directory: {cwd}")
    });
    match &cli.append_system_prompt {
        Some(extra) => format!("{base}\n\n{extra}"),
        None => base,
    }
}

/// What the run cost so far, summed over its model calls.
#[derive(Default)]
struct Stats {
    calls: u32,
    api_ms: u128,
    usage: Usage,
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

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.char_indices().all(|(at, ch)| match at {
            8 | 13 | 18 | 23 => ch == '-',
            _ => ch.is_ascii_hexdigit(),
        })
}

/// A random version 4 UUID, for session ids and the `uuid` of each output line.
pub(crate) fn uuid() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system provides randomness");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.map(|byte| format!("{byte:02x}")).concat();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

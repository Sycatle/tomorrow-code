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
//!   `permission_denials`, and the run still exits 0. `--permission-prompt-tool mcp__srv__tool`
//!   puts such a call to that MCP tool instead, with Claude Code's contract (`{tool_name, input,
//!   tool_use_id}` in, an `allow` with `updatedInput` or a `deny` with `message` out); a tool no
//!   server has is refused before the prompt goes, where `claude -p` fails at the first question.
//!   `--permission-prompt-tool stdio` (with `--input-format stream-json`) puts it to the SDK
//!   client: a `control_request` `can_use_tool` on stdout, with `permission_suggestions`, answered
//!   by a `control_response` on stdin whose `updatedInput` is checked again and whose
//!   `updatedPermissions` apply as a `PermissionRequest` hook's do.
//!   A call that would leave the sandbox is never put to it. Reads inside the working directory need no
//!   rule; `acceptEdits` also allows file edits there but never Bash; `bypassPermissions` allows
//!   everything no deny or ask rule names. `claude -p` approves some filesystem commands
//!   (`touch`, `mkdir`, ...) in `acceptEdits` and a read-only command set in every mode: not here.
//! - Bash `run_in_background` writes the output to a file the model reads with `Read` and stops
//!   with `TaskStop` (Claude Code 2.1.326 has no `BashOutput` or `KillShell`). `claude -p` waits
//!   for such commands; tmrw kills the ones left when the run ends. There is no completion notice.
//! - `WebSearch` is the API's server tool, sent only when the policy allows it (default mode asks,
//!   so headless needs `--allowedTools WebSearch` or `bypassPermissions`). `Skill` is sent only
//!   when the `skills` or `commands` of `.tmrw`, `.agents` or `.claude` (the project's, then the
//!   user's) hold one the model may invoke; `.tmrw` wins over `.agents`, which wins over
//!   `.claude`, and a skill over a command of its name. Its listing follows Claude Code's
//!   description of the tool, where Claude Code sends it in a reminder, and the instructions come
//!   in a second block of the `tool_result`, where Claude Code sends them after it. A prompt
//!   `/name args` loads the skill or command as Claude Code does, framed in one text block (two
//!   in Claude Code); `model`, `effort`, `context: fork`, `agent` and `paths` are not supported,
//!   and `allowed-tools` grants its rules only to the `!` commands of the body.
//! - `AGENTS.md` and `CLAUDE.md` (the first one first, once if one imports or links to the other,
//!   ADR 0019) are read once at the start (`tmrw_context::Instructions`: the managed policy file,
//!   the user's, then each directory from the git root to the working directory with its
//!   `.claude/rules` and `CLAUDE.local.md`, `@imports` followed, `claudeMdExcludes` left out, and
//!   the auto memory index `MEMORY.md` with what the model is told of its folder) and sent as
//!   Claude Code does, in a `<system-reminder>` block at the head of the first user message (ADR 0015),
//!   so that the system prompt does not depend on the project. It is written to the journal once,
//!   as a message of its own, which a resume reads back unchanged; the Anthropic adapter puts a 1 h
//!   cache breakpoint on it. Subagents get it too. The `# currentDate` part is not sent.
//! - The prompt is read from stdin only when no prompt argument is given.
//! - `--input-format stream-json` reads stdin as `user` messages, one JSON line each (a text, or
//!   `text` and base64 `image` blocks, at most 5 MB each: the way to send images). Each message
//!   is a turn; the next line is read once the previous turn has ended, so a client may wait for
//!   a `result` before it writes. The first turn that fails ends the run. `--output-format
//!   stream-json` prints the `result` of every turn, the other formats the one of the last turn
//!   (or of the failed one). Another type of line or another block ends the run in error (before
//!   the model is called when it is the first line). `--replay-user-messages` prints each message
//!   back as it is read, with its `timestamp`. A message sent with a `uuid` is followed by
//!   `command_lifecycle` lines (`queued`, `started`, then `completed` or `cancelled`).
//! - An SDK client drives a `stream-json` run with `control_request` lines, read while a turn
//!   runs as between two: `initialize`, `interrupt`, `end_session`, `set_permission_mode` (told by
//!   a `system/status` line with `permissionMode`), `set_model` (from the next turn on),
//!   `set_max_thinking_tokens` (the nearest effort: tmrw sets no budget), `stop_task` and
//!   `cancel_async_message` (a message read during a turn waits for the next one),
//!   `mcp_status`, `mcp_reconnect`, `mcp_toggle`, `get_settings`, `reload_plugins` and `get_context_usage` (the
//!   core's measure by category), `apply_flag_settings` (laid over the flag level, `model` from the
//!   next turn) and `seed_read_state` (accepted, nothing to seed). `rewind_files` (the files back as before a
//!   message sent with its `uuid`, with `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`). `mcp_set_servers`
//!   replaces the servers the client manages (answered at once, `mcp_status` tells how they
//!   connect). The servers the client hosts (`sdkMcpServers` of `initialize`, or `{"type":"sdk"}`)
//!   speak `mcp_message` both ways on the same channel. Any other subtype is refused with Claude
//!   Code's error. The `hooks` of `initialize` (events, matchers, `hookCallbackIds`)
//!   run as hooks of the session: each firing is a `hook_callback` request to the host, whose
//!   answer is read as the output of a command hook. `initialize` also takes `jsonSchema`,
//!   `systemPrompt`, `appendSystemPrompt` and `agents` (an object), over the command line.
//! - `stream-json` says the run is alive: a `tool_progress` line (`heartbeat: true`) every 30 s for
//!   each call that runs without output, a `keep_alive` line when nothing was printed for as long.
//!   A run left open after its last turn says on a terminal's stderr that it waits for stdin.
//! - `stream-json` prints a `system/status` line as each request goes (`requesting`) and when a
//!   compaction ends (`compact_result`, `compact_error`), and a `rate_limit_event` from the
//!   `anthropic-ratelimit-unified-*` headers of each response that has them.
//! - Each `assistant` line follows its block once it is complete, with the usage announced at the
//!   start of the message, when the provider marks where blocks end (Anthropic); with the others
//!   the lines of a message follow its end, with its final usage.
//! - `--include-partial-messages` rebuilds the API's stream events from the core's events: the
//!   text and thinking blocks come as they stream, a thinking block ends with its
//!   `signature_delta`, a tool call comes whole (one `input_json_delta`). `message_start` carries
//!   the usage announced at the start (zero for a provider that announces none). A provider that
//!   does not mark where blocks end gives the blocks no delta streamed at the end of the message,
//!   and two texts with only a server tool between them stay one block.
//! - `--json-schema` (inline, or a file; `--output-schema` in alias) adds the `StructuredOutput`
//!   tool to the main conversation: a call that matches the schema ends the turn, and `result`
//!   holds its JSON with its keys sorted (Claude Code keeps the model's order). A turn that ends
//!   without it is reminded once, as a user message; one that still does not call it succeeds
//!   with its text. Five failed calls end in `error_max_structured_output_retries`.
//! - `--max-budget-usd` counts the calls of the conversation and of its subagents, each at the
//!   list prices of its model, and stops the turn after the call that reaches it, in
//!   `error_max_budget_usd`. A model without a known price counts for nothing, with a warning.
//!   A background subagent's calls count in the turn that launched it, which waits for it.
//!   The `usage` and `modelUsage` of the result count the subagents' calls too, `modelUsage`
//!   model by model; `num_turns` counts only the conversation's.
//! - Limits (`error_max_turns`, `error_max_budget_usd`, `error_max_structured_output_retries`)
//!   exit 1 like every other error, as `claude -p` does; in text, their line goes to stdout with no
//!   newline, as Claude Code prints it.
//! - `total_cost_usd` and `costUSD` are list prices (0 for a model without one); `apiKeySource`
//!   is `none`; `agents` is empty; `usage` holds the four token counters only; the `user` lines
//!   of tool results carry their `timestamp` but no `tool_use_result` or `tool_result_meta`;
//!   `thinking_tokens` lines are never emitted.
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

mod control;
mod host;
mod input;
mod limits;
mod output;
mod partial;
mod pulse;
mod turn;

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tmrw_core::{Command, Event};
use tmrw_provider::{ContentBlock, Provider, Usage};
use tmrw_tools::Expansion;
use tmrw_tui::Switch;
use tokio::sync::mpsc;

use crate::cli::{Cli, InputFormat, OutputFormat};
use crate::options::RunOptions;
use crate::session::{
    Audience, Connection, Ending, Harness, PromptTool, STDIO, SessionInfo, SessionPlan, Started,
    Startup,
};
use control::Control;
use host::Host;
use input::{Incoming, Prompts, Request};
use limits::Budget;
use output::{Outcome, Subtype};
use partial::{Kind, Partial, Reply};
use pulse::Pulse;
use turn::Turn;

pub use crate::session::Env;
pub use control::{Asking, HostHooks};
pub use input::Stdin;

/// [`run`] with the options of a parsed command line; options that do not hold are an error.
pub async fn run_cli(
    cli: Cli,
    env: Env,
    provider: Arc<dyn Provider>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    match RunOptions::from_cli(cli) {
        // Boxed: the run future outgrows a 2 MiB test thread stack in debug builds.
        Ok(options) => Box::pin(run(&options, env, provider, out, err)).await,
        Err(message) => fail(err, &message).unwrap_or(1),
    }
}

/// Runs the prompts and returns the exit code: 0 on success, 1 on any error, as `claude -p`.
pub async fn run(
    options: &RunOptions,
    mut env: Env,
    provider: Arc<dyn Provider>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let started = Instant::now();
    let mut opened = options.clone();
    let options = &mut opened;
    // An SDK client (`stream-json` in, or `--permission-prompt-tool stdio`) answers on stdin the
    // questions, the hook calls and the messages of the MCP servers it hosts.
    let mut control = (options.permission_prompt_tool() == Some(STDIO)
        || options.input_format() == InputFormat::StreamJson)
        .then(Control::new);
    let asking = control.as_ref().map(Control::asking);
    let mut initialized = None;
    // An `initialize` read before the session opens tells the style its settings choose.
    let style = (options.input_format() == InputFormat::StreamJson)
        .then(|| crate::session::StyleChoice::early(&env.cwd, &env.vars, options.layers()));
    let (mut first, prompts) = match Prompts::open(
        &mut *options,
        env.stdin.take(),
        asking.clone(),
        style,
        &mut initialized,
        out,
    )
    .await
    {
        Ok(opened) => opened,
        Err(message) => return fail(err, &message).unwrap_or(1),
    };
    if let (Some(initialize), Some(asking)) = (&initialized, &asking) {
        let hooks = &initialize["hooks"];
        if hooks.as_object().is_some_and(|events| !events.is_empty()) {
            env.host = Some(HostHooks {
                hooks: hooks.clone(),
                caller: Arc::new(asking.clone()),
            });
        }
        let names: Vec<String> = initialize["sdkMcpServers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect();
        env.sdk_mcp = Some(tmrw_mcp::SdkServers {
            host: Arc::new(asking.clone()),
            names,
        });
    }
    if let Err(message) = attach_images(options, &mut first.input) {
        return fail(err, &message).unwrap_or(1);
    }
    let plan = match SessionPlan::resolve(options, &env) {
        Ok(plan) => plan,
        Err(message) => return fail(err, &message).unwrap_or(1),
    };
    // `CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME` keeps a deferred call from running on a resume;
    // `CLAUDE_CODE_DROP_UNAVAILABLE_DEFERRED_TOOL` drops one whose tool is gone.
    let switch = |name: &str| {
        env.vars
            .get(name)
            .is_some_and(|value| crate::session::truthy(value))
    };
    let deferred_resume = DeferredResume {
        disabled: switch("CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME"),
        drop_unavailable: switch("CLAUDE_CODE_DROP_UNAVAILABLE_DEFERRED_TOOL"),
    };
    // `-p` runs what the folder brings, as `claude -p` does, and says what was never approved.
    env.trust = crate::trust::Folder::new(&env.cwd, &env.vars).headless();
    // `claude -p` waits for the MCP servers it starts with: the run begins when they have answered.
    let session = Harness::start(
        options,
        env,
        plan,
        provider,
        Audience::Headless,
        Startup::Settled,
    );
    // The servers the SDK client hosts answer the start through it: its requests go out meanwhile.
    let session = {
        let mut session = std::pin::pin!(session);
        loop {
            tokio::select! {
                started = &mut session => break started,
                line = control::next_request(&mut control) => {
                    if emit(out, &line).is_err() {
                        return 1;
                    }
                }
            }
        }
    };
    let session = match session {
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
        mut warnings,
        progress,
    } = session;
    if let Some(initial) = &info.initial_prompt {
        first.input.prepend(initial);
    }
    if let Some(asking) = asking
        && options.permission_prompts() == crate::cli::PermissionPrompts::Host
    {
        harness.permissions().delegate(PromptTool::stdio(asking));
    }
    let turns = Turns::new(options, &info);
    if let Some(budget) = &turns.budget
        && !budget.priced()
    {
        warnings.push(format!(
            "--max-budget-usd: tmrw knows no price for {}, whose calls do not count in the budget",
            info.model
        ));
    }
    let problems = progress.borrow().problems();
    // A write failure means nobody reads the output (closed pipe): stop with the error code.
    let warned = show_warnings(err, &warnings).and_then(|()| show_warnings(err, &problems));
    let code = match warned {
        Ok(()) => {
            let job = Job {
                first,
                prompts,
                started,
                turns,
                control: control.take(),
                deferred_resume,
            };
            // Ctrl-C ends the run through the same way out: `SessionEnd` hooks, MCP servers.
            tokio::select! {
                code = drive_all(options, &harness, &info, connection, job, out, err) => code.unwrap_or(1),
                _ = tokio::signal::ctrl_c() => 130,
            }
        }
        Err(_) => 1,
    };
    // `claude -p` waits for its background commands; tmrw ends them with the session.
    harness.shutdown(Ending::Other).await;
    code
}

/// What the run is for: the prompts, one turn each, when the clock of the result started, and
/// how the turns are printed and limited.
struct Job {
    first: Request,
    prompts: Prompts,
    started: Instant,
    turns: Turns,
    /// The questions of `--permission-prompt-tool stdio`, written as they come.
    control: Option<Control>,
    deferred_resume: DeferredResume,
}

/// What a resumed session does with the call a `PreToolUse` hook deferred.
#[derive(Clone, Copy)]
struct DeferredResume {
    disabled: bool,
    drop_unavailable: bool,
}

fn show_warnings(err: &mut impl Write, warnings: &[String]) -> io::Result<()> {
    warnings
        .iter()
        .try_for_each(|warning| writeln!(err, "Warning: {warning}"))
}

/// Runs the job; with `--output-format json --verbose`, as Claude Code, prints every message of
/// the run, as `stream-json` gives them, in one JSON array instead of the result alone.
async fn drive_all(
    options: &RunOptions,
    harness: &Harness,
    info: &SessionInfo,
    connection: Connection,
    mut job: Job,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    if job.turns.format != OutputFormat::Json || !options.verbose() {
        return drive(options, harness, info, connection, job, out, err).await;
    }
    job.turns.format = OutputFormat::StreamJson;
    let mut lines = Vec::new();
    let code = drive(options, harness, info, connection, job, &mut lines, err).await?;
    let messages = String::from_utf8_lossy(&lines)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    emit(out, &Value::Array(messages))?;
    Ok(code)
}

async fn drive(
    options: &RunOptions,
    harness: &Harness,
    info: &SessionInfo,
    connection: Connection,
    job: Job,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let Job {
        first,
        prompts,
        mut started,
        mut turns,
        control,
        deferred_resume,
    } = job;
    let Connection { commands, events } = connection;
    let _schedule = crate::schedule_host::ScheduleHost::start(
        harness.schedule(),
        commands.clone(),
        std::path::PathBuf::from(&info.cwd),
        std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".claude")),
    );
    let (events, _) = crate::peers::publish_session(
        tmrw_core::SessionId(info.id.clone()),
        std::path::PathBuf::from(&info.cwd),
        harness.journal().to_owned(),
        info.permission_mode.name(),
        &commands,
        events,
    );
    let mut link = Link {
        reading: prompts.streams(),
        commands,
        events,
        control,
        prompts,
        host: Host::new(harness, info),
        ended: false,
        broken: None,
    };
    if turns.format == OutputFormat::StreamJson {
        let init = output::init(info);
        emit(out, &init)?;
    }
    // The call a hook deferred runs first, and the turn it was in goes on.
    if let Some(call) = info
        .deferred_call
        .as_ref()
        .filter(|_| !deferred_resume.disabled)
    {
        let available = info.tool_names.contains(&call.tool_name);
        let outcome = match available {
            true => {
                let run = Command::RunDeferred {
                    id: call.tool_use_id.clone(),
                    answered: call.answered.clone(),
                };
                if link.commands.send(run).await.is_err() {
                    return fail(err, "the agent stopped before the run started");
                }
                Some(turns.turn(harness, &mut link, started, out, err).await?)
            }
            false if deferred_resume.drop_unavailable => None,
            false => {
                let text = format!(
                    "{} isn't available, so its deferred call didn't run. Reconnect the tool and resume, or resume with a prompt and CLAUDE_CODE_DROP_UNAVAILABLE_DEFERRED_TOOL=1 to drop the call and continue.",
                    call.tool_name
                );
                let mut outcome =
                    Outcome::local(&info.id, &info.model, text, started.elapsed().as_millis());
                outcome.deferred_tool_use = Some(serde_json::json!({
                    "id": call.tool_use_id,
                    "name": call.tool_name,
                    "input": call.tool_input,
                }));
                outcome.deferred_unavailable = true;
                Some(outcome)
            }
        };
        if let Some(outcome) = outcome {
            if turns.format == OutputFormat::StreamJson {
                emit(out, &output::result(&outcome))?;
            }
            // A run that could not go on, or a call deferred again, ends here.
            if outcome.subtype.is_error() || outcome.deferred_tool_use.is_some() {
                drop(link);
                turns.conclude(&outcome, out, err)?;
                return Ok(i32::from(
                    outcome.subtype.is_error() || outcome.deferred_unavailable,
                ));
            }
            started = Instant::now();
        }
    }
    let mut next = Some(first);
    let mut last = None;
    // One turn per prompt, the next one read from stdin once the previous one has ended; the
    // first turn that fails ends the run.
    while let Some(request) = next.take() {
        // `set_model`: the conversation goes on with the model the client chose; else, at a
        // frontier, the Router may move it to another.
        let switch = match link.host.take_model() {
            Some(model) => Some((model.clone(), Switch::Sdk(model))),
            None => harness
                .host()
                .routed()
                .map(|model| (model.clone(), Switch::Routed(model))),
        };
        if let Some((model, switch)) = switch {
            match harness.host().open(switch).await {
                Ok(opened) => {
                    link.commands = opened.commands;
                    link.events = opened.events;
                    turns.model = model;
                }
                Err(message) => writeln!(err, "Warning: set_model {model}: {message}")?,
            }
        }
        // A message the client sent with its `uuid` is followed as a command, as Claude Code does.
        let command = request.line["uuid"].as_str().map(str::to_owned);
        if let Some(uuid) = &command {
            link.host.sent(uuid);
        }
        if let Some(uuid) = &command
            && turns.format == OutputFormat::StreamJson
        {
            emit(out, &output::command_lifecycle(&info.id, uuid, "queued"))?;
        }
        if options.replay_user_messages() {
            emit(out, &output::replay(&info.id, &request.line))?;
        }
        if let Some(uuid) = &command
            && turns.format == OutputFormat::StreamJson
        {
            let mut line = output::command_lifecycle(&info.id, uuid, "started");
            let wakeup = harness.schedule().with(|scheduler| scheduler.wakeup());
            output::wakeup_fields(&mut line, wakeup, &request.input.text);
            emit(out, &line)?;
        }
        if let Some(otel) = &mut turns.otel {
            otel.prompt(&request.input.text);
        }
        let expansion = match options.disable_slash_commands() {
            true => Expansion::Prompt(request.input.text),
            false if request.input.text.trim() == "/recap" => {
                Expansion::Local(recap(&link.commands, &mut link.events).await)
            }
            false => harness.expand(&request.input.text, &info.id).await,
        };
        let opening = match expansion {
            Expansion::Prompt(text) => Some(Command::Prompt {
                text,
                images: request.input.images,
            }),
            Expansion::Local(text) => {
                last = Some(Outcome::local(
                    &info.id,
                    &turns.model,
                    text,
                    started.elapsed().as_millis(),
                ));
                None
            }
            // A skill of `context: fork` runs in its agent, in the core: the report answers.
            Expansion::Fork(skill) => Some(Command::Fork {
                skill,
                queued: false,
            }),
        };
        if let Some(opening) = opening {
            if link.commands.send(opening).await.is_err() {
                return fail(err, "the agent stopped before the run started");
            }
            last = Some(turns.turn(harness, &mut link, started, out, err).await?);
        }
        let Some(outcome) = &last else {
            return Ok(1);
        };
        // `stream-json` gives the result of every turn; the other formats, the one that ends the
        // run.
        if turns.format == OutputFormat::StreamJson {
            if let Some(uuid) = &command {
                let state = match outcome.interrupted {
                    true => "cancelled",
                    false => "completed",
                };
                emit(out, &output::command_lifecycle(&info.id, uuid, state))?;
            }
            emit(out, &output::result(outcome))?;
        }
        if let Some(message) = link.broken.take() {
            return fail(err, &message);
        }
        if outcome.subtype.is_error() || link.ended {
            break;
        }
        started = Instant::now();
        let mut told = false;
        next = loop {
            let incoming = tokio::select! {
                incoming = link.prompts.next() => incoming,
                // A run left open after its last turn says what it waits for, to a person only.
                () = tokio::time::sleep(STDIN_WAIT), if !told && link.reading => {
                    told = true;
                    if io::stderr().is_terminal() {
                        writeln!(err, "{STDIN_WAITING}")?;
                    }
                    continue;
                }
            };
            match incoming {
                Ok(Some(Incoming::Prompt(request))) => break Some(request),
                Ok(Some(Incoming::Control(request))) => {
                    let reply = link
                        .host
                        .answer(&request, false, &link.commands, &mut link.prompts, out)
                        .await?;
                    if reply == host::Reply::End {
                        break None;
                    }
                    // No turn reads the events: the answer to `get_context_usage` is waited for here.
                    while link.host.awaits_context() {
                        match link.events.recv().await {
                            Some(Event::Context { report, .. }) => {
                                link.host.context(&report, &turns.model, out)?;
                            }
                            Some(Event::Rewound { code, .. }) => {
                                link.host.rewound(code.as_ref(), out)?;
                            }
                            Some(_) => {}
                            None => break,
                        }
                    }
                }
                Ok(None) => break None,
                Err(message) => return fail(err, &message),
            }
        };
    }
    // The core stops once its last turn has ended and no command can follow.
    drop(link);
    let Some(outcome) = last else {
        return Ok(1);
    };
    turns.conclude(&outcome, out, err)?;
    Ok(i32::from(outcome.subtype.is_error()))
}

/// How often a turn checks whether it was quiet for a heartbeat's [`pulse::PERIOD`].
const PULSE_CHECK: std::time::Duration = std::time::Duration::from_secs(5);
/// How long a `stream-json` run waits for the next message before it says so on a terminal.
const STDIN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const STDIN_WAITING: &str = "tmrw -p is waiting for the next stream-json message on stdin; close stdin (Ctrl-D) or send end_session to end the run.";

/// What a turn reads and writes besides the output: the channels of the core, the questions of
/// `--permission-prompt-tool stdio`, and what the SDK client sends on stdin meanwhile.
struct Link<'a> {
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    control: Option<Control>,
    prompts: Prompts,
    host: Host<'a>,
    /// Stdin is read while a turn runs: a `stream-json` one that is still open.
    reading: bool,
    /// `end_session` was asked: the run ends with the turn.
    ended: bool,
    /// A line of stdin tmrw cannot take, read while a turn ran: the run ends with the turn.
    broken: Option<String>,
}

impl Link<'_> {
    /// Takes what the SDK client sent while a turn runs: a request is answered, a message waits
    /// for the next turn.
    async fn incoming(
        &mut self,
        incoming: Result<Option<Incoming>, String>,
        out: &mut impl Write,
    ) -> io::Result<()> {
        match incoming {
            Ok(Some(Incoming::Control(request))) => {
                let reply = self
                    .host
                    .answer(&request, true, &self.commands, &mut self.prompts, out)
                    .await?;
                self.ended |= reply == host::Reply::End;
            }
            Ok(Some(Incoming::Prompt(request))) => self.prompts.hold(request),
            Ok(None) => self.reading = false,
            Err(message) => {
                self.reading = false;
                self.broken = Some(message);
            }
        }
        Ok(())
    }
}

/// The turns of a run: how they are printed, and the limits that hold across them.
struct Turns {
    format: OutputFormat,
    /// `-o`: where the last message is written.
    last_message: Option<std::path::PathBuf>,
    session_id: String,
    model: String,
    max_turns: Option<u32>,
    /// The message the model is giving.
    reply: Reply,
    /// `--include-partial-messages`: the events of that message.
    partial: Option<Partial>,
    /// `--max-budget-usd`, spent over the whole run.
    budget: Option<Budget>,
    /// `--json-schema`: each turn must answer through `StructuredOutput`.
    structured: bool,
    /// `CLAUDE_CODE_ENABLE_TELEMETRY=1`: the OpenTelemetry export of the run.
    otel: Option<crate::otel::Otel>,
}

impl Turns {
    fn new(options: &RunOptions, info: &SessionInfo) -> Self {
        Self {
            format: options.output_format(),
            last_message: options.output_last_message().map(Into::into),
            session_id: info.id.clone(),
            model: info.model.clone(),
            max_turns: options.max_turns(),
            reply: Reply::new(),
            partial: options.include_partial_messages().then(Partial::default),
            budget: options
                .max_budget_usd()
                .map(|limit| Budget::new(limit, &info.model)),
            structured: options.json_schema().is_some(),
            otel: crate::otel::Otel::from_env(&info.id, &info.model),
        }
    }

    /// Prints the `stream_event` lines `events` gives of the message being given, with
    /// `--include-partial-messages`.
    fn partial(
        &mut self,
        out: &mut impl Write,
        events: impl FnOnce(&mut Partial, &str, &Reply) -> Vec<Value>,
    ) -> io::Result<()> {
        let Some(partial) = &mut self.partial else {
            return Ok(());
        };
        let events = events(partial, &self.model, &self.reply);
        self.stream_events(self.reply.id(), events, out)
    }

    fn stream_events(
        &self,
        message_id: &str,
        events: Vec<Value>,
        out: &mut impl Write,
    ) -> io::Result<()> {
        for event in events {
            emit(
                out,
                &output::stream_event(&self.session_id, message_id, event),
            )?;
        }
        Ok(())
    }

    /// Prints the `assistant` line of a block of the message `message_id`, with `stream-json`.
    fn assistant(
        &self,
        message_id: &str,
        block: &ContentBlock,
        usage: &Usage,
        out: &mut impl Write,
    ) -> io::Result<()> {
        if self.format != OutputFormat::StreamJson {
            return Ok(());
        }
        let line = output::assistant(&self.session_id, &self.model, message_id, block, usage);
        emit(out, &line)
    }

    /// Prints the hook runs heard since: only `stream-json` hears them.
    fn print_hooks(&self, harness: &Harness, out: &mut impl Write) -> io::Result<()> {
        for line in harness.take_hook_lines() {
            emit(out, &output::hook(&self.session_id, &line))?;
        }
        Ok(())
    }

    /// Reads the events of one turn up to its end, prints what the output format shows of it as
    /// it goes and returns its outcome. A limit that is reached interrupts the turn.
    async fn turn(
        &mut self,
        harness: &Harness,
        link: &mut Link<'_>,
        started: Instant,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> io::Result<Outcome> {
        let stream = self.format == OutputFormat::StreamJson;
        let mut turn = Turn::new(&self.model, self.structured);
        let mut pulse = Pulse::new(&self.session_id);
        let mut ticker =
            tokio::time::interval_at(tokio::time::Instant::now() + PULSE_CHECK, PULSE_CHECK);
        loop {
            let event = tokio::select! {
                event = link.events.recv() => match event {
                    Some(event) => event,
                    None => break,
                },
                _ = ticker.tick(), if stream => {
                    for line in pulse.beat() {
                        emit(out, &line)?;
                    }
                    continue;
                }
                request = control::next_request(&mut link.control) => {
                    emit(out, &request)?;
                    continue;
                }
                incoming = link.prompts.read(), if link.reading => {
                    link.incoming(incoming, out).await?;
                    continue;
                }
            };
            let commands = &link.commands;
            pulse.heard();
            if let Some(otel) = &mut self.otel {
                otel.observe(&event);
            }
            // The hook runs heard before this event come before it.
            self.print_hooks(harness, out)?;
            let mut limit = None;
            match event {
                Event::MessageStart { usage, .. } => {
                    if stream {
                        let requesting =
                            output::status(&self.session_id, Some("requesting"), json!({}));
                        emit(out, &requesting)?;
                    }
                    self.reply.start(usage);
                    self.partial(out, |partial, model, reply| partial.start(model, reply))?;
                }
                Event::TextDelta { text: delta, .. } => {
                    self.partial(out, |partial, model, reply| {
                        partial.delta(model, reply, Kind::Text, &delta)
                    })?;
                    turn.text.push_str(&delta);
                }
                Event::ThinkingDelta { text: delta, .. } => {
                    self.partial(out, |partial, model, reply| {
                        partial.delta(model, reply, Kind::Thinking, &delta)
                    })?;
                }
                // Claude Code prints each block once it is complete, with the usage the provider
                // announced at the start of the message.
                Event::BlockDone { block, .. } => {
                    self.partial(out, |partial, model, reply| {
                        partial.block(model, reply, &block)
                    })?;
                    let usage = self.reply.block_done();
                    self.assistant(self.reply.id(), &block, &usage, out)?;
                }
                // The headless run has no one to ask: the permissions refuse, or put the call to
                // the `--permission-prompt-tool`, before they would.
                Event::PermissionRequest { .. }
                | Event::PermissionWithdrawn { .. }
                | Event::InboundHeld { .. } => {}
                // `-p` parks nothing: it refuses as `claude -p` does.
                Event::DecisionParked { .. } | Event::DecisionSettled { .. } => {}
                // The diff is the screen's; `claude -p` prints none, and the hooks have it.
                Event::BashEditDiff { .. } => {}
                // The live tail of a command is for the screens; the heartbeat hears it.
                Event::ToolProgress { id, .. } => pulse.progressed(&id),
                // The findings of a review go to the result, in `tomorrow.findings`.
                Event::Findings { findings, .. } => turn.findings = Some(findings),
                // `claude -p` has no such event; it queues no prompt either.
                Event::TurnStarted { .. }
                | Event::Queue { .. }
                | Event::Delivered { .. }
                | Event::Checkout { .. }
                | Event::Waiting { .. }
                | Event::Plan { .. }
                | Event::Proof { .. }
                | Event::WorktreeConflict { .. }
                | Event::Stagnation { .. } => {}
                // A headless run keeps no snapshots and asks for none.
                Event::Undone { .. }
                | Event::Diff { .. }
                | Event::Review { .. }
                | Event::TurnSnapshot { .. }
                | Event::BackgroundStopped { .. }
                | Event::AgentTranscript { .. }
                | Event::SubagentActivity { .. }
                | Event::Progress { .. }
                | Event::AgentWritten { .. }
                | Event::WorktreesCleaned { .. }
                | Event::Insights { .. }
                | Event::Title { .. }
                | Event::History { .. }
                | Event::Commands { .. }
                | Event::MissionView { .. }
                | Event::TaskCreated { .. }
                | Event::TaskStarted { .. }
                | Event::TaskFinished { .. }
                | Event::TaskEstimated { .. }
                | Event::TaskParked { .. }
                | Event::Subtask { .. }
                | Event::AsideAnswer { .. }
                | Event::Recap { .. }
                | Event::RemotePrompt { .. } => {}
                // What the `anthropic-ratelimit-unified-*` headers said, as Claude Code prints it.
                Event::Quota { quota, .. } => {
                    if stream {
                        emit(out, &output::rate_limit_event(&self.session_id, &quota))?;
                    }
                }
                Event::CacheTurn { turn: cached, .. } => {
                    if stream {
                        emit(out, &output::cache_turn(&self.session_id, &cached))?;
                    }
                }
                Event::Security { event, .. } => {
                    if let tmrw_core::SecurityEvent::Deferred(call) = &event {
                        turn.deferred(call);
                    }
                    if stream && let Some(line) = output::security(&self.session_id, &event) {
                        emit(out, &line)?;
                    }
                }
                // The answer to the `get_context_usage` of an SDK client.
                Event::Context { report, .. } => link.host.context(&report, &self.model, out)?,
                Event::Rewound { code, .. } => link.host.rewound(code.as_ref(), out)?,
                // The decisions are in the journal; a run has no one to tell, and no command that
                // changes the settings.
                Event::FastModeChanged { .. }
                | Event::ContextDecision { .. }
                | Event::ExecutorTurn { .. }
                | Event::ContextChanged { .. } => {}
                // A run is not interactive: it relays nothing, and has no `/full`.
                Event::Chapter { .. } | Event::ChapterAbandoned { .. } => {}
                // What the model said before the result is not the answer.
                Event::BackgroundResult { .. } => turn.text.clear(),
                Event::AssistantMessage {
                    message,
                    usage,
                    stop_reason,
                    api_ms,
                    ..
                } => {
                    turn.called(&message, usage, api_ms, &self.model);
                    // The blocks no `BlockDone` gave come with the end of the message.
                    let (ended, rest) = self.reply.finish(&message);
                    if let Some(partial) = &mut self.partial {
                        let events =
                            partial.finish(&self.model, &ended, rest, &usage, &stop_reason);
                        self.stream_events(ended.id(), events, out)?;
                    }
                    for block in rest {
                        self.assistant(ended.id(), block, &usage, out)?;
                    }
                    turn.stats.stop_reason = Some(stop_reason);
                }
                // The summary request is billed like any call.
                Event::Compacted { usage, .. } => {
                    if stream {
                        let done = json!({ "compact_result": "success" });
                        emit(out, &output::status(&self.session_id, None, done))?;
                    }
                    turn.billed(usage, &self.model);
                }
                // The calls of subagents count in the result and in the budget, at the prices of
                // their own model. Those of a background subagent count in the turn that launched
                // it: a headless turn waits for its subagents, which tell their calls before they
                // end, so before its `TurnEnd`.
                Event::SubagentUsage { model, usage, .. } => turn.billed(usage, &model),
                // The budget reads what the core counted of the whole tree, after the call that
                // reaches it.
                Event::Cost { cost, .. } => {
                    if self
                        .budget
                        .as_ref()
                        .is_some_and(|budget| budget.reached(&cost))
                    {
                        limit = Some(Subtype::ErrorMaxBudgetUsd);
                    }
                }
                Event::CompactionFailed { message, .. } => {
                    if stream {
                        let failed =
                            json!({ "compact_result": "failed", "compact_error": message });
                        emit(out, &output::status(&self.session_id, None, failed))?;
                    }
                    writeln!(
                        err,
                        "Warning: the conversation could not be compacted, going on with it as it is: {message}"
                    )?;
                }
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
                    pulse.started(&id, &name);
                    turn.tool_calls.insert(id, (name, input));
                    // Text before a tool call is commentary, not the answer.
                    turn.text.clear();
                }
                Event::ToolResult {
                    id,
                    content,
                    is_error,
                    refusal,
                    ..
                } => {
                    pulse.ended(&id);
                    if turn.tool_result(&id, &content, is_error, refusal) {
                        limit = Some(Subtype::ErrorMaxStructuredOutputRetries);
                    }
                    if stream {
                        emit(
                            out,
                            &output::user(&self.session_id, &id, &content, is_error),
                        )?;
                    }
                }
                Event::TurnEnd { .. } => {
                    // A turn that ended without its structured output is asked for it once, as
                    // Claude Code does; the answer continues the same turn.
                    let reminder = Command::Prompt {
                        text: limits::REMINDER.into(),
                        images: Vec::new(),
                    };
                    if turn.remind() && commands.send(reminder).await.is_ok() {
                        turn.text.clear();
                    } else {
                        turn.finished = true;
                    }
                }
                // Like `claude -p`: the turn ends with success, the hook's text as its result.
                Event::PromptStopped { message, stop, .. } => {
                    if stream {
                        emit(
                            out,
                            &output::informational(&self.session_id, &message, Some(&stop)),
                        )?;
                    }
                    turn.stats.answer = Some(message);
                    turn.finished = true;
                }
                // Like `claude -p`: the report of the skill's agent is the result, the model not
                // asked.
                Event::SkillForked { report, .. } => {
                    turn.stats.answer = Some(report);
                    turn.finished = true;
                }
                Event::HookWarning { message, .. } => match stream {
                    true => emit(
                        out,
                        &output::informational(&self.session_id, &message, None),
                    )?,
                    false => writeln!(err, "Warning: {message}")?,
                },
                Event::Error { kind, message, .. } => turn.fail(Some(kind), message),
                Event::Interrupted { .. } => {
                    turn.interrupted = true;
                    turn.fail(None, "the run was interrupted".into());
                }
            }
            if let Some(error) = harness.journal_error() {
                writeln!(err, "Warning: the journal stopped recording: {error}")?;
            }
            // The first limit reached stops the turn: the model is not called again.
            if let Some(limit) = limit
                && turn.stop(limit)
            {
                let _ = commands.send(Command::Interrupt).await;
            }
            if turn.finished {
                break;
            }
        }
        self.print_hooks(harness, out)?;
        Ok(turn.outcome(self, started))
    }

    /// Prints what the text and json formats show once the run is over: the outcome of its last
    /// turn. In text, like `claude -p`: the answer, or the error, which is on stdout when a limit
    /// stopped the run.
    fn conclude(
        &self,
        outcome: &Outcome,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> io::Result<()> {
        if let Some(path) = &self.last_message {
            let text = outcome.result.as_deref().unwrap_or_default();
            if let Err(error) = std::fs::write(path, text) {
                writeln!(err, "Warning: cannot write {}: {error}", path.display())?;
            }
        }
        match self.format {
            OutputFormat::StreamJson => Ok(()),
            OutputFormat::Codex => output::codex_events(outcome)
                .iter()
                .try_for_each(|event| emit(out, event)),
            OutputFormat::Json => emit(out, &output::result(outcome)),
            OutputFormat::Text => {
                if let Some(result) = &outcome.result {
                    writeln!(out, "{result}")?;
                }
                let error = outcome.errors.first().map(String::as_str);
                let limit = match outcome.subtype {
                    Subtype::ErrorMaxTurns => self
                        .max_turns
                        .map(|max| format!("Error: Reached max turns ({max})")),
                    Subtype::ErrorMaxBudgetUsd => self.budget.as_ref().map(Budget::text),
                    Subtype::ErrorMaxStructuredOutputRetries => {
                        error.map(|error| format!("Error: {error}"))
                    }
                    Subtype::Success | Subtype::ErrorDuringExecution => None,
                };
                match (limit, error) {
                    // Claude Code ends this line with no newline.
                    (Some(limit), _) => write!(out, "{limit}")?,
                    (None, Some(error)) => writeln!(err, "Error: {error}")?,
                    (None, None) => {}
                }
                out.flush()
            }
        }
    }
}

/// Adds the files of `-i` to the first prompt.
fn attach_images(options: &RunOptions, input: &mut input::Input) -> Result<(), String> {
    for path in options.images() {
        let media_type = match path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            _ => return Err(format!("{}: unsupported image type", path.display())),
        };
        let bytes = std::fs::read(path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let image = tmrw_provider::ImageSource::base64(media_type, &bytes);
        image
            .check()
            .map_err(|reason| format!("{}: {reason}", path.display()))?;
        input.images.push(image);
    }
    Ok(())
}

fn emit(out: &mut impl Write, value: &Value) -> io::Result<()> {
    writeln!(out, "{value}")?;
    out.flush()
}

fn fail(err: &mut impl Write, message: &str) -> io::Result<i32> {
    writeln!(err, "Error: {message}")?;
    Ok(1)
}

/// `/recap` in `-p`: the one-line recap of the session, as Claude Code 2.1.330 prints it.
async fn recap(
    commands: &tokio::sync::mpsc::Sender<Command>,
    events: &mut tokio::sync::mpsc::Receiver<Event>,
) -> String {
    const NONE: &str = "No recap: the conversation is empty, or the model gave none.";
    if commands.send(Command::Recap { away: false }).await.is_err() {
        return NONE.to_owned();
    }
    while let Some(event) = events.recv().await {
        if let Event::Recap { recap, .. } = event {
            return recap.unwrap_or_else(|| NONE.to_owned());
        }
    }
    NONE.to_owned()
}

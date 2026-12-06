use clap::{ArgAction, Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use std::io::Write;
use std::path::PathBuf;
use tmrw_provider::{ClaudeModel, Effort};

/// The options of `claude -p` that tmrw honors, with Claude Code's names (ADR 0005), and the
/// Codex ones that have a meaning here (`exec`, `resume`, `-a`, `--sandbox`).
#[derive(Debug, Default, Parser)]
#[command(
    name = "tmrw",
    version = concat!(
        env!("TMRW_VERSION"),
        " (commit ",
        env!("TMRW_COMMIT"),
        ", built ",
        env!("TMRW_BUILD_DATE"),
        ")"
    ),
    about = "Tomorrow Code",
    disable_version_flag = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Output the version number
    #[arg(short = 'v', long, action = ArgAction::Version)]
    #[allow(dead_code)]
    version: Option<bool>,

    /// Run without the background daemon
    #[arg(long, global = true)]
    pub no_daemon: bool,

    /// Print the response and exit, as `claude -p`
    #[arg(short, long)]
    pub print: bool,

    /// How agent-team teammates show: `auto`, `tmux` (one pane each) or `in-process`
    #[arg(long, value_enum, value_name = "MODE")]
    pub teammate_mode: Option<crate::teammate_panes::TeammateMode>,

    /// Your prompt; read from stdin when absent
    pub prompt: Option<String>,

    #[arg(long, value_enum, default_value_t)]
    pub output_format: OutputFormat,

    #[arg(long, value_enum, default_value_t)]
    pub input_format: InputFormat,

    /// Print each `user` message read from stdin back on stdout, as an acknowledgment (needs
    /// `--input-format stream-json` and `--output-format stream-json`)
    #[arg(long)]
    pub replay_user_messages: bool,

    /// Print the chunks of each message as they arrive, as `stream_event` lines (needs
    /// `--output-format stream-json`)
    #[arg(long)]
    pub include_partial_messages: bool,

    /// Include all hook lifecycle events in the output stream, as `hook_started` and
    /// `hook_response` lines (only works with `--output-format stream-json`)
    #[arg(long)]
    pub include_hook_events: bool,

    /// Image files sent with the prompt, as `codex -i` (5 MB each, refused by a model that does
    /// not read images)
    #[arg(
        short = 'i',
        long,
        value_name = "FILE",
        value_delimiter = ',',
        global = true
    )]
    pub image: Vec<PathBuf>,

    /// `exec`: write the last message of the agent to this file, as `codex exec -o`
    #[arg(short = 'o', long, value_name = "FILE", global = true)]
    pub output_last_message: Option<PathBuf>,

    /// `exec`: whether the output has colors, as `codex exec --color`; tmrw prints none
    #[arg(long, value_enum, default_value_t, global = true)]
    pub color: ColorMode,

    /// A JSON Schema, inline or in a file, that the final answer must match: the model gives it
    /// through the `StructuredOutput` tool and the result carries it in `structured_output`
    #[arg(long, alias = "output-schema", value_name = "SCHEMA")]
    pub json_schema: Option<String>,

    /// Resume a conversation by session ID, or pick it from a list (optionally with a search
    /// term); `-p` needs the ID
    #[arg(
        short,
        long,
        value_name = "SESSION_ID",
        num_args = 0..=1,
        default_missing_value = "",
        conflicts_with = "continue_session"
    )]
    pub resume: Option<String>,

    /// Bring a session back from the host it was teleported to (with `--remote <host>`)
    #[arg(long, value_name = "SESSION_ID")]
    pub teleport: Option<String>,

    /// The host `--teleport` brings the session back from (default: where it went)
    #[arg(long, value_name = "HOST", requires = "teleport")]
    pub remote: Option<String>,

    /// Resume the session linked to a pull request (number or URL), or pick one from a list
    #[arg(
        long,
        value_name = "PR",
        num_args = 0..=1,
        default_missing_value = "",
        conflicts_with_all = ["continue_session", "resume"]
    )]
    pub from_pr: Option<String>,

    /// Continue the most recent conversation of the current directory
    #[arg(short = 'c', long = "continue")]
    pub continue_session: bool,

    /// Use a specific session ID (a UUID) for a new conversation
    #[arg(long, value_name = "UUID")]
    pub session_id: Option<String>,

    /// When resuming (-r or -c), go on in a new session branched from the resumed one, which
    /// stays as it was
    #[arg(long)]
    pub fork_session: bool,

    /// Work on a ticket of the project's backlog (`#87`): the session is linked to it
    #[arg(long, value_name = "REF")]
    pub ticket: Option<String>,

    /// Keep the session out of the journal on disk: it cannot be resumed once tmrw exits
    #[arg(long, alias = "ephemeral")]
    pub no_session_persistence: bool,

    /// Name the session: shown in the /resume picker, and `-r <name>` resumes it
    #[arg(short = 'n', long, value_name = "NAME")]
    pub name: Option<String>,

    /// Start the session in the background, under the daemon, and return at once; `attach`,
    /// `logs` and `stop` drive it. With `--resume <id>` it goes on under the same id
    #[arg(long, alias = "background")]
    pub bg: bool,

    /// The host the session starts on (`local` for this machine), through the daemon; without
    /// `--bg` this terminal attaches to it there. With `--bg` alone, the preferred host of the
    /// project, else the one with the most free places
    #[arg(long, value_name = "HOST", conflicts_with = "print")]
    pub host: Option<String>,

    /// Open the web client in the desktop window instead of the terminal
    #[arg(long, conflicts_with_all = ["bg", "worktree", "tmux", "print"])]
    pub desktop: bool,

    /// Comma or space-separated tools to allow, e.g. "Bash(git log:*) Read"
    #[arg(long = "allowedTools", alias = "allowed-tools", num_args = 1.., value_name = "TOOLS")]
    pub allowed_tools: Vec<String>,

    /// Comma or space-separated tools to deny
    #[arg(long = "disallowedTools", alias = "disallowed-tools", num_args = 1.., value_name = "TOOLS")]
    pub disallowed_tools: Vec<String>,

    /// Built-in tools to make available: "" for none, "default" for all, or names such as
    /// "Bash,Edit,Read"; the others are not shown to the model. MCP tools stay
    #[arg(long, num_args = 1.., value_name = "TOOLS")]
    pub tools: Option<Vec<String>>,

    /// The mode to start in; without it, `permissions.defaultMode` of the settings, else
    /// `default`
    #[arg(long, value_enum)]
    pub permission_mode: Option<PermissionMode>,

    /// Same as `--permission-mode bypassPermissions`. Never lifts the sandbox nor the
    /// `sandbox_escape` permission
    #[arg(
        long,
        visible_aliases = ["dangerously-bypass-approvals-and-sandbox", "yolo"],
        conflicts_with_all = ["ask_for_approval", "sandbox", "enable_auto_mode"]
    )]
    pub dangerously_skip_permissions: bool,

    /// Start in the `auto` mode, as Claude Code's flag of that name; `auto` asks as `default`
    /// does until its classifier exists. Never bypassPermissions
    #[arg(long, conflicts_with = "permission_mode")]
    pub enable_auto_mode: bool,

    /// Offer bypassPermissions in the Shift+Tab cycle without starting in it
    #[arg(long)]
    pub allow_dangerously_skip_permissions: bool,

    /// Codex's approval policy, as a permission mode: `never` is dontAsk, the others default
    #[arg(
        short = 'a',
        long,
        value_enum,
        value_name = "POLICY",
        conflicts_with = "permission_mode"
    )]
    pub ask_for_approval: Option<ApprovalPolicy>,

    /// Codex's sandbox mode, as a permission mode: `read-only` is plan, `workspace-write`
    /// acceptEdits, `danger-full-access` bypassPermissions unless `-a` gives the approvals;
    /// tmrw's sandbox stays
    #[arg(
        short = 's',
        long,
        value_enum,
        value_name = "MODE",
        conflicts_with = "permission_mode"
    )]
    pub sandbox: Option<SandboxMode>,

    /// The model; `gpt-…`, `codex-…` and `o3`-style names go to OpenAI, `gemini-…` to Google,
    /// `endpoint/model` (`ollama/qwen3:8b`, `openrouter/openai/gpt-5`) to the named endpoint of
    /// `tmrw.jsonc`, the others to Anthropic. Claude Code's aliases name the latest model of a line: `sonnet`, `opus`, `haiku`, `fable`,
    /// `best`, `default`
    #[arg(long)]
    pub model: Option<String>,

    /// The model of the advisor tool, a second model the main one may ask for advice (Anthropic
    /// API only). Overrides `advisorModel`; `CLAUDE_CODE_DISABLE_ADVISOR_TOOL` turns it off
    #[arg(long, value_name = "MODEL")]
    pub advisor: Option<String>,

    /// Models to fall back to when the main model is busy or unavailable (comma-separated, in
    /// order), on the same provider. The main model is tried again on each request
    #[arg(long, value_name = "MODELS")]
    pub fallback_model: Option<String>,

    /// The provider serving the model, instead of the one its name implies
    #[arg(long, value_enum)]
    pub provider: Option<LoginProvider>,

    /// Use a local open-weight model: `gpt-oss:20b` on the local provider, unless `--model` is set
    #[arg(long)]
    pub oss: bool,

    /// The local server `--oss` and a bare `--model` name go to
    #[arg(long, value_enum, value_name = "SERVER")]
    pub local_provider: Option<LocalProvider>,

    /// The reasoning effort: low, medium, high, xhigh or max, clamped to what the model accepts;
    /// `ultracode` is max on every turn, as in Claude Code
    #[arg(long, value_parser = effort_or_ultracode)]
    pub effort: Option<Effort>,

    /// The named account to use first (see `tmrw auth list`); the failover order still applies
    #[arg(long, value_name = "NAME")]
    pub account: Option<String>,

    /// Replace the default system prompt
    #[arg(long)]
    pub system_prompt: Option<String>,

    /// Read the system prompt from a file, replacing the default one
    #[arg(long, value_name = "FILE")]
    pub system_prompt_file: Option<PathBuf>,

    /// Add text to the end of the system prompt
    #[arg(long)]
    pub append_system_prompt: Option<String>,

    /// Read text from a file and add it to the end of the system prompt
    #[arg(long, value_name = "FILE")]
    pub append_system_prompt_file: Option<PathBuf>,

    /// Add text to the end of the system prompt of every subagent
    #[arg(long, value_name = "PROMPT")]
    pub append_subagent_system_prompt: Option<String>,

    /// Read text from a file and add it to the end of the system prompt of every subagent
    #[arg(long, value_name = "FILE")]
    pub append_subagent_system_prompt_file: Option<PathBuf>,

    /// Automatic compaction for this session: `auto`, or the number of tokens at which the
    /// context starts to be rewritten
    #[arg(long, value_name = "auto|TOKENS", value_parser = parse_autocompact)]
    pub autocompact: Option<tmrw_context::Autocompact>,

    /// Stop after this many model turns
    #[arg(long, value_name = "N")]
    pub max_turns: Option<u32>,

    /// Stop once the API calls of the run have cost this many dollars, at list prices
    #[arg(long, value_name = "AMOUNT", value_parser = parse_budget, allow_negative_numbers = true)]
    pub max_budget_usd: Option<f64>,

    /// The MCP tool (`mcp__server__tool`) that answers, in `-p`, the calls that would ask
    #[arg(long, value_name = "TOOL")]
    pub permission_prompt_tool: Option<String>,

    /// Who answers the calls that would ask, in `-p`: `host` (the `--permission-prompt-tool`) or
    /// `none` (they are refused)
    #[arg(long, value_enum, value_name = "TARGET", default_value_t)]
    pub permission_prompts: PermissionPrompts,

    /// Override verbose mode setting from config
    #[arg(long)]
    pub verbose: bool,

    /// Enable debug mode with optional category filtering (e.g., "api,hooks" or "!api,!mcp")
    #[arg(short = 'd', long, value_name = "FILTER", num_args = 0..=1, default_missing_value = "")]
    pub debug: Option<String>,

    /// Write debug logs to a specific file path (implicitly enables debug mode)
    #[arg(long, value_name = "PATH")]
    pub debug_file: Option<PathBuf>,

    /// MCP servers to load: JSON files or JSON strings
    #[arg(long, num_args = 1.., value_name = "CONFIGS")]
    pub mcp_config: Vec<String>,

    /// Enable the browser integration (the chrome-devtools MCP server; TMRW_CHROME_BACKEND=playwright,
    /// obscura or wayland picks another)
    #[arg(long, overrides_with = "no_chrome")]
    pub chrome: bool,

    /// Disable the browser integration
    #[arg(long, overrides_with = "chrome")]
    pub no_chrome: bool,

    /// MCP servers whose channel notifications reach the session (`server:<name>` or
    /// `plugin:<name>@<marketplace>`)
    #[arg(long, num_args = 1.., value_name = "SERVERS")]
    pub channels: Vec<String>,

    /// Same as --channels, for channels that are not on an approved list
    #[arg(long, num_args = 1.., value_name = "SERVERS")]
    pub dangerously_load_development_channels: Vec<String>,

    /// Load additional settings from a JSON file or a JSON string, over the settings files
    #[arg(long, value_name = "FILE-OR-JSON")]
    pub settings: Option<String>,

    /// Override a key of tmrw.jsonc for this run (`key=value`, JSON or text; repeatable)
    #[arg(long = "config", value_name = "KEY=VALUE")]
    pub config: Vec<String>,

    /// Refuse a tmrw.jsonc, or a --config, that holds a key tmrw does not know
    #[arg(long)]
    pub strict_config: bool,

    /// Do not read the user's tmrw.jsonc
    #[arg(long)]
    pub ignore_user_config: bool,

    /// Comma-separated list of setting sources to load (user, project, local)
    #[arg(long, value_name = "SOURCES")]
    pub setting_sources: Option<String>,

    /// Draw on the terminal's own screen, so the scrollback keeps what was shown
    #[arg(long)]
    pub no_alt_screen: bool,

    /// Connect to the IDE that has this folder open, at startup
    #[arg(long)]
    pub ide: bool,

    /// Use only the MCP servers of --mcp-config
    #[arg(long)]
    pub strict_mcp_config: bool,

    /// Minimal mode: no hooks, LSP, plugin sync, auto-memory or CLAUDE.md auto-discovery; give
    /// the context explicitly with --system-prompt[-file], --add-dir, --mcp-config, --settings,
    /// --agents and --plugin-dir. Also set by CLAUDE_CODE_SIMPLE=1
    #[arg(long)]
    pub bare: bool,

    /// Start with every customization off: CLAUDE.md, skills, plugins, hooks, MCP servers,
    /// commands and agents, output styles, themes and keybindings
    #[arg(long)]
    pub safe_mode: bool,

    /// Restricted session for evaluations: no Bash, code-running tools nor WebFetch unless
    /// --tools names them, no user, project or local settings files, no plugin language server,
    /// file tools kept in the working directories, bypassPermissions refused
    #[arg(long)]
    pub restricted: bool,

    /// Do not read the `.rules` files of execpolicy (`~/.codex/rules`, `.codex/rules`)
    #[arg(long)]
    pub ignore_rules: bool,

    /// Disable all skills and custom commands
    #[arg(long)]
    pub disable_slash_commands: bool,

    /// Agent for the current session: its prompt, tools and model
    #[arg(long, value_name = "AGENT")]
    pub agent: Option<String>,

    /// JSON object defining custom agents, or with --print the path to a file that holds one
    /// (e.g. '{"reviewer": {"description": "Reviews code", "prompt": "You are a code reviewer"}}')
    #[arg(long, value_name = "JSON-OR-FILE")]
    pub agents: Option<String>,

    /// Load a plugin from a directory or .zip for this session only; a folder of plugins loads
    /// each child (repeatable: --plugin-dir A --plugin-dir B.zip)
    #[arg(long, value_name = "PATH")]
    pub plugin_dir: Vec<PathBuf>,

    /// Fetch a plugin .zip from a URL for this session only (repeatable: --plugin-url A
    /// --plugin-url B)
    #[arg(long, value_name = "URL")]
    pub plugin_url: Vec<String>,

    /// Start the session in this directory, as Codex's `--cd`
    #[arg(short = 'C', long = "cd", value_name = "DIR")]
    pub cd: Option<PathBuf>,

    /// Create a new git worktree for this session (optionally specify a name)
    #[arg(short = 'w', long, value_name = "NAME", num_args = 0..=1, default_missing_value = "")]
    pub worktree: Option<String>,

    /// Create a tmux session for the worktree (requires --worktree)
    #[arg(long, value_name = "MODE", num_args = 0..=1, default_missing_value = "", requires = "worktree")]
    pub tmux: Option<String>,

    /// More directories the model can access, beside the working directory
    #[arg(long, value_name = "DIRECTORIES", num_args = 1..)]
    pub add_dir: Vec<PathBuf>,
}

/// `--autocompact`: `auto` lets the cost model decide; a number of tokens above 0 starts the
/// quality zone there.
fn parse_autocompact(value: &str) -> Result<tmrw_context::Autocompact, String> {
    if value.eq_ignore_ascii_case("auto") {
        return Ok(tmrw_context::Autocompact::On);
    }
    value
        .parse::<u64>()
        .ok()
        .filter(|tokens| *tokens > 0)
        .map(tmrw_context::Autocompact::Quality)
        .ok_or_else(|| {
            "--autocompact must be \"auto\" or a number of tokens greater than 0".to_owned()
        })
}

/// A budget is a number of dollars above 0, as Claude Code requires.
fn parse_budget(value: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|amount| amount.is_finite() && *amount > 0.0)
        .ok_or_else(|| "--max-budget-usd must be a number greater than 0".to_owned())
}

#[derive(Debug, Subcommand)]
pub enum PolicyCommand {
    /// Print as JSON the rules that match a command and the decision they give
    Check {
        /// A `.rules` file to read, repeatable; by default `~/.codex/rules` and `.codex/rules`
        #[arg(long = "rules", short = 'r', value_name = "FILE")]
        rules: Vec<std::path::PathBuf>,
        /// Print the JSON indented
        #[arg(long)]
        pretty: bool,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Sign in with your Claude subscription, or store an API key with --api-key
    Login {
        /// Opt into per-token API billing; the key is read from stdin
        #[arg(long)]
        api_key: bool,
        #[arg(long, value_enum, default_value_t)]
        provider: LoginProvider,
        /// Keep this login as a named account instead of tmrw's single login
        #[arg(long, value_name = "NAME")]
        account: Option<String>,
        /// ChatGPT login without a browser on this machine: type a one-time code on a web page
        #[arg(long)]
        device_auth: bool,
    },
    /// Forget tmrw's own login of a provider
    Logout {
        #[arg(long, value_enum, default_value_t)]
        provider: LoginProvider,
    },
    /// List, inspect, import, order and remove the named accounts
    Auth(AuthArgs),
    /// Run tmrw and `claude -p` on the bench corpus and report cost, cache and perf
    Bench(Box<crate::bench::Args>),
    /// The pane of a teammate under `--teammate-mode tmux`: its transcript, as it grows
    #[command(hide = true)]
    TeammatePane {
        /// The journal the session writes
        #[arg(long)]
        journal: std::path::PathBuf,
        /// The agent ID of the teammate
        agent: String,
    },
    /// Evaluate a skill
    #[command(subcommand)]
    Skill(SkillCommand),
    /// Evaluate a command against the `.rules` files of execpolicy
    #[command(subcommand)]
    Policy(PolicyCommand),
    /// Configure and inspect MCP servers
    #[command(subcommand)]
    Mcp(McpCommand),
    /// Manage the Claude Code plugins: list, enable, disable, uninstall, marketplaces
    #[command(subcommand, visible_alias = "plugins")]
    Plugin(PluginCommand),
    /// Read and write the settings of `tmrw.jsonc`
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Serve the Agent Client Protocol on stdio, for Zed and the other ACP clients
    Acp,
    /// Serve the core as JSON-RPC 2.0 on stdio: `session/start`, `session/command`, `session/event`
    AppServer,
    /// List the models of each provider that the settings allow
    Models,
    /// Check the machine, the logins and the settings files, and tell what is wrong
    Doctor {
        /// `prompt [<path>]` audits the instruction files with the model, as `/doctor prompt-audit`
        #[arg(value_name = "prompt [PATH]", num_args = 0..=2)]
        args: Vec<String>,
    },
    /// Download a signed release (`stable`, `latest` or a version) and put it in `~/.local/bin`
    Install {
        /// The channel or version to install; the `autoUpdatesChannel` setting when absent
        target: Option<String>,
    },
    /// Replace this binary by the newest release of the channel, after checking its signature
    Update,
    /// Remove the binary put by `tmrw install`; `--purge` also removes the data and settings
    Uninstall {
        /// Also remove the data, state and settings folders of tmrw
        #[arg(long)]
        purge: bool,
    },
    /// Import instructions, MCP servers, commands, agents and skills from other coding agents
    Import {
        /// The tools to import from; all of them when none is named
        #[arg(value_enum)]
        sources: Vec<crate::import::Source>,
        /// Show what would be imported without writing anything
        #[arg(long)]
        dry_run: bool,
        /// Read a session file written by `tmrw export` into the journal, as a new session
        #[arg(long, value_name = "FILE", conflicts_with_all = ["sources", "dry_run"])]
        session: Option<std::path::PathBuf>,
    },
    /// Write a session of the journal to a file: JSON lines, or Markdown with `--format md`
    Export {
        /// The id of the session
        session: String,
        /// The format of the file
        #[arg(long, value_enum, default_value = "jsonl")]
        format: ExportFormat,
        /// Where to write; the standard output when not given (`-o` is `exec`'s, global)
        #[arg(long, value_name = "FILE")]
        output: Option<std::path::PathBuf>,
    },
    /// List the security decisions of the sessions: rules, sandbox, judge, accords, masked
    /// secrets, content from outside
    Audit(crate::audit::AuditArgs),
    /// Open the web client on this machine through a one-time pairing link; `pair` pairs a phone
    Web(crate::web_pair::WebArgs),
    /// Tools for scripts of the HTTP API
    Api {
        #[command(subcommand)]
        command: ApiCommand,
    },
    /// Generate the documentation of tmrw from its code
    Docs {
        #[command(subcommand)]
        command: DocsCommand,
    },
    /// Open the web client in a window of its own (Chromium in app mode)
    Desktop(crate::desktop::DesktopArgs),
    /// Set up GitHub Actions: `install` writes the workflow that answers `@tmrw`, `run` answers one event
    Github(crate::github::GithubArgs),
    /// Check out a pull request with `gh`, then open tmrw on it
    Pr(crate::github::PrArgs),
    /// Add, list, remove and run the routines of the project
    Schedule(crate::schedule_cli::ScheduleArgs),
    /// Fire a webhook trigger of the project (`.tmrw/triggers.json`) with its token
    Trigger(crate::trigger_cli::TriggerArgs),
    /// Queue a message for a live session, delivered at its next safe point
    Queue(crate::queue::QueueArgs),
    /// Run and control the supervisor of background sessions
    Daemon(crate::daemon::DaemonArgs),
    /// Create, add, clone, list and archive the projects of the registry
    Project(crate::project_cli::ProjectArgs),
    /// List, rename and merge the groups of projects, and take a project out of one
    Group(crate::project_cli::GroupArgs),
    /// Add, list and remove the hosts whose daemon this one reaches over SSH
    Remote(crate::remote::RemoteArgs),
    /// Send a session to the daemon of a host; `--teleport` brings it back
    Teleport(crate::teleport::TeleportArgs),
    /// Run a prompt as a background session on the daemon of another host, with the code of this directory
    Worker(crate::worker::WorkerArgs),
    /// Open the terminal of a background session (Ctrl+Z to detach)
    Attach(crate::daemon::sessions::TargetArgs),
    /// Print the recent terminal output of a background session
    Logs(crate::daemon::sessions::TargetArgs),
    /// Stop a background session; its conversation is kept
    Stop(crate::daemon::sessions::TargetArgs),
    /// Remove an exited background session from the list, and its worktree when that is safe
    Rm(crate::daemon::sessions::RmArgs),
    /// File the units of a /batch (a JSON array of {title, prompt} on stdin): one worktree and one
    /// pull request each, run by the daemon
    Batch(crate::daemon::batch::BatchArgs),
    /// Run a workflow script (or a saved workflow by name) outside a conversation: each
    /// `agent()` is a `tmrw -p` of its own, every call is journaled and `--resume` reuses them
    Workflow(crate::workflow_cli::WorkflowArgs),
    /// Restart background sessions on the current binary
    Respawn(crate::daemon::sessions::RespawnArgs),
    /// List the live sessions, interactive and in the background
    Agents(crate::daemon::sessions::AgentsArgs),
    /// Replay in this checkout the diff of a session that worked in a git worktree, as `codex apply`
    Apply(crate::apply::ApplyArgs),
    /// Serve the core's protocol (JSON-RPC 2.0, one message per line) to a client
    Serve(crate::serve::ServeArgs),
    /// Run a prompt and exit, as `codex exec`: the same as `tmrw -p`, whose options go before
    /// `exec`
    Exec(ExecArgs),
    /// List or delete the sessions of the journal
    #[command(subcommand)]
    Session(SessionCommand),
    /// Show what tmrw sees of the machine and the project, to find why something does not work
    #[command(subcommand)]
    Debug(DebugCommand),
    /// Maintain the journal of the sessions
    #[command(subcommand)]
    Db(DbCommand),
    /// List the subagent definitions, or create one
    #[command(subcommand)]
    Agent(AgentCommand),
    /// Tokens, cost and routing per session, read from the journal
    Usage(UsageArgs),
    /// Totals of the recent sessions, read from the journal
    Stats(UsageArgs),
    /// The rules of the classifier of the auto mode: show the defaults, or drop your own
    #[command(subcommand)]
    AutoMode(AutoModeCommand),
    /// Loop on a prompt, resuming the session, until a condition, a budget, a quota threshold or
    /// a number of iterations stops it, as `opencode auto`
    Auto(AutoArgs),
    /// Run a message and exit, with the flags of `opencode run`
    Run(RunArgs),
    /// Review code without a terminal, as `codex review`: runs `/code-review` with `-p`; add
    /// `--output-format json` for the findings in `tomorrow.findings`
    Review(ReviewArgs),
    /// Resume a session in the terminal client, as `codex resume`
    Resume(ResumeArgs),
    /// Continue a session in a branch of its own, as `codex fork`
    Fork(ResumeArgs),
    /// Hide a session from the listings, as `codex archive`
    Archive {
        /// The session id or name
        session: String,
    },
    /// Show an archived session again, as `codex unarchive`
    Unarchive {
        /// The session id or name
        session: String,
    },
    /// Run one command in the sandbox, as `codex sandbox`
    Sandbox(SandboxArgs),
    /// Print the completion script of a shell
    Completion {
        #[arg(value_enum, default_value_t = Shell::Bash)]
        shell: Shell,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SandboxRun {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

#[derive(Debug, Args)]
pub struct SandboxArgs {
    /// What the command may write: nothing, the working directory, or everything (no sandbox)
    #[arg(long, value_enum, default_value = "workspace-write")]
    pub mode: SandboxRun,
    /// Let the command reach the network
    #[arg(long)]
    pub network: bool,
    /// Another writable directory
    #[arg(long, value_name = "DIR")]
    pub add_dir: Vec<PathBuf>,
    /// The command and its arguments
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ExecArgs {
    #[command(subcommand)]
    pub command: Option<ExecCommand>,
    /// Print the events of `codex exec --json` as JSON lines
    #[arg(long, global = true)]
    pub json: bool,
    /// Your prompt; read from stdin when absent
    pub prompt: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// The sessions of the current directory, most recent first
    List {
        /// At most this many
        #[arg(short = 'n', long, default_value_t = 20)]
        max_count: usize,
    },
    /// Erase a session of the journal, with its subagent sessions
    #[command(visible_alias = "rm")]
    Delete {
        /// The session id or name
        session: String,
    },
    /// Hide a session from the listings and the resume picker
    Archive {
        /// The session id or name
        session: String,
    },
    /// Show an archived session again
    Unarchive {
        /// The session id or name
        session: String,
    },
}

#[derive(Debug, clap::Args)]
pub struct AutoArgs {
    /// The task, sent on the first run
    pub prompt: String,
    /// A shell command; the loop stops when it exits 0
    #[arg(long, value_name = "COMMAND")]
    pub until: Option<String>,
    /// Stop once this many dollars are spent
    #[arg(long, value_name = "USD", value_parser = parse_budget)]
    pub budget: Option<f64>,
    /// Stop once the quota window reaches this percentage
    #[arg(long, value_name = "PERCENT")]
    pub quota_threshold: Option<f64>,
    /// Stop after this many runs
    #[arg(long, value_name = "N")]
    pub max_iterations: Option<u32>,
    /// The model
    #[arg(short = 'm', long)]
    pub model: Option<String>,
    /// The permission mode of each run
    #[arg(long, default_value = "auto")]
    pub permission_mode: String,
}

#[derive(Debug, Subcommand)]
pub enum AutoModeCommand {
    /// The default rules, as JSON
    Defaults,
    /// Remove `autoMode` from the user's settings
    Reset,
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// The built-in and defined agents, with where each comes from
    List,
    /// Write a definition: a Markdown file of an `agents` folder
    Create {
        /// The name of the agent
        name: String,
        /// When the agent is used
        #[arg(long)]
        description: String,
        /// Its system prompt
        #[arg(long)]
        prompt: String,
        /// Where the file goes
        #[arg(long, value_enum, default_value = "project")]
        scope: AgentScope,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AgentScope {
    /// `.tmrw/agents` of the current directory
    Project,
    /// `agents` of the configuration directory
    User,
}

#[derive(Debug, clap::Args)]
pub struct UsageArgs {
    /// Sessions touched in the last this many days
    #[arg(long, default_value_t = 30)]
    pub days: u32,
    /// Add the decisions of the Router per session
    #[arg(long)]
    pub route: bool,
    /// Add the signals the classifier (Jev) gave the Router per session, and what they cost
    #[arg(long)]
    pub jev: bool,
}

#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Where the journal is
    Path,
    /// Run a read-only SQL query on the journal and print the rows, tab-separated
    Query {
        /// A `SELECT`
        sql: String,
    },
    /// Erase the sessions whose last message is older than the retention period
    Prune {
        /// Keep the sessions touched in the last this many days
        #[arg(long, default_value_t = 90)]
        older_than_days: u32,
        /// Count what would be erased, erase nothing
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum DebugCommand {
    /// The model, effort and agent a session would start with
    Agent,
    /// The settings of `tmrw.jsonc` once merged, as JSON
    Config,
    /// What a path is to the project: its trust, its ignores and its size
    File { path: PathBuf },
    /// The language servers the settings name
    Lsp,
    /// The search tool: the `rg` that is found
    Ripgrep,
    /// The directories the journal holds sessions of
    Scrap,
    /// The skills a session loads, with where each comes from
    Skill,
    /// The shadow repository of the directory: where it is and what it tracks
    Snapshot,
    /// How long the start takes, by step
    Startup,
}

/// The flags of `opencode run`.
#[derive(Debug, Args)]
pub struct RunArgs {
    /// The message; read from stdin when absent
    pub message: Option<String>,
    /// Continue the most recent session of the directory
    #[arg(short = 'c', long = "continue", conflicts_with = "session")]
    pub continue_session: bool,
    /// The session to continue
    #[arg(short = 's', long, value_name = "ID")]
    pub session: Option<String>,
    /// Fork the continued session instead of going on in it
    #[arg(long)]
    pub fork: bool,
    /// The model
    #[arg(short = 'm', long)]
    pub model: Option<String>,
    /// The agent to run as
    #[arg(long, value_name = "AGENT")]
    pub agent: Option<String>,
    /// `default` for text, `json` for the events as JSON lines
    #[arg(long, value_enum, default_value_t)]
    pub format: RunFormat,
    /// Files to send with the message (images)
    #[arg(short = 'f', long, value_name = "FILE")]
    pub file: Vec<PathBuf>,
    /// The title of the session
    #[arg(long)]
    pub title: Option<String>,
    /// Run in this directory
    #[arg(long, value_name = "DIR")]
    pub dir: Option<PathBuf>,
    /// The reasoning effort of the model, as `--effort`
    #[arg(long, value_parser = effort_or_ultracode)]
    pub variant: Option<Effort>,
    /// Reasoning at high effort when `--variant` gives none
    #[arg(long)]
    pub thinking: bool,
    /// Bypass the permissions, as `--dangerously-skip-permissions`
    #[arg(long)]
    pub yolo: bool,
    /// Run in the terminal client with the message as the first prompt
    #[arg(long)]
    pub interactive: bool,
    /// Start in the `auto` mode
    #[arg(long, conflicts_with = "yolo")]
    pub auto: bool,
}

/// `--format` of `opencode run`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RunFormat {
    #[default]
    Default,
    Json,
}

#[derive(Debug, Args)]
pub struct ReviewArgs {
    /// Review the changes against this branch
    #[arg(long, value_name = "BRANCH", conflicts_with_all = ["commit", "uncommitted"])]
    pub base: Option<String>,
    /// Review the changes this commit introduces
    #[arg(long, value_name = "SHA", conflicts_with = "uncommitted")]
    pub commit: Option<String>,
    /// Review the staged, unstaged and untracked changes
    #[arg(long)]
    pub uncommitted: bool,
    /// The effort of the review
    #[arg(long, value_enum)]
    pub level: Option<ReviewEffort>,
    /// Apply the fixes after the review
    #[arg(long)]
    pub fix: bool,
    /// Report at most this many findings, or `all`
    #[arg(long, value_name = "N|all")]
    pub max_findings: Option<String>,
    /// What to look for, or a PR number or path to review
    pub prompt: Option<String>,
}

/// The levels `/code-review` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReviewEffort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReviewArgs {
    /// The arguments of `/code-review` that these options stand for.
    fn skill_arguments(&self) -> String {
        let mut words = Vec::new();
        if let Some(level) = self.level.and_then(|level| level.to_possible_value()) {
            words.push(level.get_name().to_owned());
        }
        match (&self.base, &self.commit) {
            (Some(base), _) => words.push(base.clone()),
            (None, Some(sha)) => words.push(format!("{sha}^..{sha}")),
            (None, None) if self.uncommitted => words.push("HEAD".to_owned()),
            (None, None) => {}
        }
        words.extend(self.prompt.clone());
        if self.fix {
            words.push("--fix".to_owned());
        }
        if let Some(max) = &self.max_findings {
            words.push(format!("--max-findings {max}"));
        }
        words.join(" ")
    }
}

#[derive(Debug, Subcommand)]
pub enum ExecCommand {
    /// Resume a session and run a prompt in it, as `codex exec resume`
    Resume(ResumeArgs),
}

#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// The session to resume; without it, the list to pick from (`exec resume` needs it)
    pub session_id: Option<String>,
    /// Your prompt; with `--last`, the only argument
    pub prompt: Option<String>,
    /// The most recent session of the directory, as `-c`
    #[arg(long)]
    pub last: bool,
}

/// `-a/--ask-for-approval` of Codex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ApprovalPolicy {
    Untrusted,
    OnFailure,
    OnRequest,
    Never,
}

/// `-s/--sandbox` of Codex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SandboxMode {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Every setting, with its value in effect and where the value comes from
    List {
        /// Count the settings of this objective of the project
        #[arg(long, value_name = "ID")]
        objective: Option<String>,
    },
    /// The value in effect of a setting, and where it comes from
    Get {
        key: String,
        /// Count the settings of this objective of the project
        #[arg(long, value_name = "ID")]
        objective: Option<String>,
    },
    /// Set a setting, after checking the value; the comments of the file stay
    Set {
        key: String,
        value: String,
        /// Where to set it: `user`, `project` or `objective:<id>`
        #[arg(long, value_name = "SCOPE", default_value = "user")]
        scope: tmrw_config::Scope,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum LoginProvider {
    #[default]
    Anthropic,
    Openai,
    Gemini,
}

impl LoginProvider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Anthropic => tmrw_provider::ANTHROPIC,
            Self::Openai => tmrw_provider::OPENAI,
            Self::Gemini => tmrw_provider::GEMINI,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LocalProvider {
    Ollama,
    Lmstudio,
}

impl LocalProvider {
    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::Lmstudio => "lmstudio",
        }
    }
}

impl Cli {
    /// The model of the run: `--model`, else `gpt-oss:20b` with `--oss`, else the default. A
    /// Claude Code alias stands for its model. With `--local-provider` (or `--oss`, which means
    /// Ollama), a name that no endpoint prefixes is served by the local server.
    pub fn model_name(&self) -> String {
        self.model_name_or(None, None)
    }

    /// [`Self::model_name`], where `setting` (the `model` of the settings) is the default model
    /// unless `TMRW_MODEL` names one; `oss_provider` is the local server `--oss` means.
    pub fn model_name_or(&self, setting: Option<&str>, oss_provider: Option<&str>) -> String {
        let configured = oss_provider
            .and_then(|name| <LocalProvider as ValueEnum>::from_str(name, true).ok())
            .unwrap_or(LocalProvider::Ollama);
        let local = self.local_provider.or(self.oss.then_some(configured));
        let model = match (&self.model, self.oss) {
            (Some(model), _) => Self::expand(model),
            (None, true) => "gpt-oss:20b".to_owned(),
            (None, false) => {
                let from_env = std::env::var("TMRW_MODEL").is_ok_and(|model| !model.is_empty());
                return match setting {
                    Some(setting) if !from_env => Self::expand(setting),
                    _ => Self::expand(&tmrw_config::default_model()),
                };
            }
        };
        match local {
            Some(local) if tmrw_provider::split_endpoint(&model).is_none() => {
                format!("{}/{model}", local.endpoint())
            }
            _ => model,
        }
    }

    /// The model `name` stands for: `default` for the default model, a Claude Code alias for its
    /// model, any other name for itself.
    fn expand(name: &str) -> String {
        if name.trim().eq_ignore_ascii_case("default") {
            return tmrw_config::DEFAULT_MODEL.to_owned();
        }
        ClaudeModel::alias(name).map_or_else(|| name.to_owned(), str::to_owned)
    }

    /// The models of `--fallback-model`, aliases expanded, in order.
    ///
    /// # Errors
    /// A message for the user: a fallback is the main model, as Claude Code refuses it.
    pub fn fallback_models(&self) -> Result<Vec<String>, String> {
        let main = self.model_name();
        let models: Vec<String> = self
            .fallback_model
            .iter()
            .flat_map(|list| list.split(','))
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(Self::expand)
            .collect();
        if models.contains(&main) {
            return Err(
                "Fallback model cannot be the same as the main model. Please specify a different \
                 model for --fallback-model."
                    .into(),
            );
        }
        Ok(models)
    }

    /// The permission mode the command line asks for: a bypass flag, else `--enable-auto-mode`,
    /// else Codex's `--sandbox` and `--ask-for-approval`, else `--permission-mode`. In Codex `-s`
    /// confines the files and `-a` sets the approvals: `danger-full-access` lifts the approvals
    /// only without `-a`. `None` when no flag names one: the settings decide.
    pub fn mode(&self) -> Option<PermissionMode> {
        if self.dangerously_skip_permissions {
            return Some(PermissionMode::BypassPermissions);
        }
        if self.enable_auto_mode {
            return Some(PermissionMode::Auto);
        }
        Some(match (self.sandbox, self.ask_for_approval) {
            (Some(SandboxMode::ReadOnly), _) => PermissionMode::Plan,
            (Some(SandboxMode::WorkspaceWrite), _) => PermissionMode::AcceptEdits,
            (Some(SandboxMode::DangerFullAccess), None) => PermissionMode::BypassPermissions,
            (_, Some(ApprovalPolicy::Never)) => PermissionMode::DontAsk,
            (_, Some(_)) => PermissionMode::Default,
            (None, None) => return self.permission_mode,
        })
    }

    /// The run `tmrw exec [resume]` stands for: `-p`, with `-r` or `-c` to resume.
    pub fn exec(mut self, args: ExecArgs) -> Self {
        self.print = true;
        if args.json {
            self.output_format = OutputFormat::Codex;
        }
        match args.command {
            Some(ExecCommand::Resume(resume)) => self.resume_with(resume),
            None => {
                self.prompt = args.prompt.or(self.prompt);
                self
            }
        }
    }

    /// The run `tmrw run` stands for: `-p` of the message, or the terminal client with
    /// `--interactive`; its flags are those of `opencode run`.
    pub fn run(mut self, args: RunArgs) -> Self {
        self.print = !args.interactive;
        self.prompt = args.message.or(self.prompt);
        self.continue_session = args.continue_session;
        self.resume = args.session;
        self.fork_session = args.fork;
        self.model = args.model.or(self.model);
        self.agent = args.agent.or(self.agent);
        self.output_format = match args.format {
            RunFormat::Default => self.output_format,
            RunFormat::Json => OutputFormat::StreamJson,
        };
        self.image.extend(args.file);
        self.name = args.title.or(self.name);
        self.cd = args.dir.or(self.cd);
        self.effort = args.variant.or(self.effort);
        if args.thinking && self.effort.is_none() {
            self.effort = Some(Effort::High);
        }
        self.dangerously_skip_permissions |= args.yolo;
        self.enable_auto_mode |= args.auto;
        self
    }

    /// The run `tmrw review` stands for: `-p` of the `/code-review` skill.
    pub fn review(mut self, args: &ReviewArgs) -> Self {
        self.print = true;
        self.prompt = Some(format!("/code-review {}", args.skill_arguments()));
        self
    }

    /// The session `tmrw resume` (or `exec resume`) stands for: `-c` with `--last`, else `-r` with
    /// the session, the list to pick from without one.
    pub fn fork_with(mut self, args: ResumeArgs) -> Self {
        self.fork_session = true;
        self.resume_with(args)
    }

    /// The session `tmrw resume` (or `exec resume`) stands for.
    pub fn resume_with(mut self, args: ResumeArgs) -> Self {
        let ResumeArgs {
            session_id,
            prompt,
            last,
        } = args;
        let prompt = if last {
            self.continue_session = true;
            self.resume = None;
            // `--last` takes no session: its one argument is the prompt.
            prompt.or(session_id)
        } else {
            self.resume = Some(session_id.unwrap_or_default());
            prompt
        };
        self.prompt = prompt.or(self.prompt);
        self
    }

    /// Writes the completion script of `shell` for every command and option of tmrw.
    ///
    /// # Errors
    /// The output cannot be written (a closed pipe).
    pub fn completion(shell: Shell, out: &mut impl Write) -> std::io::Result<()> {
        // Generated whole first: the generator panics on a write error.
        let mut script = Vec::new();
        clap_complete::generate(shell, &mut Self::command(), "tmrw", &mut script);
        out.write_all(&script)
    }
}

#[derive(Debug, Args)]
pub struct AuthArgs {
    /// The provider whose accounts to act on; `list`, `status` and `import` cover both without it
    #[arg(long, value_enum, global = true)]
    pub provider: Option<LoginProvider>,
    #[command(subcommand)]
    pub command: AuthCommand,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ImportSource {
    /// tmrw's own login, from before accounts existed
    Tmrw,
    /// The `anthropic` (or, with `--provider openai`, `openai`) entry of the fork's `auth.json`
    Fork,
    /// A Claude Code `.credentials.json`, from `~/.claude` or any `CLAUDE_CONFIG_DIR`
    ClaudeCode,
    /// Codex CLI's `auth.json` (`~/.codex` or `$CODEX_HOME`): a ChatGPT subscription login
    Codex,
    /// Gemini CLI's `oauth_creds.json` (`~/.gemini` or `$GEMINI_CLI_HOME`): a Google login
    /// (experimental; not written when Gemini CLI keeps its login in the keychain or in encrypted
    /// storage, `GEMINI_FORCE_ENCRYPTED_FILE_STORAGE=true`)
    GeminiCli,
}

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// The accounts, which one is the default, the failover order and the quota last seen
    List,
    /// One account in detail, or all of them
    Status {
        #[arg(long, value_name = "NAME")]
        account: Option<String>,
    },
    /// Forget an account; the tokens of a tmrw login are deleted, those of an import are not
    Logout {
        #[arg(long, value_name = "NAME")]
        account: Option<String>,
    },
    /// Register existing logins as accounts; their tokens stay where they are. Without
    /// `--source`, every store found in its default place
    Import {
        #[arg(long, value_enum)]
        source: Option<ImportSource>,
        /// The store: a file, or a Claude Code config directory such as `~/.config/syacode-claude`
        #[arg(long, requires = "source")]
        path: Option<PathBuf>,
        /// The name of the account; defaults to the one of the source
        #[arg(long, value_name = "NAME", requires = "source")]
        account: Option<String>,
    },
    /// The account used when nothing else chooses one
    Default { name: String },
    /// The order in which a request moves on when an account's quota window is exhausted
    Failover {
        #[arg(required = true, value_name = "NAME")]
        names: Vec<String>,
        /// Let the order include API-key accounts, which bill per token
        #[arg(long)]
        allow_api_key: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// List installed plugins
    List {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Install a plugin from available marketplaces (use plugin@marketplace for specific
    /// marketplace)
    #[command(visible_alias = "i")]
    Install {
        plugin: String,
        /// Installation scope
        #[arg(short, long, value_enum, default_value_t = PluginScope::User)]
        scope: PluginScope,
        /// Value of a `userConfig` option, as `key=value` (repeatable)
        #[arg(long, value_name = "KEY=VALUE")]
        config: Vec<String>,
        /// Marketplace to add (folder, file, `owner/repo` or git URL) before installing
        #[arg(long, value_name = "SOURCE")]
        marketplace: Option<String>,
        /// Print one machine-readable result line on stdout instead of the human message (same
        /// exit codes)
        #[arg(long)]
        json: bool,
        /// Accept the marketplace's install command shown on the terminal without asking
        #[arg(short, long)]
        yes: bool,
        /// Accept the marketplace-declared command whose sha256 a previous --json run reported as
        /// shownCommand.sha256; counts as -y for exactly that command, and nothing else
        #[arg(long, value_name = "SHA256")]
        accept_command: Option<String>,
    },
    /// Enable a disabled plugin
    Enable {
        plugin: String,
        /// Installation scope (default: auto-detect)
        #[arg(short, long, value_enum)]
        scope: Option<PluginScope>,
        /// Print one machine-readable result line on stdout instead of the human message (same
        /// exit codes)
        #[arg(long)]
        json: bool,
    },
    /// Disable an enabled plugin
    Disable {
        plugin: Option<String>,
        /// Disable all enabled plugins
        #[arg(short, long)]
        all: bool,
        /// Installation scope (default: auto-detect)
        #[arg(short, long, value_enum)]
        scope: Option<PluginScope>,
        /// Print one machine-readable result line on stdout instead of the human message (same
        /// exit codes)
        #[arg(long)]
        json: bool,
    },
    /// Uninstall an installed plugin
    #[command(visible_alias = "remove")]
    Uninstall {
        plugin: String,
        /// Uninstall from scope
        #[arg(short, long, value_enum, default_value_t = PluginScope::User)]
        scope: PluginScope,
        /// Preserve the plugin's persistent data directory (~/.claude/plugins/data/{id}/)
        #[arg(long)]
        keep_data: bool,
        /// Also uninstall the dependencies no other installed plugin needs
        #[arg(long)]
        prune: bool,
        /// Print one machine-readable result line on stdout instead of the human message (same
        /// exit codes)
        #[arg(long)]
        json: bool,
    },
    /// Update a plugin to the latest version (restart required to apply)
    Update {
        plugin: String,
        /// Installation scope: user, project, local, managed
        #[arg(short, long)]
        scope: Option<String>,
        /// Print one machine-readable result line on stdout instead of the human message (same
        /// exit codes)
        #[arg(long)]
        json: bool,
        /// Accept the marketplace's install command shown on the terminal without asking
        #[arg(short, long)]
        yes: bool,
        /// Accept the marketplace-declared command whose sha256 a previous --json run reported as
        /// shownCommand.sha256; counts as -y for exactly that command, and nothing else
        #[arg(long, value_name = "SHA256")]
        accept_command: Option<String>,
    },
    /// Show a plugin's component inventory and projected token cost
    Details { name: String },
    /// Show a plugin's options and which are unset, or save values from stdin with
    /// --values-stdin
    Configure {
        plugin: String,
        /// Output as JSON
        #[arg(long)]
        json: bool,
        /// Read option values from stdin as a JSON object of single-line strings; options left
        /// out keep their values
        #[arg(long)]
        values_stdin: bool,
    },
    /// Validate a plugin or marketplace manifest
    Validate {
        /// Path to a plugin folder, a marketplace folder, or a manifest file
        path: PathBuf,
    },
    /// Run the cases of a plugin on the bench engine, with and without the plugin
    Eval(Box<crate::bench::plugin_eval::Args>),
    /// Manage Claude Code marketplaces
    #[command(subcommand)]
    Marketplace(MarketplaceCommand),
}

#[derive(Debug, Subcommand)]
pub enum MarketplaceCommand {
    /// Add a marketplace from a URL, path, or GitHub repo
    Add {
        source: String,
        /// Where to declare the marketplace
        #[arg(long, value_enum, default_value_t = PluginScope::User)]
        scope: PluginScope,
        /// Limit checkout to specific directories (git sparse checkout, for monorepos)
        #[arg(long, num_args = 1.., value_name = "PATHS")]
        sparse: Vec<String>,
        /// Print one machine-readable result line as the last line on stdout (same exit codes)
        #[arg(long)]
        json: bool,
    },
    /// List all configured marketplaces
    List {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove a configured marketplace, and the plugins installed from it
    #[command(visible_alias = "rm")]
    Remove {
        name: String,
        /// Only undeclare the marketplace in this scope's settings, and keep it installed
        #[arg(long, value_enum)]
        scope: Option<PluginScope>,
        /// Print one machine-readable result line on stdout (same exit codes)
        #[arg(long)]
        json: bool,
    },
    /// Update marketplace(s) from their source - updates all if no name specified
    Update {
        name: Option<String>,
        /// Print one machine-readable result line on stdout (same exit codes)
        #[arg(long)]
        json: bool,
    },
}

/// The settings a plugin is enabled in, and the install it is recorded under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PluginScope {
    User,
    Project,
    Local,
}

impl PluginScope {
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        [Self::User, Self::Project, Self::Local]
            .into_iter()
            .find(|scope| scope.name() == name)
    }
}

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Add a stdio, HTTP or SSE server: `mcp add <name> <command> [args...]`, or with
    /// `--transport http|sse`, `mcp add <name> <url>`
    Add {
        name: String,
        /// The command of a stdio server, the URL of an HTTP or SSE one
        command_or_url: String,
        /// Arguments of the command; put them after `--`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
        #[arg(short, long, value_enum, default_value_t)]
        scope: McpScope,
        #[arg(short, long, value_enum, default_value_t)]
        transport: McpTransport,
        /// Environment variable of a stdio server, `KEY=value`; repeat for several
        #[arg(short, long, value_name = "KEY=value")]
        env: Vec<String>,
        /// Header of an HTTP or SSE server, `"Name: value"`; repeat for several
        #[arg(short = 'H', long, value_name = "HEADER")]
        header: Vec<String>,
    },
    /// Add a server from its JSON configuration
    AddJson {
        name: String,
        /// The configuration of the server, as JSON
        #[arg(value_name = "JSON")]
        config: String,
        #[arg(short, long, value_enum, default_value_t)]
        scope: McpScope,
    },
    /// List the servers and check their health
    List,
    /// Show one server
    Get { name: String },
    /// Remove a server
    Remove {
        name: String,
        /// Needed when the name exists in several scopes
        #[arg(short, long, value_enum)]
        scope: Option<McpScope>,
    },
    /// Reset all approved and rejected project-scoped (.mcp.json) servers within this project
    ResetProjectChoices,
    /// Connect to one server and show what it answers: version, capabilities, tools, resources,
    /// prompts, or why it fails
    Debug { name: String },
    /// Authenticate with an MCP server (HTTP or SSE)
    Login {
        name: String,
        /// Print the address to authorize at instead of opening the browser
        #[arg(long)]
        no_browser: bool,
    },
    /// Clear stored OAuth credentials for an MCP server
    Logout { name: String },
    /// Offer the tools of tmrw to an MCP client, over stdio or HTTP (127.0.0.1 only)
    Serve {
        #[arg(long, value_enum, default_value_t)]
        transport: ServeTransport,
        /// Port of the HTTP transport; 0 picks a free one
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Whether results carry the raw text too, or only what the model would read
        #[arg(long, value_enum, default_value_t)]
        result_format: ServeResultFormat,
        /// Enable debug mode
        #[arg(short, long)]
        debug: bool,
        /// Override verbose mode setting from config
        #[arg(long)]
        verbose: bool,
    },
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ServeTransport {
    #[default]
    Stdio,
    Http,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ServeResultFormat {
    #[default]
    Raw,
    Rendered,
}

impl McpCommand {
    /// `None` for `serve`, which is not a management command.
    pub fn into_command(self) -> Option<tmrw_mcp::Command> {
        Some(match self {
            Self::Serve { .. } => return None,
            Self::Add {
                name,
                command_or_url,
                args,
                scope,
                transport,
                env,
                header,
            } => tmrw_mcp::Command::Add {
                name,
                command_or_url,
                args,
                scope: scope.into(),
                kind: transport.into(),
                env,
                headers: header,
            },
            Self::AddJson {
                name,
                config,
                scope,
            } => tmrw_mcp::Command::AddJson {
                name,
                json: config,
                scope: scope.into(),
            },
            Self::List => tmrw_mcp::Command::List,
            Self::Get { name } => tmrw_mcp::Command::Get { name },
            Self::Remove { name, scope } => tmrw_mcp::Command::Remove {
                name,
                scope: scope.map(Into::into),
            },
            Self::ResetProjectChoices => tmrw_mcp::Command::ResetProjectChoices,
            Self::Debug { name } => tmrw_mcp::Command::Debug { name },
            Self::Login { name, no_browser } => tmrw_mcp::Command::Login {
                name,
                open_browser: !no_browser,
            },
            Self::Logout { name } => tmrw_mcp::Command::Logout { name },
        })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpScope {
    #[default]
    Local,
    Project,
    User,
}

impl From<McpScope> for tmrw_mcp::Scope {
    fn from(scope: McpScope) -> Self {
        match scope {
            McpScope::Local => Self::Local,
            McpScope::Project => Self::Project,
            McpScope::User => Self::User,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum McpTransport {
    #[default]
    Stdio,
    Sse,
    Http,
}

impl From<McpTransport> for tmrw_mcp::Kind {
    fn from(transport: McpTransport) -> Self {
        match transport {
            McpTransport::Stdio => Self::Stdio,
            McpTransport::Sse => Self::Sse,
            McpTransport::Http => Self::Http,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    StreamJson,
    /// `tmrw exec --json`: the events of `codex exec --json`.
    #[value(skip)]
    Codex,
}

/// `--color` of `codex exec`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorMode {
    Always,
    Never,
    #[default]
    Auto,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum InputFormat {
    #[default]
    Text,
    StreamJson,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PermissionPrompts {
    /// The `--permission-prompt-tool`, when there is one
    #[default]
    Host,
    /// Nobody: a call that would ask is refused
    None,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PermissionMode {
    #[default]
    #[value(name = "default")]
    Default,
    #[value(name = "acceptEdits")]
    AcceptEdits,
    #[value(name = "auto")]
    Auto,
    #[value(name = "bypassPermissions")]
    BypassPermissions,
    #[value(name = "dontAsk")]
    DontAsk,
    #[value(name = "manual")]
    Manual,
    #[value(name = "plan")]
    Plan,
}

impl PermissionMode {
    /// The name Claude Code reports in `system/init`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Auto => "auto",
            Self::BypassPermissions => "bypassPermissions",
            Self::DontAsk => "dontAsk",
            Self::Manual => "manual",
            Self::Plan => "plan",
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::*;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("tmrw").chain(args.iter().copied()))
            .unwrap_or_else(|error| panic!("{args:?}: {error}"))
    }

    /// What `main` runs for the arguments: a subcommand that stands for a session folded in.
    fn session(args: &[&str]) -> Cli {
        let mut cli = parse(args);
        match cli.command.take() {
            Some(Command::Exec(exec)) => cli.exec(exec),
            Some(Command::Resume(resume)) => cli.resume_with(resume),
            Some(Command::Fork(fork)) => cli.fork_with(fork),
            other => panic!("{args:?} is no session: {other:?}"),
        }
    }

    #[test]
    fn the_version_is_printed_by_v_and_version() {
        for flag in ["-v", "--version"] {
            let error = Cli::try_parse_from(["tmrw", flag]).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::DisplayVersion, "{flag}");
        }
    }

    #[test]
    fn resume_takes_a_session_or_nothing_for_the_list() {
        assert_eq!(parse(&["-r"]).resume.as_deref(), Some(""));
        assert_eq!(parse(&["--resume", "abc"]).resume.as_deref(), Some("abc"));
        assert_eq!(parse(&[]).resume, None);
        assert!(Cli::try_parse_from(["tmrw", "-r", "-c"]).is_err());
    }

    #[test]
    fn codex_exec_and_resume_stand_for_print_and_resume() {
        let exec = session(&["exec", "hello"]);
        assert!(exec.print);
        assert_eq!(exec.prompt.as_deref(), Some("hello"));
        assert_eq!(exec.resume, None);

        let resumed = session(&["--model", "opus", "exec", "resume", "abc", "go on"]);
        assert!(resumed.print);
        assert_eq!(resumed.resume.as_deref(), Some("abc"));
        assert_eq!(resumed.prompt.as_deref(), Some("go on"));
        assert_eq!(resumed.model.as_deref(), Some("opus"));

        let last = session(&["exec", "resume", "--last", "go on"]);
        assert!(last.continue_session);
        assert_eq!((last.resume, last.prompt.as_deref()), (None, Some("go on")));

        let picker = session(&["resume"]);
        assert!(!picker.print);
        assert_eq!(picker.resume.as_deref(), Some(""));
        assert!(session(&["resume", "--last"]).continue_session);
    }

    #[test]
    fn tools_tell_none_from_absent() {
        assert_eq!(parse(&[]).tools, None);
        assert_eq!(parse(&["--tools", ""]).tools, Some(vec![String::new()]));
        assert_eq!(
            parse(&["--tools", "Bash,Read", "Edit"]).tools,
            Some(vec!["Bash,Read".to_owned(), "Edit".to_owned()])
        );
    }

    #[test]
    fn every_bypass_alias_is_bypass_permissions_and_conflicts_with_the_other_modes() {
        for flag in [
            "--dangerously-skip-permissions",
            "--dangerously-bypass-approvals-and-sandbox",
            "--yolo",
        ] {
            assert_eq!(
                parse(&[flag]).mode(),
                Some(PermissionMode::BypassPermissions),
                "{flag}"
            );
            for other in [
                &["-a", "never"][..],
                &["-s", "read-only"],
                &["--enable-auto-mode"],
            ] {
                let args = ["tmrw", flag].into_iter().chain(other.iter().copied());
                assert!(Cli::try_parse_from(args).is_err(), "{flag} {other:?}");
            }
        }
        // Claude Code's flag makes `auto` available: it never bypasses.
        assert_eq!(
            parse(&["--enable-auto-mode"]).mode(),
            Some(PermissionMode::Auto)
        );
        // No source for it in Claude Code, Codex or the fork.
        assert!(Cli::try_parse_from(["tmrw", "--approve-for-me"]).is_err());
        let offered = parse(&["--allow-dangerously-skip-permissions"]);
        assert!(offered.allow_dangerously_skip_permissions);
        assert_eq!(offered.mode(), None, "the settings decide");
    }

    #[test]
    fn codex_approval_and_sandbox_map_onto_the_permission_modes() {
        let cases = [
            (
                vec!["--permission-mode", "acceptEdits"],
                PermissionMode::AcceptEdits,
            ),
            (vec!["--permission-mode", "auto"], PermissionMode::Auto),
            (vec!["-a", "never"], PermissionMode::DontAsk),
            (vec!["-a", "on-request"], PermissionMode::Default),
            (
                vec!["--ask-for-approval", "untrusted"],
                PermissionMode::Default,
            ),
            (vec!["-s", "read-only"], PermissionMode::Plan),
            (
                vec!["--sandbox", "workspace-write", "-a", "never"],
                PermissionMode::AcceptEdits,
            ),
            (
                vec!["-s", "danger-full-access"],
                PermissionMode::BypassPermissions,
            ),
            (
                vec!["-s", "danger-full-access", "-a", "on-request"],
                PermissionMode::Default,
            ),
            (
                vec!["-s", "danger-full-access", "-a", "never"],
                PermissionMode::DontAsk,
            ),
        ];
        for (args, mode) in cases {
            assert_eq!(parse(&args).mode(), Some(mode), "{args:?}");
        }
        assert!(
            Cli::try_parse_from(["tmrw", "--permission-mode", "plan", "-s", "read-only"]).is_err()
        );
    }

    #[test]
    fn a_claude_code_alias_names_its_model_and_default_the_default() {
        assert_eq!(
            parse(&["--model", "sonnet"]).model_name(),
            "claude-sonnet-5-5"
        );
        assert_eq!(
            parse(&["--model", "opus[1m]"]).model_name(),
            "claude-opus-5-5"
        );
        assert_eq!(
            parse(&["--model", "haiku"]).model_name(),
            "claude-haiku-5-5"
        );
        assert_eq!(
            parse(&["--model", "default"]).model_name(),
            tmrw_config::DEFAULT_MODEL
        );
        assert_eq!(parse(&["--model", "gpt-5.2"]).model_name(), "gpt-5.2");
        assert_eq!(
            parse(&["--model", "sonnet", "--local-provider", "ollama"]).model_name(),
            "ollama/claude-sonnet-5-5"
        );
    }

    #[test]
    fn the_fallback_models_are_expanded_in_order_and_never_the_main_one() {
        let cli = parse(&[
            "--model",
            "opus",
            "--fallback-model",
            "sonnet, claude-haiku-4-5,",
        ]);
        assert_eq!(
            cli.fallback_models().unwrap(),
            ["claude-sonnet-5-5", "claude-haiku-4-5"]
        );
        assert!(parse(&[]).fallback_models().unwrap().is_empty());
        let same = parse(&["--model", "claude-opus-5-5", "--fallback-model", "opus"]);
        assert!(
            same.fallback_models()
                .unwrap_err()
                .contains("same as the main model")
        );
    }

    #[test]
    fn the_completion_of_each_shell_covers_the_commands_and_options() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
            let mut script = Vec::new();
            Cli::completion(shell, &mut script).unwrap();
            let script = String::from_utf8(script).unwrap();
            for word in ["tmrw", "permission-mode", "completion", "resume"] {
                assert!(script.contains(word), "{shell}: {word}");
            }
        }
        assert!(matches!(
            parse(&["completion"]).command,
            Some(Command::Completion { shell: Shell::Bash })
        ));
    }
}

/// `--effort`: a level, or `ultracode`, max on every turn (Claude Code 2.1.257).
fn effort_or_ultracode(text: &str) -> Result<Effort, String> {
    match text.eq_ignore_ascii_case("ultracode") {
        true => Ok(Effort::Max),
        false => text.parse(),
    }
}

/// The formats `tmrw export` writes.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum ExportFormat {
    Jsonl,
    Md,
}

/// `tmrw skill`
#[derive(Debug, Subcommand)]
pub enum SkillCommand {
    /// Run the evals of a skill on the bench engine, with and without the skill
    Eval(Box<crate::bench::skill_eval::Args>),
}

#[derive(Debug, Subcommand)]
pub enum ApiCommand {
    /// Print the OpenAPI schema of `/api/v1`, as `opencode generate` does
    Openapi,
}

/// `tmrw docs`
#[derive(Debug, Subcommand)]
pub enum DocsCommand {
    /// Write the reference of the commands, the settings and the hook events, as Markdown
    Reference {
        /// The folder to write `cli.md`, `settings.md` and `hooks.md` into
        #[arg(long, value_name = "DIR", default_value = "docs/reference")]
        out: PathBuf,
    },
}

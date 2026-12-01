use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;
use tmrw_provider::Effort;

/// The options of `claude -p` that tmrw honors, with Claude Code's names (ADR 0005).
#[derive(Debug, Default, Parser)]
#[command(name = "tmrw", version, about = "Tomorrow Code")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Print the response and exit, as `claude -p`
    #[arg(short, long)]
    pub print: bool,

    /// Your prompt; read from stdin when absent
    pub prompt: Option<String>,

    #[arg(long, value_enum, default_value_t)]
    pub output_format: OutputFormat,

    #[arg(long, value_enum, default_value_t)]
    pub input_format: InputFormat,

    /// Resume a conversation by session ID
    #[arg(
        short,
        long,
        value_name = "SESSION_ID",
        conflicts_with = "continue_session"
    )]
    pub resume: Option<String>,

    /// Continue the most recent conversation of the current directory
    #[arg(short = 'c', long = "continue")]
    pub continue_session: bool,

    /// Use a specific session ID (a UUID) for a new conversation
    #[arg(long, value_name = "UUID")]
    pub session_id: Option<String>,

    /// Comma or space-separated tools to allow, e.g. "Bash(git log:*) Read"
    #[arg(long = "allowedTools", alias = "allowed-tools", num_args = 1.., value_name = "TOOLS")]
    pub allowed_tools: Vec<String>,

    /// Comma or space-separated tools to deny
    #[arg(long = "disallowedTools", alias = "disallowed-tools", num_args = 1.., value_name = "TOOLS")]
    pub disallowed_tools: Vec<String>,

    #[arg(long, value_enum, default_value_t)]
    pub permission_mode: PermissionMode,

    /// Same as `--permission-mode bypassPermissions`
    #[arg(long)]
    pub dangerously_skip_permissions: bool,

    /// The model; `gpt-…`, `codex-…` and `o3`-style names go to OpenAI, `gemini-…` to Google,
    /// `endpoint/model` (`ollama/qwen3:8b`, `openrouter/openai/gpt-5`) to the named endpoint of
    /// `tmrw.jsonc`, the others to Anthropic
    #[arg(long)]
    pub model: Option<String>,

    /// The provider serving the model, instead of the one its name implies
    #[arg(long, value_enum)]
    pub provider: Option<LoginProvider>,

    /// Use a local open-weight model: `gpt-oss:20b` on the local provider, unless `--model` is set
    #[arg(long)]
    pub oss: bool,

    /// The local server `--oss` and a bare `--model` name go to
    #[arg(long, value_enum, value_name = "SERVER")]
    pub local_provider: Option<LocalProvider>,

    /// The reasoning effort: low, medium, high, xhigh or max, clamped to what the model accepts
    #[arg(long)]
    pub effort: Option<Effort>,

    /// The named account to use first (see `tmrw auth list`); the failover order still applies
    #[arg(long, value_name = "NAME")]
    pub account: Option<String>,

    /// Replace the default system prompt
    #[arg(long)]
    pub system_prompt: Option<String>,

    /// Add text to the end of the system prompt
    #[arg(long)]
    pub append_system_prompt: Option<String>,

    /// Stop after this many model turns
    #[arg(long, value_name = "N")]
    pub max_turns: Option<u32>,

    /// Required by `--output-format stream-json`, as in Claude Code
    #[arg(long)]
    pub verbose: bool,

    /// MCP servers to load: JSON files or JSON strings
    #[arg(long, num_args = 1.., value_name = "CONFIGS")]
    pub mcp_config: Vec<String>,

    /// Use only the MCP servers of --mcp-config
    #[arg(long)]
    pub strict_mcp_config: bool,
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
    },
    /// List, inspect, import, order and remove the named accounts
    Auth(AuthArgs),
    /// Run tmrw and `claude -p` on the bench corpus and report cost, cache and perf
    Bench(Box<crate::bench::Args>),
    /// Configure and inspect MCP servers
    #[command(subcommand)]
    Mcp(McpCommand),
    /// Read and write the settings of `tmrw.jsonc`
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Show the machine profile, the values the settings come to on it, and what is wrong
    Doctor,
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
    /// The model of the run: `--model`, else `gpt-oss:20b` with `--oss`, else the default. With
    /// `--local-provider` (or `--oss`, which means Ollama), a name that no endpoint prefixes is
    /// served by the local server.
    pub fn model_name(&self) -> String {
        let local = self
            .local_provider
            .or(self.oss.then_some(LocalProvider::Ollama));
        let model = match (&self.model, self.oss) {
            (Some(model), _) => model.clone(),
            (None, true) => "gpt-oss:20b".to_owned(),
            (None, false) => return tmrw_config::default_model(),
        };
        match local {
            Some(local) if tmrw_provider::split_endpoint(&model).is_none() => {
                format!("{}/{model}", local.endpoint())
            }
            _ => model,
        }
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
        json: String,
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
}

impl McpCommand {
    pub fn into_command(self) -> tmrw_mcp::Command {
        match self {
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
            Self::AddJson { name, json, scope } => tmrw_mcp::Command::AddJson {
                name,
                json,
                scope: scope.into(),
            },
            Self::List => tmrw_mcp::Command::List,
            Self::Get { name } => tmrw_mcp::Command::Get { name },
            Self::Remove { name, scope } => tmrw_mcp::Command::Remove {
                name,
                scope: scope.map(Into::into),
            },
        }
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
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum InputFormat {
    #[default]
    Text,
    StreamJson,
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

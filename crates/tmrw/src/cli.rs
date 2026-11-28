use clap::{Parser, Subcommand, ValueEnum};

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

    #[arg(long)]
    pub model: Option<String>,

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
    },
    /// Run tmrw and `claude -p` on the bench corpus and report cost, cache and perf
    Bench(Box<crate::bench::Args>),
    /// Configure and inspect MCP servers
    #[command(subcommand)]
    Mcp(McpCommand),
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

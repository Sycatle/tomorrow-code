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

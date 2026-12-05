//! The hook events of Claude Code: a closed family, named as `settings.json` names them.

use std::time::Duration;

/// What a matcher of an event is compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatcherKind {
    /// The event has no matcher: one that is set is ignored and every group runs.
    None,
    /// Letters, digits, `_`, `-`, spaces, `,` and `|` make a list of exact names.
    Wide,
    /// Only letters, digits, `_` and `|` make a list of exact names (`FileChanged`,
    /// `StopFailure`).
    Narrow,
}

macro_rules! events {
    ($($name:ident),+ $(,)?) => {
        /// A point of the session where hooks run.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum HookEvent {
            $($name),+
        }

        impl HookEvent {
            pub const ALL: &'static [HookEvent] = &[$(HookEvent::$name),+];

            /// The name of the event in `settings.json` and in `hook_event_name`.
            pub fn name(self) -> &'static str {
                match self {
                    $(HookEvent::$name => stringify!($name)),+
                }
            }

            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    $(stringify!($name) => Some(HookEvent::$name),)+
                    _ => None,
                }
            }
        }
    };
}

events!(
    SessionStart,
    Setup,
    UserPromptSubmit,
    UserPromptExpansion,
    PreSkillShellCommand,
    PreToolUse,
    PermissionRequest,
    PermissionDenied,
    PostToolUse,
    PostToolUseFailure,
    PostToolBatch,
    Notification,
    MessageDisplay,
    SubagentStart,
    SubagentStop,
    TaskCreated,
    TaskCompleted,
    Stop,
    StopFailure,
    TeammateIdle,
    InstructionsLoaded,
    ConfigChange,
    CwdChanged,
    DirectoryAdded,
    FileChanged,
    WorktreeCreate,
    WorktreeRemove,
    PreCompact,
    PostCompact,
    PreModelSwitch,
    PostModelSwitch,
    Elicitation,
    ElicitationResult,
    SessionEnd,
);

impl HookEvent {
    pub(crate) fn matcher_kind(self) -> MatcherKind {
        use HookEvent::*;
        match self {
            UserPromptSubmit | PostToolBatch | Stop | TeammateIdle | TaskCreated
            | TaskCompleted | WorktreeCreate | WorktreeRemove | MessageDisplay | CwdChanged => {
                MatcherKind::None
            }
            FileChanged | StopFailure => MatcherKind::Narrow,
            _ => MatcherKind::Wide,
        }
    }

    /// Whether the `if` field of a hook is read on this event. On the others, a hook that sets
    /// it does not run.
    pub fn reads_if(self) -> bool {
        use HookEvent::*;
        matches!(
            self,
            PreToolUse
                | PostToolUse
                | PostToolUseFailure
                | PermissionRequest
                | PermissionDenied
                | PreSkillShellCommand
        )
    }

    /// Whether the input carries `permission_mode`: Claude Code 2.1.332 leaves it out of these.
    pub(crate) fn carries_permission_mode(self) -> bool {
        use HookEvent::*;
        !matches!(
            self,
            SessionStart
                | SessionEnd
                | SubagentStart
                | InstructionsLoaded
                | CwdChanged
                | FileChanged
                | ConfigChange
                | PreCompact
                | PostCompact
                | PreModelSwitch
                | PostModelSwitch
                | Notification
                | TaskCreated
                | TaskCompleted
                | TeammateIdle
                | WorktreeCreate
                | WorktreeRemove
                | Elicitation
                | ElicitationResult
        )
    }

    /// The `timeout` of a `command`, `http` or `mcp_tool` hook that sets none.
    pub(crate) fn default_timeout(self) -> Duration {
        match self {
            // The hooks of a session that ends have 1.5 s each, or what
            // `CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS` says.
            HookEvent::SessionEnd => session_end_timeout(),
            _ => self.standard_timeout(),
        }
    }

    /// [`Self::default_timeout`] before any variable of the environment changes it.
    pub fn standard_timeout(self) -> Duration {
        use HookEvent::*;
        match self {
            UserPromptSubmit | PreModelSwitch | PostModelSwitch => Duration::from_secs(30),
            MessageDisplay => Duration::from_secs(10),
            SessionEnd => SESSION_END_TIMEOUT,
            _ => Duration::from_secs(600),
        }
    }

    /// Whether `onFailure: "block"` is read: not on the events whose exit code 2 sends the model
    /// back to work, as the model cannot repair a hook that does not run.
    pub fn honors_on_failure(self) -> bool {
        use HookEvent::*;
        !matches!(self, Stop | SubagentStop | TaskCompleted | TeammateIdle)
    }

    /// Whether the plain text a hook prints on exit 0 reaches the model as context.
    pub fn reads_plain_stdout(self) -> bool {
        use HookEvent::*;
        matches!(
            self,
            UserPromptSubmit | UserPromptExpansion | SessionStart | PostModelSwitch
        )
    }
}

/// What the reference documentation (`tmrw docs reference`) says of each event: what the code
/// that fires it passes, and what the code that reads its answers honors.
impl HookEvent {
    /// When tmrw fires the event.
    pub fn fires_when(self) -> &'static str {
        use HookEvent::*;
        match self {
            SessionStart => "When a session starts, resumes, is cleared, forked or compacted.",
            Setup => "Never: tmrw reads hooks of this event but does not fire it.",
            UserPromptSubmit => "When the person sends a prompt, before the model reads it.",
            UserPromptExpansion => {
                "When a slash command, or the prompt of an MCP server, expands into a prompt."
            }
            PreSkillShellCommand => "Before a shell command of a skill runs.",
            PreToolUse => "Before a tool call runs.",
            PermissionRequest => "When a tool call would ask the person for permission.",
            PermissionDenied => {
                "After the judge (in mode `on`) refuses a tool call: a refusal that no person or \
                 rule gave."
            }
            PostToolUse => "After a tool call succeeds.",
            PostToolUseFailure => "After a tool call fails.",
            PostToolBatch => "Once every tool call of a model message has its result.",
            Notification => {
                "When tmrw notifies the person: a permission prompt, a question of the model, a \
                 finished turn left unanswered for a minute."
            }
            MessageDisplay => {
                "Before each batch of newly completed lines of an assistant message is shown."
            }
            SubagentStart => "When a subagent starts.",
            SubagentStop => "When a subagent ends its answer.",
            TaskCreated => "Before the task tools keep a new task.",
            TaskCompleted => "Before the task tools mark a task completed.",
            Stop => "When the model ends its answer in the main conversation.",
            StopFailure => "When the turn ends on an error of the API.",
            TeammateIdle => "When a teammate of an agent team goes idle.",
            InstructionsLoaded => {
                "When the session reads an instruction file: at start, through an include, when a \
                 file it reads or writes brings rules or nested instructions in, after a \
                 compaction."
            }
            ConfigChange => "When a settings file changes on disk.",
            CwdChanged => "When the working directory of the session's shell changes.",
            DirectoryAdded => "When `/add-dir` adds a working directory.",
            FileChanged => {
                "When a file that hooks watch (`watchPaths`) is added, changed or removed."
            }
            WorktreeCreate => "When tmrw needs a worktree: the hooks make it instead of git.",
            WorktreeRemove => "When tmrw removes a worktree: the hooks remove it instead of git.",
            PreCompact => "Before the conversation is summarized.",
            PostCompact => "Once the conversation was summarized.",
            PreModelSwitch => "Before the conversation goes on with another model.",
            PostModelSwitch => "Once the conversation goes on with another model.",
            Elicitation => "When an MCP server asks the person for input.",
            ElicitationResult => "Once the person answered an MCP server's request for input.",
            SessionEnd => "When the session ends.",
        }
    }

    /// What a matcher of the event is compared with; `None` when the event has no matcher.
    pub fn matcher_compares(self) -> Option<&'static str> {
        use HookEvent::*;
        if self.matcher_kind() == MatcherKind::None {
            return None;
        }
        Some(match self {
            SessionStart => "the source: `startup`, `resume`, `clear`, `fork`, `compact`",
            Setup => "nothing yet, as the event is not fired",
            UserPromptExpansion => "the name of the command",
            PreSkillShellCommand => "`Bash`",
            PreToolUse | PermissionRequest | PermissionDenied | PostToolUse
            | PostToolUseFailure => "the tool name",
            Notification => {
                "the notification type: `permission_prompt`, `agent_needs_input`, `idle_prompt`, \
                 `auth_success`, `elicitation_response`"
            }
            SubagentStart | SubagentStop => "the agent type",
            StopFailure => "the error",
            InstructionsLoaded => {
                "the load reason: `session_start`, `include`, `path_glob_match`, `nested_traversal`, \
                 `compact`"
            }
            ConfigChange => "the source of the settings file",
            DirectoryAdded => "the source: `slash_command`",
            FileChanged => "the file name",
            PreCompact | PostCompact => "the trigger",
            PreModelSwitch | PostModelSwitch => "the model switched to, without a `[1m]` suffix",
            Elicitation | ElicitationResult => "the name of the MCP server",
            SessionEnd => "the reason: `prompt_input_exit`, `other`",
            UserPromptSubmit | PostToolBatch | Stop | TeammateIdle | TaskCreated
            | TaskCompleted | WorktreeCreate | WorktreeRemove | MessageDisplay | CwdChanged => {
                return None;
            }
        })
    }

    /// How a matcher of the event is read; `None` when the event has no matcher.
    pub fn matcher_syntax(self) -> Option<&'static str> {
        match self.matcher_kind() {
            MatcherKind::None => None,
            MatcherKind::Wide => Some(
                "exact names (letters, digits, `_`, `-`, spaces) separated by `|` or `,`, else a \
                 regular expression",
            ),
            MatcherKind::Narrow => Some(
                "exact names (letters, digits, `_`) separated by `|`, else a regular expression",
            ),
        }
    }

    /// The fields of the input JSON, those of every event first. Some are present only when they
    /// apply: `prompt_id` once the turn has one, `agent_id` and `agent_type` in a subagent.
    pub fn input_fields(self) -> Vec<&'static str> {
        let mut fields = vec!["session_id", "hook_event_name", "transcript_path", "cwd"];
        if self.carries_permission_mode() {
            fields.push("permission_mode");
        }
        fields.extend_from_slice(self.own_fields());
        fields
    }

    fn own_fields(self) -> &'static [&'static str] {
        use HookEvent::*;
        const TOOL: &[&str] = &[
            "tool_name",
            "tool_input",
            "tool_use_id",
            "prompt_id",
            "effort",
            "agent_id",
            "agent_type",
        ];
        const SWITCH: &[&str] = &[
            "from_model",
            "to_model",
            "requested_model",
            "source",
            "pricing",
            "context_tokens",
            "prompt_cache_warm",
            "cache_ttl",
            "estimated_cache_write_usd",
        ];
        match self {
            SessionStart => &["source", "model", "prompt_id", "agent_id", "agent_type"],
            Setup => &[],
            UserPromptSubmit => &["prompt", "prompt_id", "agent_id", "agent_type"],
            UserPromptExpansion => &[
                "expansion_type",
                "command_name",
                "command_args",
                "command_source",
                "prompt",
            ],
            PreSkillShellCommand => &[
                "tool_name",
                "tool_input",
                "tool_use_id",
                "command_name",
                "command_source",
                "invoked_by",
            ],
            PreToolUse => TOOL,
            PermissionRequest => &[
                "tool_name",
                "tool_input",
                "permission_suggestions",
                "prompt_id",
                "effort",
                "agent_id",
                "agent_type",
            ],
            PermissionDenied => &[
                "tool_name",
                "tool_input",
                "tool_use_id",
                "reason",
                "mcp_server",
                "prompt_id",
                "effort",
                "agent_id",
                "agent_type",
            ],
            PostToolUse => &[
                "tool_name",
                "tool_input",
                "tool_use_id",
                "tool_response",
                "duration_ms",
                "prompt_id",
                "effort",
                "agent_id",
                "agent_type",
            ],
            PostToolUseFailure => &[
                "tool_name",
                "tool_input",
                "tool_use_id",
                "error",
                "is_interrupt",
                "duration_ms",
                "prompt_id",
                "effort",
                "agent_id",
                "agent_type",
            ],
            PostToolBatch => &["tool_calls", "prompt_id", "agent_id", "agent_type"],
            Notification => &["message", "notification_type", "title"],
            MessageDisplay => &["turn_id", "message_id", "index", "final", "delta"],
            SubagentStart => &["prompt_id", "agent_id", "agent_type"],
            SubagentStop => &[
                "stop_hook_active",
                "last_assistant_message",
                "effort",
                "prompt_id",
                "agent_id",
                "agent_type",
                "agent_transcript_path",
            ],
            TaskCreated => &["task_id", "task_subject", "task_description"],
            TaskCompleted => &[
                "task_id",
                "task_subject",
                "task_description",
                "teammate_name",
                "team_name",
            ],
            Stop => &[
                "stop_hook_active",
                "last_assistant_message",
                "effort",
                "background_tasks",
                "session_crons",
                "prompt_id",
            ],
            StopFailure => &[
                "error",
                "error_details",
                "last_assistant_message",
                "prompt_id",
            ],
            TeammateIdle => &["teammate_name", "team_name"],
            InstructionsLoaded => &[
                "file_path",
                "memory_type",
                "load_reason",
                "parent_file_path",
                "trigger_file_path",
                "globs",
            ],
            ConfigChange => &["source", "file_path"],
            CwdChanged => &["old_cwd", "new_cwd"],
            DirectoryAdded => &["directory", "source"],
            FileChanged => &["file_path", "event"],
            WorktreeCreate => &["name"],
            WorktreeRemove => &["worktree_path"],
            PreCompact => &[
                "trigger",
                "custom_instructions",
                "prompt_id",
                "agent_id",
                "agent_type",
            ],
            PostCompact => &[
                "trigger",
                "compact_summary",
                "prompt_id",
                "agent_id",
                "agent_type",
            ],
            PreModelSwitch => SWITCH,
            PostModelSwitch => SWITCH,
            Elicitation => &[
                "mcp_server_name",
                "mode",
                "elicitation_id",
                "message",
                "url",
                "requested_schema",
            ],
            ElicitationResult => &[
                "mcp_server_name",
                "mode",
                "elicitation_id",
                "action",
                "content",
            ],
            SessionEnd => &["reason"],
        }
    }

    /// The fields of `hookSpecificOutput` the event honors, beside `additionalContext`, which
    /// every event reads.
    pub fn specific_outputs(self) -> &'static [&'static str] {
        use HookEvent::*;
        match self {
            PreToolUse | PreSkillShellCommand => &[
                "permissionDecision (allow, deny, ask, defer)",
                "permissionDecisionReason",
                "updatedInput",
            ],
            PreModelSwitch => &[
                "permissionDecision (allow, deny, ask)",
                "permissionDecisionReason",
            ],
            PermissionRequest => &[
                "decision.behavior (allow, deny)",
                "decision.updatedInput",
                "decision.updatedPermissions",
                "decision.message",
                "decision.interrupt",
            ],
            SessionStart => &[
                "sessionTitle",
                "initialUserMessage",
                "reloadSkills",
                "watchPaths",
            ],
            CwdChanged | FileChanged => &["watchPaths"],
            UserPromptSubmit => &["sessionTitle", "suppressOriginalPrompt"],
            UserPromptExpansion => &["suppressOriginalPrompt"],
            Elicitation | ElicitationResult => &["action (accept, decline, cancel)", "content"],
            WorktreeCreate => &["worktreePath"],
            MessageDisplay => &["displayContent"],
            PermissionDenied => &["retry"],
            PostToolUse => &["updatedToolOutput", "updatedMCPToolOutput"],
            _ => &[],
        }
    }

    /// What the plain text a hook prints on exit 0 does; `None` when it is not read.
    pub fn plain_stdout(self) -> Option<&'static str> {
        match self {
            _ if self.reads_plain_stdout() => Some("reaches the model as context"),
            HookEvent::PreCompact => Some(
                "joins the instructions of the summary, cut at 10,000 characters for each hook",
            ),
            HookEvent::WorktreeCreate => Some("its last line is the path of the worktree made"),
            _ => None,
        }
    }
}

/// What the hooks of a session that ends have each, unless the environment says otherwise.
const SESSION_END_TIMEOUT: Duration = Duration::from_millis(1500);

/// `CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS` (`TMRW_` first, as everywhere), read once, else 1.5 s.
fn session_end_timeout() -> Duration {
    static TIMEOUT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *TIMEOUT.get_or_init(|| {
        std::env::var("TMRW_SESSIONEND_HOOKS_TIMEOUT_MS")
            .or_else(|_| std::env::var("CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS"))
            .ok()
            .and_then(|ms| ms.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
            .map_or(SESSION_END_TIMEOUT, Duration::from_millis)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_of_claude_code_2_1_330_parses_by_its_name() {
        assert_eq!(HookEvent::ALL.len(), 34);
        for event in HookEvent::ALL {
            assert_eq!(HookEvent::parse(event.name()), Some(*event));
        }
        assert_eq!(HookEvent::parse("pretooluse"), None);
    }
}

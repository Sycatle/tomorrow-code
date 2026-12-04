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
    pub(crate) fn reads_if(self) -> bool {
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
        use HookEvent::*;
        match self {
            UserPromptSubmit | PreModelSwitch | PostModelSwitch => Duration::from_secs(30),
            MessageDisplay => Duration::from_secs(10),
            // The hooks of a session that ends have 1.5 s each, or what
            // `CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS` says.
            SessionEnd => session_end_timeout(),
            _ => Duration::from_secs(600),
        }
    }

    /// Whether `onFailure: "block"` is read: not on the events whose exit code 2 sends the model
    /// back to work, as the model cannot repair a hook that does not run.
    pub(crate) fn honors_on_failure(self) -> bool {
        use HookEvent::*;
        !matches!(self, Stop | SubagentStop | TaskCompleted | TeammateIdle)
    }

    /// Whether the plain text a hook prints on exit 0 reaches the model as context.
    pub(crate) fn reads_plain_stdout(self) -> bool {
        use HookEvent::*;
        matches!(
            self,
            UserPromptSubmit | UserPromptExpansion | SessionStart | PostModelSwitch
        )
    }
}

/// `CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS` (`TMRW_` first, as everywhere), read once, else 1.5 s.
fn session_end_timeout() -> Duration {
    static TIMEOUT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *TIMEOUT.get_or_init(|| {
        std::env::var("TMRW_SESSIONEND_HOOKS_TIMEOUT_MS")
            .or_else(|_| std::env::var("CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS"))
            .ok()
            .and_then(|ms| ms.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
            .map_or(Duration::from_millis(1500), Duration::from_millis)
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

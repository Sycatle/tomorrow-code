//! The permission mode, and what each mode decides when no rule does.

use std::path::Path;

use crate::decision::{Ask, AskKind, Decision, Deny, DenyCause};
use crate::secret_path;
use crate::tool::ToolKind;
use crate::units::{Access, Subject, Unit};
use crate::workspace::Workspace;

/// What a call may do when no rule decides, as `--permission-mode` of `claude -p`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Reads inside the working directories only; everything else asks.
    Default,
    /// Also file edits inside the working directories. Bash still asks: only a rule allows it.
    AcceptEdits,
    /// Like `Default`: edits and commands stay blocked until a plan is approved.
    Plan,
    /// What would ask is denied.
    DontAsk,
    /// Everything runs, except what a deny or ask rule names.
    BypassPermissions,
}

impl Mode {
    /// The answer to something that needs a human.
    pub(crate) fn resolve_ask(self, reason: String, kind: AskKind) -> Decision {
        self.resolve(Ask::new(reason, kind))
    }

    /// The answer to `ask`.
    pub(crate) fn resolve(self, ask: Ask) -> Decision {
        match self {
            Self::DontAsk => Decision::Deny(Deny::new(
                format!("{ask}; dontAsk mode denies what would ask"),
                DenyCause::Mode,
            )),
            _ => Decision::Ask(ask),
        }
    }

    /// The path a read would reach that looks like it holds secrets (`.env`, `~/.ssh`...), as
    /// requested or through its links: in every mode but bypass, it asks, whatever an allow rule
    /// says, unless one names the file itself (#70).
    pub(crate) fn secret_read(self, unit: &Unit) -> Option<&Path> {
        if self.skips_checks() {
            return None;
        }
        match &unit.subject {
            Subject::Path {
                access: Access::Read,
                requested,
                resolved,
            } => [requested, resolved]
                .into_iter()
                .find(|path| secret_path::looks_secret(path))
                .map(|_| requested.as_path()),
            _ => None,
        }
    }

    /// The answer for a host no list names.
    pub(crate) fn resolve_unlisted_host(self, reason: String) -> Decision {
        match self {
            Self::BypassPermissions => Decision::Allow,
            Self::DontAsk => Decision::Deny(Deny::new(
                format!("{reason}; dontAsk mode refuses it"),
                DenyCause::Mode,
            )),
            _ => Decision::Ask(Ask::new(reason, AskKind::Mode)),
        }
    }

    /// `Some(reason)` when a file tool (`Edit`, `Write`, `NotebookEdit`, `apply_patch`...) changes
    /// a protected path (settings, hooks, MCP servers, `.env` files...): in every mode but bypass
    /// it asks, whatever an allow rule says.
    pub(crate) fn protected_edit(
        self,
        workspace: &Workspace,
        tool: &str,
        unit: &Unit,
    ) -> Option<String> {
        // A Bash redirect is the sandbox's business, which keeps these paths read-only.
        if self.skips_checks() || !matches!(ToolKind::of(tool), ToolKind::Edit(_)) {
            return None;
        }
        match &unit.subject {
            Subject::Path {
                access: Access::Edit,
                requested,
                resolved,
            } if workspace.is_protected(requested, resolved) => Some(format!(
                "{tool} needs approval to change {}, a protected path",
                requested.display()
            )),
            _ => None,
        }
    }

    /// `Some(reason)` when plan mode keeps the call from changing a file: Claude Code asks,
    /// whatever an allow rule says, until the plan is approved. Every change tmrw sees is held,
    /// a Bash redirect included; a Bash command that changes files by itself (`touch`, `sed -i`)
    /// asks as in `default`, unless a rule allows it, as in Claude Code.
    pub(crate) fn plan_blocks(self, unit: &Unit) -> Option<String> {
        if self != Self::Plan {
            return None;
        }
        match &unit.subject {
            Subject::Path {
                access: Access::Edit,
                requested,
                ..
            } => Some(format!(
                "Cannot write to {} while in plan mode",
                requested.display()
            )),
            _ => None,
        }
    }

    /// `Some(reason)` when the mode does not allow this part of the call by itself.
    pub(crate) fn needs_approval(
        self,
        workspace: &Workspace,
        tool: &str,
        unit: &Unit,
    ) -> Option<String> {
        if self.skips_checks() {
            return None;
        }
        let reason = match &unit.subject {
            Subject::Path {
                access,
                requested,
                resolved,
            } => {
                let readable = |path: &Path| {
                    workspace.in_working_directories(path)
                        || (*access == Access::Read && workspace.in_read_directories(path))
                };
                let inside = readable(requested) && readable(resolved);
                let edits = *access == Access::Edit;
                if !inside {
                    format!(
                        "{tool} needs approval for {} outside the working directories",
                        requested.display()
                    )
                } else if edits && !self.allows_edits() {
                    format!("{tool} needs approval to edit files")
                } else {
                    return None;
                }
            }
            Subject::Command(_) if self.allows_edits() => format!(
                "{tool} needs approval: acceptEdits approves file edits, not shell commands"
            ),
            Subject::Command(_) => format!("{tool} needs approval to run this command"),
            Subject::Domain(host) => format!("{tool} needs approval to fetch {host}"),
            Subject::Opaque if ToolKind::of(tool).needs_no_approval() => return None,
            Subject::Opaque => format!("{tool} needs approval"),
            Subject::Missing => format!("{tool} needs approval: its input cannot be read"),
            Subject::Unanalyzable(why) => format!("{tool} needs approval: {why}"),
        };
        Some(reason)
    }

    /// File edits inside the working directories need no approval.
    pub(crate) fn allows_edits(self) -> bool {
        self == Self::AcceptEdits
    }

    /// The mode lets everything run that no deny or ask rule names.
    pub(crate) fn skips_checks(self) -> bool {
        self == Self::BypassPermissions
    }

    /// A sandboxed Bash command is not allowed by `autoAllowBashIfSandboxed` in this mode.
    pub(crate) fn blocks_auto_allow(self) -> bool {
        self == Self::Plan
    }
}

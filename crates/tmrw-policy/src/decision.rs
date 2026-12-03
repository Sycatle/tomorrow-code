//! What the policy answers for a call.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::irreversible::Caution;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Needs a human; a headless run cannot ask and refuses.
    Ask(Ask),
    Deny(Deny),
}

/// A refusal: why, and what refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deny {
    reason: String,
    cause: DenyCause,
}

/// What refused a call, so that a consumer does not read it from the wording of the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DenyCause {
    /// A deny rule: its text and the settings file that holds it, none for a rule of the command
    /// line, of a hook or of a skill.
    Rule { rule: String, file: Option<PathBuf> },
    /// The permission mode refuses what would ask: `dontAsk`.
    Mode,
    /// The network rules of the sandbox refuse the host.
    Sandbox,
    /// The rest of the policy: settings it cannot read, a file no call may change, the working
    /// directories as a wall.
    Policy,
}

impl Deny {
    pub(crate) fn new(reason: String, cause: DenyCause) -> Self {
        Self { reason, cause }
    }

    /// A refusal by the deny rule `rule`, held in `file`.
    pub(crate) fn by_rule(reason: String, rule: &str, file: Option<&Path>) -> Self {
        Self::new(
            reason,
            DenyCause::Rule {
                rule: rule.to_owned(),
                file: file.map(Path::to_path_buf),
            },
        )
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    pub fn cause(&self) -> &DenyCause {
        &self.cause
    }
}

impl fmt::Display for Deny {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

/// A question for a human: why, and what kind of question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    reason: String,
    kind: AskKind,
    /// The allow rule that settles the question for good, when the policy knows it: the one that
    /// names a file which looks like it holds secrets.
    settled_by: Option<String>,
    /// Claude Code's note on a command that may lose something, and whether it is irreversible.
    caution: Option<Caution>,
}

/// What a question is about, so that a consumer does not read it from the wording of the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskKind {
    /// An `ask` rule covers the call.
    Rule,
    /// No rule decides and the permission mode does not allow the call by itself.
    Mode,
    /// The call asks to run outside the sandbox: the `sandbox_escape` permission, which nothing
    /// but a human grants.
    SandboxEscape,
    /// The call changes a protected path (settings, hooks, `.env`...): no rule allows it, only a
    /// person's answer for this call, or the `bypassPermissions` mode.
    Protected,
    /// Plan mode keeps a file tool from changing a file until the plan is approved: no rule
    /// allows it, only a person's answer for this call.
    Plan,
    /// A `PreToolUse` hook asked for the person's confirmation (`permissionDecision: "ask"`).
    Hook,
    /// The call reads a file that looks like it holds secrets (`.env`, `~/.ssh`...): only a
    /// person's answer, or an allow rule that names the file itself, lets it, once per file and
    /// project (#70).
    Secret,
    /// The call cannot be taken back (decision `bypass-irreversible`): asked in every mode, only
    /// a person's answer for this call lets it, never an allow rule, a hook nor a prompt tool.
    Irreversible,
    /// The call could send something out after content from outside the project came into the
    /// turn (#72): the judge weighs it, or the person answers.
    Untrusted,
}

impl Ask {
    pub(crate) fn new(reason: String, kind: AskKind) -> Self {
        Self {
            reason,
            kind,
            settled_by: None,
            caution: None,
        }
    }

    /// This question with `caution` on the command of `tool`: an irreversible one makes it a
    /// question only a person answers.
    pub(crate) fn with_caution(self, tool: &str, caution: Caution) -> Self {
        match caution.is_irreversible() {
            true => Self::irreversible(tool, caution),
            false => Self {
                caution: Some(caution),
                ..self
            },
        }
    }

    /// The question about a call of `tool` that cannot be taken back.
    pub(crate) fn irreversible(tool: &str, caution: Caution) -> Self {
        Self {
            caution: Some(caution),
            ..Self::new(
                format!("{tool} needs a person's approval: what it does cannot be taken back"),
                AskKind::Irreversible,
            )
        }
    }

    /// The question about a write that cannot be taken back, `reason` says which.
    pub(crate) fn irreversible_write(reason: &str) -> Self {
        Self::new(reason.to_owned(), AskKind::Irreversible)
    }

    /// A question about a file that looks like it holds secrets, which `rule` settles.
    pub(crate) fn secret(reason: String, rule: Option<String>) -> Self {
        Self {
            settled_by: rule,
            ..Self::new(reason, AskKind::Secret)
        }
    }

    /// The question about a call that could send something out after content from outside the
    /// project came into the turn (#72).
    pub fn after_untrusted(reason: String) -> Self {
        Self::new(reason, AskKind::Untrusted)
    }

    /// The question a `PreToolUse` hook puts to the person, with its reason.
    pub fn from_hook(reason: String) -> Self {
        Self::new(reason, AskKind::Hook)
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    pub fn kind(&self) -> AskKind {
        self.kind
    }

    /// The allow rule that would settle the question from now on, when the policy knows a
    /// narrower one than the tool's.
    pub fn settled_by(&self) -> Option<&str> {
        self.settled_by.as_deref()
    }

    /// Claude Code's note on a command that may lose something.
    pub fn caution(&self) -> Option<&Caution> {
        self.caution.as_ref()
    }

    /// Only a person's answer for this call lets it run.
    pub fn is_irreversible(&self) -> bool {
        self.kind == AskKind::Irreversible
    }
}

impl fmt::Display for Ask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

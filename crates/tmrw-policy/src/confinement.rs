//! What the sandbox does with Bash: which commands run in it, and which of them need no approval.

use serde_json::Value;

use crate::bash::{ALWAYS_SANDBOXED, Parsed};
use crate::sandbox::{FilesystemRules, SandboxSettings, TlsTermination};
use crate::units::{Subject, Unit};

/// What Bash does with a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confinement {
    Sandboxed,
    Unsandboxed,
}

/// The sandbox settings, and whether the sandbox can run here.
#[derive(Debug, Clone, Default)]
pub struct SandboxPolicy {
    settings: SandboxSettings,
    /// Set by whoever builds the sandbox: the settings turn it on, this says it can run.
    available: bool,
}

impl SandboxPolicy {
    pub fn enabled(&self) -> bool {
        self.settings.enabled.on()
    }

    pub fn fail_if_unavailable(&self) -> bool {
        self.settings.fail_if_unavailable.on()
    }

    /// `autoAllowBashIfSandboxed`: a sandboxed Bash command needs no approval.
    pub fn auto_allow_bash(&self) -> bool {
        self.settings.auto_allow_bash_if_sandboxed.on()
    }

    /// `allowUnsandboxedCommands`: a call may ask to run outside the sandbox.
    pub fn allow_unsandboxed_commands(&self) -> bool {
        self.settings.allow_unsandboxed_commands
    }

    /// `excludedCommands`, the patterns of the commands that run outside the sandbox.
    pub fn excluded_commands(&self) -> &[String] {
        &self.settings.excluded_commands
    }

    /// `sandbox.credentials`, for the sandbox.
    pub fn credentials(&self) -> tmrw_sandbox::Credentials {
        tmrw_sandbox::Credentials::new(
            self.settings.credentials.clone(),
            self.settings.allow_plaintext_inject,
        )
        .with_aws(self.settings.aws_pairs.clone(), self.settings.sigv4)
    }

    /// `network.tlsTerminate`, when the user's settings turn it on.
    pub fn tls_terminate(&self) -> Option<&TlsTermination> {
        self.settings.tls_terminate.as_ref()
    }

    pub fn filesystem(&self) -> &FilesystemRules {
        &self.settings.filesystem
    }

    /// The entries of the `sandbox` blocks that were left out, each as `` key `entry` is ignored:
    /// why ``: a path the sandbox cannot mount, or a repository loosening the sandbox.
    pub fn unapplied(&self) -> &[String] {
        &self.settings.unapplied
    }

    pub fn allow_all_unix_sockets(&self) -> bool {
        self.settings.allow_all_unix_sockets.on()
    }

    pub fn allow_nested_user_namespaces(&self) -> bool {
        self.settings.allow_nested_user_namespaces.on()
    }

    pub(crate) fn settings(&self) -> &SandboxSettings {
        &self.settings
    }

    pub(crate) fn replace_settings(&mut self, settings: SandboxSettings) {
        self.settings = settings;
    }

    pub(crate) fn set_available(&mut self, available: bool) {
        self.available = available;
    }

    /// The sandbox is on and works: Bash commands run in it unless they are excluded or escape.
    pub(crate) fn active(&self) -> bool {
        self.settings.enabled.on() && self.available
    }

    /// Whether a Bash call runs in the sandbox. A call that sets `dangerouslyDisableSandbox`
    /// leaves it only if the settings let it; `check` then asks for `sandbox_escape`. `parsed` is
    /// the command, when it could be parsed.
    pub(crate) fn bash_run(&self, input: &Value, parsed: Option<&Parsed>) -> Confinement {
        if !self.active() {
            return Confinement::Unsandboxed;
        }
        if self.escape_requested(input) || self.excluded(parsed) {
            return Confinement::Unsandboxed;
        }
        Confinement::Sandboxed
    }

    /// The call asks to run outside the sandbox and the settings allow the request.
    pub(crate) fn escape_requested(&self, input: &Value) -> bool {
        self.active()
            && self.settings.allow_unsandboxed_commands
            && input.get("dangerouslyDisableSandbox") == Some(&Value::Bool(true))
    }

    /// `autoAllowBashIfSandboxed` is on and this Bash call runs in the sandbox.
    pub(crate) fn auto_allows_bash(&self, input: &Value, parsed: Option<&Parsed>) -> bool {
        self.settings.auto_allow_bash_if_sandboxed.on()
            && self.bash_run(input, parsed) == Confinement::Sandboxed
    }

    /// Whether a part of a sandboxed Bash call needs no approval. A command whose meaning
    /// depends on its environment still asks.
    pub(crate) fn vouches_for(&self, unit: &Unit) -> bool {
        match &unit.subject {
            // A redirect is written inside the sandbox, which enforces the paths.
            Subject::Path { .. } => true,
            Subject::Command(command) => {
                !(command.runs("eval")
                    || command.assigns_make_variables()
                    || command.has_unsafe_prefix())
            }
            _ => false,
        }
    }

    /// Every command of the call matches `excludedCommands`, and none has a shape that keeps a
    /// call in the sandbox anyway.
    fn excluded(&self, parsed: Option<&Parsed>) -> bool {
        let Some(parsed) = parsed else {
            return false;
        };
        if self.settings.excluded_commands.is_empty() {
            return false;
        }
        if parsed.has_substitution()
            || parsed.starts_with_flow_keyword()
            || !parsed.redirects().is_empty()
            || parsed.changes_dir()
            || parsed.commands().is_empty()
        {
            return false;
        }
        parsed.commands().iter().all(|found| {
            !found.runs_any(&ALWAYS_SANDBOXED)
                && self
                    .settings
                    .excluded_commands
                    .iter()
                    .any(|pattern| found.matches_deny(pattern))
        })
    }
}

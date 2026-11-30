//! Tool permissions of a session: nobody can answer a prompt yet, so a tool is either allowed
//! up front or refused, as in `claude -p`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;
use tmrw_policy::{
    AskKind, Behavior, Confinement, DENIED_PREFIX, Decision, Mode, NetworkPolicy, Policy,
};
use tmrw_provider::{ToolContent, ToolSpec};
use tmrw_sandbox::{Gate, NotAbsolute, Sandbox, Unavailable, Verdict};
use tmrw_tools::{Bash, Failure, Tool};

use crate::cli::PermissionMode;

/// Where a call that would ask goes unanswered: it tells the model, and the person reading, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// `tmrw -p`: nobody is there.
    Headless,
    /// The terminal client, whose approval dialog is not built yet.
    Terminal,
}

impl Audience {
    /// Ends the sentence that names what would have to be approved.
    fn cannot_ask(self) -> &'static str {
        match self {
            Self::Headless => "headless mode cannot ask",
            Self::Terminal => "tmrw cannot ask for approval yet",
        }
    }
}

/// The rules of `~/.claude/settings.json`, `.claude/settings.json` and
/// `.claude/settings.local.json`, `--allowedTools`, `--disallowedTools` and the permission mode,
/// evaluated by `tmrw-policy` (ADR 0010).
#[derive(Debug, Clone)]
pub struct Permissions {
    policy: Policy,
    sandbox: SandboxState,
    audience: Audience,
}

/// What the `sandbox` settings came to on this machine.
#[derive(Clone)]
enum SandboxState {
    Off,
    On(Arc<Sandbox>),
    Unavailable(String),
}

impl std::fmt::Debug for SandboxState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("Off"),
            Self::On(_) => f.write_str("On"),
            Self::Unavailable(reason) => f.debug_tuple("Unavailable").field(reason).finish(),
        }
    }
}

/// The proxy asks the policy about each host. Nobody can answer a prompt yet, so a host that needs
/// one is refused, and the refusal reaches the model with the command's output.
struct PolicyGate(NetworkPolicy, Audience);

impl Gate for PolicyGate {
    fn check(&self, host: &str, port: u16) -> Verdict {
        match self.0.check(host, port) {
            Decision::Allow => Verdict::Allow,
            Decision::Deny(reason) => Verdict::Deny(reason),
            Decision::Ask(ask) => {
                Verdict::Deny(format!("{ask}, and {} for it", self.1.cannot_ask()))
            }
        }
    }
}

impl Permissions {
    /// Reads the settings files of Claude Code: the user one from `$CLAUDE_CONFIG_DIR` or
    /// `~/.claude`, the others from `cwd`.
    pub fn new(
        mode: PermissionMode,
        allowed: &[String],
        disallowed: &[String],
        cwd: &Path,
        audience: Audience,
    ) -> Self {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        let mut policy = Policy::new(policy_mode(mode), cwd, home.as_deref());
        let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".claude")));
        if let Some(config_dir) = &config_dir {
            policy.load_settings(config_dir);
        }
        // The output files of background commands: the model reads them with `Read`.
        policy.add_read_directory(&tmrw_tools::scratch_dir());
        let mut permissions = Self::with_flags(policy, allowed, disallowed, audience);
        permissions.start_sandbox(cwd, home.as_deref(), config_dir.as_deref());
        permissions
    }

    fn with_flags(
        mut policy: Policy,
        allowed: &[String],
        disallowed: &[String],
        audience: Audience,
    ) -> Self {
        policy.add_rules(Behavior::Allow, allowed);
        policy.add_rules(Behavior::Deny, disallowed);
        Self {
            policy,
            sandbox: SandboxState::Off,
            audience,
        }
    }

    /// Builds the sandbox the settings ask for, if this machine can run it.
    fn start_sandbox(&mut self, cwd: &Path, home: Option<&Path>, config_dir: Option<&Path>) {
        if !self.policy.sandbox().enabled() {
            return;
        }
        self.sandbox = match self
            .sandbox_config(cwd, home, config_dir)
            .map_err(|error| Unavailable(format!("invalid sandbox rule: {error}")))
            .and_then(Sandbox::new)
        {
            Ok(sandbox) => SandboxState::On(Arc::new(sandbox)),
            Err(unavailable) => SandboxState::Unavailable(unavailable.0),
        };
        self.policy
            .set_sandbox_available(matches!(self.sandbox, SandboxState::On(_)));
    }

    /// A rule that is not an absolute path is skipped and the rest of the sandbox stays in force:
    /// refusing the whole configuration would leave Bash unsandboxed when `failIfUnavailable` is
    /// off. Only the working directory, which is no rule, can make the configuration fail.
    fn sandbox_config(
        &self,
        cwd: &Path,
        home: Option<&Path>,
        config_dir: Option<&Path>,
    ) -> Result<tmrw_sandbox::Config, NotAbsolute> {
        let settings = self.policy.sandbox();
        let filesystem = settings.filesystem();
        let gate = Arc::new(PolicyGate(self.policy.network_policy(), self.audience));
        Ok(tmrw_sandbox::Config::new(cwd.to_path_buf(), gate)?
            .write_roots(&absolute_rules(self.policy.working_directories()))?
            .allow_write(&absolute_rules(filesystem.allow_write()))?
            .deny_write(&absolute_rules(filesystem.deny_write()))?
            .deny_read(&absolute_rules(filesystem.deny_read()))?
            .allow_read(&absolute_rules(filesystem.allow_read()))?
            .protect_user_files(
                home.filter(|path| path.is_absolute()),
                config_dir.filter(|path| path.is_absolute()),
            )?
            .filesystem_isolated(filesystem.enforced())
            .allow_unix_sockets(settings.allow_all_unix_sockets())
            .allow_nested_userns(settings.allow_nested_user_namespaces()))
    }

    /// The Bash tool, in the sandbox when the settings ask for it. Without a working sandbox it
    /// runs unsandboxed and a warning goes to `warnings`, unless `failIfUnavailable` says to stop.
    pub fn bash(&self, cwd: PathBuf, warnings: &mut Vec<String>) -> Result<Bash, String> {
        match &self.sandbox {
            SandboxState::Off => Ok(Bash::new(cwd)),
            SandboxState::On(sandbox) => Ok(Bash::sandboxed(cwd, sandbox.clone())),
            SandboxState::Unavailable(reason) if self.policy.sandbox().fail_if_unavailable() => {
                Err(format!(
                    "sandbox.failIfUnavailable is set and the sandbox is unavailable: {reason}"
                ))
            }
            SandboxState::Unavailable(reason) => {
                warnings.push(format!(
                    "the sandbox is unavailable ({reason}); Bash commands run without it"
                ));
                Ok(Bash::new(cwd))
            }
        }
    }

    /// The hosts `WebSearch` leaves out of its results.
    pub fn blocked_search_domains(&self) -> Vec<String> {
        self.policy.blocked_search_domains()
    }

    /// `Ok` lets the call run; `Err` is the content of the refusing `tool_result`. Nobody can
    /// answer a prompt yet, so what would ask is refused as well.
    pub fn check(&self, tool: &str, input: &Value) -> Result<(), String> {
        let cannot_ask = self.audience.cannot_ask();
        match self.policy.check(tool, input) {
            Decision::Allow => Ok(()),
            Decision::Deny(reason) => Err(format!("{DENIED_PREFIX} {reason}.")),
            Decision::Ask(ask) if ask.kind() == AskKind::SandboxEscape => Err(format!(
                "{DENIED_PREFIX} {ask}, and {cannot_ask}. No flag grants \
                 sandbox_escape: run the command without dangerouslyDisableSandbox."
            )),
            Decision::Ask(ask) => Err(format!(
                "{DENIED_PREFIX} {ask}, and {cannot_ask}. \
                 Allow it with --allowedTools or --permission-mode bypassPermissions."
            )),
        }
    }
}

impl Permissions {
    /// [`Permissions::check`], then the input the tool runs with: Bash gets
    /// `dangerouslyDisableSandbox` set from the policy, so that an excluded command leaves the
    /// sandbox and a request the settings do not allow is ignored.
    fn admit(&self, tool: &str, mut input: Value) -> Result<Value, String> {
        self.check(tool, &input)?;
        if tool == "Bash"
            && self.policy.sandbox_active()
            && let Some(fields) = input.as_object().map(|_| self.policy.bash_run(&input))
        {
            input["dangerouslyDisableSandbox"] = Value::Bool(fields == Confinement::Unsandboxed);
        }
        Ok(input)
    }
}

/// `manual` is Claude Code's name for `default`; `auto` has no classifier yet, so it asks.
fn policy_mode(mode: PermissionMode) -> Mode {
    match mode {
        PermissionMode::Default | PermissionMode::Manual | PermissionMode::Auto => Mode::Default,
        PermissionMode::AcceptEdits => Mode::AcceptEdits,
        PermissionMode::BypassPermissions => Mode::BypassPermissions,
        PermissionMode::DontAsk => Mode::DontAsk,
        PermissionMode::Plan => Mode::Plan,
    }
}

/// Wraps a tool so that every call goes through [`Permissions::check`].
pub struct Guarded {
    inner: Box<dyn Tool>,
    permissions: Permissions,
}

impl Guarded {
    pub fn new(inner: impl Tool + 'static, permissions: &Permissions) -> Self {
        Self {
            inner: Box::new(inner),
            permissions: permissions.clone(),
        }
    }
}

impl Tool for Guarded {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn concurrent(&self) -> bool {
        self.inner.concurrent()
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.call_content(input)
                .await
                .map(|content| content.text())
                .map_err(|failure| failure.into_content().text())
        })
    }

    /// A refusal is a [`Failure::denied`]: the event says so, and nobody reads the text for it.
    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        let name = self.inner.spec().name;
        match self.permissions.admit(&name, input) {
            Ok(input) => {
                let call = self.inner.call_content(input);
                Box::pin(async move {
                    match call.await {
                        // A command the sandbox kept off the network is a refused request.
                        Err(failure)
                            if name == "Bash"
                                && failure
                                    .content()
                                    .text()
                                    .contains(tmrw_sandbox::NETWORK_REFUSED) =>
                        {
                            Err(Failure::denied(format!(
                                "{DENIED_PREFIX} {}",
                                failure.content().text()
                            )))
                        }
                        other => other,
                    }
                })
            }
            Err(refusal) => Box::pin(async move { Err(Failure::denied(refusal)) }),
        }
    }
}

/// The absolute paths of a list of sandbox rules. A relative one is dropped, as it always was.
fn absolute_rules(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|path| path.is_absolute())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const CWD: &str = "/work/app";

    /// Without the settings files of the machine running the tests.
    fn permissions(mode: PermissionMode, allow: &[&str], deny: &[&str]) -> Permissions {
        let owned = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let policy = Policy::new(policy_mode(mode), Path::new(CWD), None);
        Permissions::with_flags(policy, &owned(allow), &owned(deny), Audience::Headless)
    }

    fn bash(command: &str) -> Value {
        json!({ "command": command })
    }

    #[test]
    fn default_mode_reads_the_working_directory_and_refuses_the_rest() {
        let p = permissions(PermissionMode::Default, &[], &[]);
        assert!(p.check("Read", &json!({ "file_path": "a.txt" })).is_ok());
        assert!(p.check("Glob", &json!({ "pattern": "*.rs" })).is_ok());
        assert!(p.check("Grep", &json!({ "pattern": "x" })).is_ok());
        let refusal = p.check("Bash", &bash("ls")).unwrap_err();
        assert!(refusal.starts_with(DENIED_PREFIX), "{refusal}");
        assert!(refusal.contains("cannot ask"), "{refusal}");
        assert!(
            p.check("Read", &json!({ "file_path": "/etc/passwd" }))
                .is_err()
        );
    }

    #[test]
    fn allowed_tools_open_a_tool_or_a_command_prefix() {
        let p = permissions(PermissionMode::Default, &["Bash(git log:*)"], &[]);
        assert!(p.check("Bash", &bash("git log")).is_ok());
        assert!(p.check("Bash", &bash("git log --oneline -3")).is_ok());
        assert!(p.check("Bash", &bash("git logger")).is_err());
        assert!(p.check("Bash", &bash("git push")).is_err());
        assert!(p.check("Bash", &bash("git log && rm -rf x")).is_err());
        assert!(p.check("Bash", &bash("git log $(rm x)")).is_err());
        assert!(p.check("Bash", &bash("git log `rm x`")).is_err());
        assert!(p.check("Bash", &bash("git log | sh")).is_err());
        let whole = permissions(PermissionMode::Default, &["Bash"], &[]);
        assert!(whole.check("Bash", &bash("anything")).is_ok());
    }

    #[test]
    fn allowed_tools_split_on_commas_and_spaces_outside_parentheses() {
        let p = permissions(
            PermissionMode::Default,
            &["Bash(git log:*), Bash(npm run *) Edit"],
            &[],
        );
        assert!(p.check("Bash", &bash("git log")).is_ok());
        assert!(p.check("Bash", &bash("npm run build")).is_ok());
        assert!(p.check("Edit", &json!({ "file_path": "a" })).is_ok());
    }

    #[test]
    fn wildcards_match_inside_a_command() {
        let p = permissions(PermissionMode::Default, &["Bash(npm run *)"], &[]);
        assert!(p.check("Bash", &bash("npm run build")).is_ok());
        assert!(p.check("Bash", &bash("npm install")).is_err());
        let exact = permissions(PermissionMode::Default, &["Bash(make test)"], &[]);
        assert!(exact.check("Bash", &bash("make test")).is_ok());
        assert!(exact.check("Bash", &bash("make test2")).is_err());
    }

    #[test]
    fn disallowed_tools_win_over_every_mode_and_allow_rule() {
        let p = permissions(
            PermissionMode::BypassPermissions,
            &["Bash"],
            &["Bash(rm:*)", "Read"],
        );
        assert!(p.check("Bash", &bash("ls")).is_ok());
        let refusal = p.check("Bash", &bash("rm -rf x")).unwrap_err();
        assert!(refusal.contains("Bash(rm:*)"), "{refusal}");
        assert!(p.check("Bash", &bash("ls && rm -rf x")).is_err());
        assert!(p.check("Read", &json!({ "file_path": "a" })).is_err());
    }

    #[test]
    fn an_unevaluable_rule_denies_the_tool_in_deny_and_allows_nothing_in_allow() {
        let deny = permissions(PermissionMode::BypassPermissions, &[], &["Read(a/[)"]);
        assert!(deny.check("Read", &json!({ "file_path": "a" })).is_err());
        assert!(deny.check("Bash", &bash("ls")).is_ok());
        let allow = permissions(PermissionMode::Default, &["Read(a/[)"], &[]);
        assert!(
            allow
                .check("Read", &json!({ "file_path": "/etc/passwd" }))
                .is_err()
        );
    }

    #[test]
    fn accept_edits_allows_edits_but_not_bash() {
        let p = permissions(PermissionMode::AcceptEdits, &[], &[]);
        assert!(p.check("Edit", &json!({ "file_path": "a" })).is_ok());
        assert!(p.check("Write", &json!({ "file_path": "a" })).is_ok());
        assert!(p.check("Bash", &bash("touch a")).is_err());
        let opened = permissions(PermissionMode::AcceptEdits, &["Bash(touch:*)"], &[]);
        assert!(opened.check("Bash", &bash("touch a")).is_ok());
    }

    #[test]
    fn bypass_allows_every_tool_and_the_other_modes_ask() {
        let bypass = permissions(PermissionMode::BypassPermissions, &[], &[]);
        assert!(bypass.check("Bash", &bash("rm x")).is_ok());
        for mode in [
            PermissionMode::Plan,
            PermissionMode::DontAsk,
            PermissionMode::Auto,
            PermissionMode::Manual,
        ] {
            let p = permissions(mode, &[], &[]);
            assert!(p.check("Bash", &bash("ls")).is_err(), "{mode:?}");
            assert!(
                p.check("Edit", &json!({ "file_path": "a" })).is_err(),
                "{mode:?}"
            );
        }
    }

    /// A policy whose sandbox is on and whose rules are anchored on a relative directory, so
    /// that `out` and `secret` come out relative.
    fn with_relative_rules() -> Permissions {
        let mut policy = Policy::new(policy_mode(PermissionMode::Default), Path::new(CWD), None);
        let settings = json!({ "sandbox": {
            "enabled": true,
            "failIfUnavailable": false,
            "filesystem": {
                "allowWrite": ["out", "/abs/out"],
                "denyWrite": ["secret"],
                "denyRead": ["secret"],
                "allowRead": ["docs"],
            },
        }});
        policy
            .add_settings(
                tmrw_policy::Source::Project,
                Path::new("relative"),
                &settings.to_string(),
            )
            .unwrap();
        Permissions::with_flags(policy, &[], &[], Audience::Headless)
    }

    #[test]
    fn a_relative_sandbox_rule_is_skipped_and_the_configuration_stays_valid() {
        let p = with_relative_rules();
        let settings = p.policy.sandbox();
        let filesystem = settings.filesystem();
        assert!(
            filesystem
                .allow_write()
                .iter()
                .any(|path| path.is_relative())
        );
        assert!(filesystem.deny_read().iter().all(|path| path.is_relative()));
        assert!(
            p.sandbox_config(Path::new(CWD), None, None).is_ok(),
            "a relative rule must not refuse the configuration"
        );
        let relative_user_files = p.sandbox_config(
            Path::new(CWD),
            Some(Path::new("home")),
            Some(Path::new("home/.claude")),
        );
        assert!(relative_user_files.is_ok());
    }

    #[test]
    fn a_relative_sandbox_rule_does_not_make_the_sandbox_unavailable() {
        let mut p = with_relative_rules();
        p.start_sandbox(Path::new(CWD), None, None);
        // Without `bwrap` on the machine the sandbox is unavailable for that reason only.
        if let SandboxState::Unavailable(reason) = &p.sandbox {
            assert!(!reason.contains("invalid sandbox rule"), "{reason}");
        }
    }
}

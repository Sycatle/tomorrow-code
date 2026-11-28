//! Tool permissions for a headless run: nobody can answer a prompt, so a tool is either allowed
//! up front or refused, as in `claude -p`.

use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use serde_json::Value;
use tmrw_policy::{Behavior, Decision, Mode, Policy};
use tmrw_provider::ToolSpec;
use tmrw_tools::Tool;

use crate::cli::PermissionMode;

/// Start of the `tool_result` of a refused call; the run loop recognizes refusals by it.
pub const DENIED_PREFIX: &str = "Permission denied:";

/// The rules of `~/.claude/settings.json`, `.claude/settings.json` and
/// `.claude/settings.local.json`, `--allowedTools`, `--disallowedTools` and the permission mode,
/// evaluated by `tmrw-policy` (ADR 0010).
#[derive(Debug, Clone)]
pub struct Permissions {
    policy: Policy,
}

impl Permissions {
    /// Reads the settings files of Claude Code: the user one from `$CLAUDE_CONFIG_DIR` or
    /// `~/.claude`, the others from `cwd`.
    pub fn new(
        mode: PermissionMode,
        allowed: &[String],
        disallowed: &[String],
        cwd: &Path,
    ) -> Self {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        let mut policy = Policy::new(policy_mode(mode), cwd, home.as_deref());
        let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".claude")));
        if let Some(config_dir) = config_dir {
            policy.load_settings(&config_dir);
        }
        Self::with_flags(policy, allowed, disallowed)
    }

    fn with_flags(mut policy: Policy, allowed: &[String], disallowed: &[String]) -> Self {
        policy.add_rules(Behavior::Allow, allowed);
        policy.add_rules(Behavior::Deny, disallowed);
        Self { policy }
    }

    /// `Ok` lets the call run; `Err` is the content of the refusing `tool_result`. Nobody can
    /// answer a prompt in a headless run, so what would ask is refused as well.
    pub fn check(&self, tool: &str, input: &Value) -> Result<(), String> {
        match self.policy.check(tool, input) {
            Decision::Allow => Ok(()),
            Decision::Deny(reason) => Err(format!("{DENIED_PREFIX} {reason}.")),
            Decision::Ask(reason) => Err(format!(
                "{DENIED_PREFIX} {reason}, and headless mode cannot ask. \
                 Allow it with --allowedTools or --permission-mode bypassPermissions."
            )),
        }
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

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        match self.permissions.check(&self.inner.spec().name, &input) {
            Ok(()) => self.inner.call(input),
            Err(refusal) => Box::pin(async move { Err(refusal) }),
        }
    }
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
        Permissions::with_flags(policy, &owned(allow), &owned(deny))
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
}

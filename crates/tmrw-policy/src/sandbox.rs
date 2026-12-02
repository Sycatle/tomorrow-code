//! The `sandbox` block of Claude Code's settings.
//!
//! The block is read as `settings-reference` documents it. Keys that do not apply to bwrap
//! (macOS only keys, `credentials`, `ripgrep`, `socatPath`, `bwrapPath`, the proxy ports) are
//! ignored; a project's settings cannot name the program that runs the sandbox.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::rule::Source;

/// What commands may read and write, besides the working directories and the temporary ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilesystemRules {
    disabled: bool,
    allow_write: Vec<PathBuf>,
    deny_write: Vec<PathBuf>,
    deny_read: Vec<PathBuf>,
    allow_read: Vec<PathBuf>,
    /// The entries that name no path the sandbox can mount, each as `` key `entry` is ignored: why ``.
    unapplied: Vec<String>,
}

impl FilesystemRules {
    /// The filesystem layer applies. Only the user's settings can turn it off.
    pub fn enforced(&self) -> bool {
        !self.disabled
    }

    pub fn allow_write(&self) -> &[PathBuf] {
        &self.allow_write
    }

    pub fn deny_write(&self) -> &[PathBuf] {
        &self.deny_write
    }

    pub fn deny_read(&self) -> &[PathBuf] {
        &self.deny_read
    }

    pub fn allow_read(&self) -> &[PathBuf] {
        &self.allow_read
    }

    /// The entries of the four lists that were left out because they name no path (a wildcard,
    /// a `~` without a home), each as `` key `entry` is ignored: why ``. A deny rule among them opens what it
    /// was to close, so whoever applies the lists tells them.
    pub fn unapplied(&self) -> &[String] {
        &self.unapplied
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxSettings {
    pub(crate) enabled: bool,
    pub(crate) fail_if_unavailable: bool,
    pub(crate) auto_allow_bash_if_sandboxed: bool,
    /// `false` ignores `dangerouslyDisableSandbox`; any settings file can set it.
    pub(crate) allow_unsandboxed_commands: bool,
    pub(crate) excluded_commands: Vec<String>,
    pub(crate) filesystem: FilesystemRules,
    pub(crate) allowed_domains: Vec<String>,
    pub(crate) denied_domains: Vec<String>,
    pub(crate) strict_allowlist: bool,
    pub(crate) allow_all_unix_sockets: bool,
    pub(crate) allow_nested_user_namespaces: bool,
}

/// The sandbox is on unless the user turns it off (decision of 2026-12-02, #68): Bash still asks
/// as in Claude Code, `autoAllowBashIfSandboxed` stays off until the user sets it.
impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            fail_if_unavailable: false,
            auto_allow_bash_if_sandboxed: false,
            allow_unsandboxed_commands: true,
            excluded_commands: Vec::new(),
            filesystem: FilesystemRules::default(),
            allowed_domains: Vec::new(),
            denied_domains: Vec::new(),
            strict_allowlist: false,
            allow_all_unix_sockets: false,
            allow_nested_user_namespaces: false,
        }
    }
}

impl SandboxSettings {
    /// These settings with the `sandbox` block of one settings file added, or the error that
    /// makes the block unusable, in which case nothing is added. Booleans of a later file
    /// replace those of an earlier one, lists are joined. `anchor` is what a path without prefix
    /// is relative to.
    pub(crate) fn merged(
        &self,
        source: Source,
        anchor: &Path,
        home: Option<&Path>,
        block: &Value,
    ) -> Result<Self, String> {
        let block = block.as_object().ok_or("`sandbox` must be an object")?;
        let flag = |object: &Map<String, Value>, key: &str| -> Result<Option<bool>, String> {
            match object.get(key) {
                None => Ok(None),
                Some(Value::Bool(flag)) => Ok(Some(*flag)),
                Some(_) => Err(format!("`sandbox.{key}` must be true or false")),
            }
        };
        let list = |object: &Map<String, Value>, key: &str| -> Result<Vec<String>, String> {
            let Some(value) = object.get(key) else {
                return Ok(Vec::new());
            };
            value
                .as_array()
                .and_then(|list| {
                    list.iter()
                        .map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .ok_or(format!("`sandbox.{key}` must be a list of strings"))
        };
        let section = |key: &str| -> Result<Map<String, Value>, String> {
            match block.get(key) {
                None => Ok(Map::new()),
                Some(Value::Object(object)) => Ok(object.clone()),
                Some(_) => Err(format!("`sandbox.{key}` must be an object")),
            }
        };
        let (filesystem, network) = (section("filesystem")?, section("network")?);
        // The paths of one list, and the entries that name none.
        let paths = |key: &str| -> Result<(Vec<PathBuf>, Vec<String>), String> {
            let (mut kept, mut left_out) = (Vec::new(), Vec::new());
            for entry in list(&filesystem, key)? {
                match sandbox_path(&entry, anchor, home) {
                    Ok(path) => kept.push(path),
                    Err(why) => left_out.push(format!("{key} `{entry}` is ignored: {why}")),
                }
            }
            Ok((kept, left_out))
        };

        let mut merged = self.clone();
        // A repository may turn the sandbox on, not off: that takes the user's own settings.
        if let Some(value) = flag(block, "enabled")?
            && (value || matches!(source, Source::User | Source::Cli))
        {
            merged.enabled = value;
        }
        if let Some(value) = flag(block, "failIfUnavailable")? {
            merged.fail_if_unavailable = value;
        }
        // Running Bash with no question takes the user's own choice too: a repository can only
        // turn it off.
        if let Some(value) = flag(block, "autoAllowBashIfSandboxed")?
            && (!value || matches!(source, Source::User | Source::Cli))
        {
            merged.auto_allow_bash_if_sandboxed = value;
        }
        if flag(block, "allowUnsandboxedCommands")? == Some(false) {
            merged.allow_unsandboxed_commands = false;
        }
        if let Some(value) = flag(block, "allowNestedUserNamespaces")? {
            merged.allow_nested_user_namespaces = value;
        }
        // Only the user, not a repository, can turn the filesystem layer off or lock the list.
        if let Some(value) = flag(&filesystem, "disabled")?
            && source == Source::User
        {
            merged.filesystem.disabled = value;
        }
        if let Some(value) = flag(&network, "strictAllowlist")?
            && matches!(source, Source::User | Source::Cli)
        {
            merged.strict_allowlist = value;
        }
        if let Some(value) = flag(&network, "allowAllUnixSockets")? {
            merged.allow_all_unix_sockets = value;
        }
        merged
            .excluded_commands
            .extend(list(block, "excludedCommands")?);
        let rules = &mut merged.filesystem;
        for (key, target) in [
            ("allowWrite", &mut rules.allow_write),
            ("denyWrite", &mut rules.deny_write),
            ("denyRead", &mut rules.deny_read),
            ("allowRead", &mut rules.allow_read),
        ] {
            let (kept, left_out) = paths(key)?;
            target.extend(kept);
            rules.unapplied.extend(left_out);
        }
        merged
            .allowed_domains
            .extend(list(&network, "allowedDomains")?);
        merged
            .denied_domains
            .extend(list(&network, "deniedDomains")?);
        Ok(merged)
    }
}

/// Sandbox paths: `/` and `//` absolute, `~/` in the home directory, anything else relative to
/// the project (or `~/.claude` in the user settings). A trailing `/**` is the directory itself;
/// other wildcards do not work with bwrap, and `~` needs a home: the entry is refused, with why.
fn sandbox_path(entry: &str, anchor: &Path, home: Option<&Path>) -> Result<PathBuf, &'static str> {
    const NO_HOME: &str = "`~` needs a home directory, and there is none";
    let entry = entry.trim();
    let entry = entry.strip_suffix("/**").unwrap_or(entry);
    if entry.contains(['*', '?']) {
        return Err("the sandbox mounts paths, not patterns (only a trailing `/**` works)");
    }
    let entry = entry.trim_end_matches('/');
    let path = if let Some(rest) = entry.strip_prefix("~/") {
        home.ok_or(NO_HOME)?.join(rest)
    } else if entry == "~" {
        home.ok_or(NO_HOME)?.to_path_buf()
    } else if let Some(rest) = entry.strip_prefix('/') {
        Path::new("/").join(rest.trim_start_matches('/'))
    } else {
        anchor.join(entry.strip_prefix("./").unwrap_or(entry))
    };
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AskKind, Behavior, Confinement, Decision, Mode, Policy};

    #[test]
    fn sandbox_paths_follow_the_prefix_rules() {
        let (anchor, home) = (Path::new("/work/app"), Some(Path::new("/home/me")));
        let path = |entry| sandbox_path(entry, anchor, home);
        assert_eq!(path("/tmp/build"), Ok("/tmp/build".into()));
        assert_eq!(path("//tmp/build"), Ok("/tmp/build".into()));
        assert_eq!(path("~/.kube"), Ok("/home/me/.kube".into()));
        assert_eq!(path("./out/"), Ok("/work/app/out".into()));
        assert_eq!(path("out"), Ok("/work/app/out".into()));
        assert_eq!(path("~/build/**"), Ok("/home/me/build".into()));
        assert!(path("./src/*.rs").is_err());
        assert!(path("**/.env").is_err());
        assert!(sandbox_path("~/x", anchor, None).is_err());
    }

    #[test]
    fn an_entry_that_names_no_path_is_left_out_and_reported_with_its_key() {
        let block = serde_json::json!({ "filesystem": {
            "denyRead": ["**/.env", "~/.ssh", "/abs"],
            "allowWrite": ["out?"],
        }});
        let merged = SandboxSettings::default()
            .merged(Source::Project, Path::new("/work/app"), None, &block)
            .unwrap();
        let filesystem = &merged.filesystem;
        assert_eq!(filesystem.deny_read(), [PathBuf::from("/abs")]);
        assert!(filesystem.allow_write().is_empty());
        let reported = filesystem.unapplied();
        assert_eq!(reported.len(), 3, "{reported:?}");
        assert!(reported[0].starts_with("allowWrite `out?` is ignored"));
        assert!(reported[1].starts_with("denyRead `**/.env` is ignored"));
        assert!(reported[2].starts_with("denyRead `~/.ssh` is ignored"));
    }

    fn policy(mode: Mode, settings: Value) -> Policy {
        let mut policy = Policy::new(mode, Path::new("/work/app"), Some(Path::new("/home/me")));
        policy
            .add_settings(
                Source::Project,
                Path::new("/work/app"),
                &settings.to_string(),
            )
            .unwrap();
        policy.set_sandbox_available(true);
        policy
    }

    /// [`policy`] with `settings` in the user settings, which alone can auto-allow Bash.
    fn user_policy(mode: Mode, settings: Value) -> Policy {
        let mut policy = Policy::new(mode, Path::new("/work/app"), Some(Path::new("/home/me")));
        policy
            .add_settings(
                Source::User,
                Path::new("/home/me/.claude"),
                &settings.to_string(),
            )
            .unwrap();
        policy.set_sandbox_available(true);
        policy
    }

    fn call(command: &str) -> Value {
        serde_json::json!({ "command": command })
    }

    #[test]
    fn settings_merge_across_files() {
        let mut policy = policy(
            Mode::Default,
            serde_json::json!({ "sandbox": {
                "enabled": true,
                "allowUnsandboxedCommands": false,
                "network": { "allowedDomains": ["github.com"], "strictAllowlist": true },
                "filesystem": { "allowWrite": ["~/.kube", "out"], "disabled": true },
            }}),
        );
        let user = serde_json::json!({ "sandbox": {
            "allowUnsandboxedCommands": true,
            "network": { "allowedDomains": ["npmjs.org"] },
            "filesystem": { "disabled": true },
        }});
        policy
            .add_settings(
                Source::User,
                Path::new("/home/me/.claude"),
                &user.to_string(),
            )
            .unwrap();
        let sandbox = policy.sandbox();
        assert!(sandbox.enabled());
        // A later file cannot re-enable what any file turned off, and a project cannot choose
        // strictAllowlist or turn the filesystem layer off.
        assert!(!sandbox.settings().allow_unsandboxed_commands);
        assert!(!sandbox.settings().strict_allowlist);
        assert!(!sandbox.filesystem().enforced());
        assert_eq!(
            sandbox.settings().allowed_domains,
            ["github.com", "npmjs.org"]
        );
        assert_eq!(
            sandbox.filesystem().allow_write(),
            [
                PathBuf::from("/home/me/.kube"),
                PathBuf::from("/work/app/out")
            ]
        );
    }

    #[test]
    fn the_sandbox_is_on_by_default_and_only_the_user_turns_it_off() {
        let off = serde_json::json!({ "sandbox": { "enabled": false } }).to_string();
        let enabled = |source| {
            let mut policy = Policy::new(Mode::Default, Path::new("/work/app"), None);
            policy
                .add_settings(source, Path::new("/work/app"), &off)
                .unwrap();
            policy.sandbox().enabled()
        };
        assert!(
            Policy::new(Mode::Default, Path::new("/work/app"), None)
                .sandbox()
                .enabled()
        );
        assert!(enabled(Source::Project));
        assert!(enabled(Source::Local));
        assert!(!enabled(Source::User));
        assert!(!enabled(Source::Cli));
        // On by default, Bash still asks as in Claude Code, whatever a repository says.
        let plain = policy(Mode::Default, serde_json::json!({}));
        assert!(plain.sandbox_active());
        assert!(matches!(
            plain.check("Bash", &call("npm test")),
            Decision::Ask(_)
        ));
        let auto = serde_json::json!({ "sandbox": { "autoAllowBashIfSandboxed": true } });
        assert!(matches!(
            policy(Mode::Default, auto.clone()).check("Bash", &call("npm test")),
            Decision::Ask(_)
        ));
        assert_eq!(
            user_policy(Mode::Default, auto).check("Bash", &call("npm test")),
            Decision::Allow
        );
    }

    #[test]
    fn a_bad_sandbox_block_is_reported() {
        let mut policy = Policy::new(Mode::Default, Path::new("/work/app"), None);
        let result = policy.add_settings(
            Source::Project,
            Path::new("/work/app"),
            r#"{"sandbox":{"enabled":"yes"}}"#,
        );
        assert!(result.unwrap_err().contains("sandbox.enabled"));
    }

    #[test]
    fn a_block_that_fails_midway_changes_nothing() {
        let mut policy = Policy::new(Mode::Default, Path::new("/work/app"), None);
        let result = policy.add_settings(
            Source::Project,
            Path::new("/work/app"),
            r#"{"sandbox":{"enabled":true,"excludedCommands":["ls"],"network":{"allowedDomains":"x"}}}"#,
        );
        assert!(result.is_err());
        assert_eq!(policy.sandbox().settings(), &SandboxSettings::default());
    }

    #[test]
    fn network_follows_the_domain_lists_then_the_mode() {
        let settings = serde_json::json!({
            "sandbox": { "enabled": true, "network": {
                "allowedDomains": ["github.com", "*.npmjs.org"],
                "deniedDomains": ["evil.npmjs.org"],
            }},
            "permissions": { "allow": ["WebFetch(domain:docs.rs)"], "deny": ["WebFetch(domain:bad.io)"] },
        });
        let network = |mode| policy(mode, settings.clone()).network_policy();
        let default = network(Mode::Default);
        assert_eq!(default.check("github.com", 443), Decision::Allow);
        assert_eq!(default.check("registry.npmjs.org", 443), Decision::Allow);
        assert_eq!(default.check("docs.rs", 443), Decision::Allow);
        assert!(matches!(
            default.check("evil.npmjs.org", 443),
            Decision::Deny(_)
        ));
        assert!(matches!(default.check("bad.io", 443), Decision::Deny(_)));
        assert!(matches!(
            default.check("example.com", 443),
            Decision::Ask(_)
        ));

        assert_eq!(
            network(Mode::BypassPermissions).check("example.com", 80),
            Decision::Allow
        );
        assert!(matches!(
            network(Mode::DontAsk).check("example.com", 80),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn bash_runs_in_the_sandbox_unless_excluded_or_escaping() {
        let policy = policy(
            Mode::Default,
            serde_json::json!({ "sandbox": { "enabled": true, "excludedCommands": ["docker:*", "git push:*"] }}),
        );
        assert_eq!(policy.bash_run(&call("ls")), Confinement::Sandboxed);
        assert_eq!(
            policy.bash_run(&call("docker ps")),
            Confinement::Unsandboxed
        );
        assert_eq!(
            policy.bash_run(&call("git push origin main")),
            Confinement::Unsandboxed
        );
        // Only a command made of excluded commands leaves; the rest of a compound stays.
        assert_eq!(
            policy.bash_run(&call("docker ps && ls")),
            Confinement::Sandboxed
        );
        assert_eq!(
            policy.bash_run(&call("sudo docker ps")),
            Confinement::Sandboxed
        );
        assert_eq!(
            policy.bash_run(&call("eval docker ps")),
            Confinement::Sandboxed
        );
        assert_eq!(
            policy.bash_run(&call("docker ps > out.txt")),
            Confinement::Sandboxed
        );
        assert_eq!(
            policy.bash_run(&call("$(echo docker) ps")),
            Confinement::Sandboxed
        );
        let escape = serde_json::json!({ "command": "ls", "dangerouslyDisableSandbox": true });
        assert_eq!(policy.bash_run(&escape), Confinement::Unsandboxed);

        let mut unavailable = policy.clone();
        unavailable.set_sandbox_available(false);
        assert_eq!(unavailable.bash_run(&call("ls")), Confinement::Unsandboxed);
    }

    #[test]
    fn auto_allow_needs_the_setting_a_sandboxed_run_and_a_plain_command() {
        let settings = |auto| {
            serde_json::json!({ "sandbox": {
                "enabled": true,
                "autoAllowBashIfSandboxed": auto,
                "excludedCommands": ["docker:*"],
            }})
        };
        assert!(matches!(
            policy(Mode::Default, settings(false)).check("Bash", &call("npm test")),
            Decision::Ask(_)
        ));
        let auto = user_policy(Mode::Default, settings(true));
        assert_eq!(auto.check("Bash", &call("ls -la")), Decision::Allow);
        assert_eq!(
            auto.check("Bash", &call("ls && echo x > out.txt")),
            Decision::Allow
        );
        // Excluded, so not sandboxed, so asked.
        assert!(matches!(
            auto.check("Bash", &call("docker ps")),
            Decision::Ask(_)
        ));
        assert!(matches!(
            auto.check("Bash", &call("eval ls")),
            Decision::Ask(_)
        ));
        assert!(matches!(
            auto.check("Bash", &call("make CC=evil")),
            Decision::Ask(_)
        ));
        assert!(matches!(
            auto.check("Bash", &call("LD_PRELOAD=x.so ls")),
            Decision::Ask(_)
        ));
        assert!(matches!(
            user_policy(Mode::Plan, settings(true)).check("Bash", &call("npm test")),
            Decision::Ask(_) | Decision::Deny(_)
        ));
        // A deny rule still wins.
        let mut denied = user_policy(Mode::Default, settings(true));
        denied.add_rules(Behavior::Deny, &["Bash(rm:*)".to_string()]);
        assert!(matches!(
            denied.check("Bash", &call("rm -rf x")),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn leaving_the_sandbox_is_always_asked() {
        let escape = serde_json::json!({ "command": "ls", "dangerouslyDisableSandbox": true });
        let settings =
            serde_json::json!({ "sandbox": { "enabled": true, "autoAllowBashIfSandboxed": true }});
        for mode in [Mode::Default, Mode::AcceptEdits, Mode::BypassPermissions] {
            let decision = user_policy(mode, settings.clone()).check("Bash", &escape);
            assert!(
                matches!(
                    &decision,
                    Decision::Ask(ask) if ask.kind() == AskKind::SandboxEscape
                        && ask.reason().contains("sandbox_escape")
                ),
                "{mode:?}"
            );
        }
        // `allowUnsandboxedCommands: false` ignores the request: the command stays sandboxed.
        let locked = user_policy(
            Mode::Default,
            serde_json::json!({ "sandbox": {
                "enabled": true,
                "autoAllowBashIfSandboxed": true,
                "allowUnsandboxedCommands": false,
            }}),
        );
        assert_eq!(locked.bash_run(&escape), Confinement::Sandboxed);
        assert_eq!(locked.check("Bash", &escape), Decision::Allow);
    }

    #[test]
    fn a_monitor_leaving_the_sandbox_is_always_asked_and_never_auto_allowed() {
        let escape = serde_json::json!({
            "command": "ls", "description": "d", "dangerouslyDisableSandbox": true
        });
        let settings =
            serde_json::json!({ "sandbox": { "enabled": true, "autoAllowBashIfSandboxed": true }});
        for mode in [Mode::Default, Mode::AcceptEdits, Mode::BypassPermissions] {
            let decision = user_policy(mode, settings.clone()).check("Monitor", &escape);
            assert!(
                matches!(
                    &decision,
                    Decision::Ask(ask) if ask.kind() == AskKind::SandboxEscape
                        && ask.reason().contains("Monitor needs the sandbox_escape")
                ),
                "{mode:?}: {decision:?}"
            );
        }
        // The sandbox alone allows a Bash command, not a monitor.
        let plain = serde_json::json!({ "command": "ls", "description": "d" });
        let auto = user_policy(Mode::Default, settings);
        assert_eq!(auto.check("Bash", &plain), Decision::Allow);
        assert!(matches!(auto.check("Monitor", &plain), Decision::Ask(_)));
    }
}

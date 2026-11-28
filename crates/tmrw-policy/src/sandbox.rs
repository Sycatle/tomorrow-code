//! The `sandbox` block of Claude Code's settings, and what it decides about Bash: which commands
//! run in the sandbox, which of them need no approval, and which hosts they may reach.
//!
//! The block is read as `settings-reference` documents it. Keys that do not apply to bwrap
//! (macOS only keys, `credentials`, `ripgrep`, `socatPath`, `bwrapPath`, the proxy ports) are
//! ignored; a project's settings cannot name the program that runs the sandbox.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::bash;
use crate::rule::{Behavior, Source};
use crate::units::{Subject, Unit};
use crate::{Decision, Mode, Policy, web};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxSettings {
    pub enabled: bool,
    pub fail_if_unavailable: bool,
    pub auto_allow_bash_if_sandboxed: bool,
    /// `false` ignores `dangerouslyDisableSandbox`; any settings file can set it.
    pub allow_unsandboxed_commands: bool,
    pub excluded_commands: Vec<String>,
    pub filesystem_disabled: bool,
    pub allow_write: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub allow_read: Vec<PathBuf>,
    pub allowed_domains: Vec<String>,
    pub denied_domains: Vec<String>,
    pub strict_allowlist: bool,
    pub allow_all_unix_sockets: bool,
    pub allow_nested_user_namespaces: bool,
}

impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            fail_if_unavailable: false,
            auto_allow_bash_if_sandboxed: false,
            allow_unsandboxed_commands: true,
            excluded_commands: Vec::new(),
            filesystem_disabled: false,
            allow_write: Vec::new(),
            deny_write: Vec::new(),
            deny_read: Vec::new(),
            allow_read: Vec::new(),
            allowed_domains: Vec::new(),
            denied_domains: Vec::new(),
            strict_allowlist: false,
            allow_all_unix_sockets: false,
            allow_nested_user_namespaces: false,
        }
    }
}

impl SandboxSettings {
    /// Adds the `sandbox` block of one settings file. Booleans of a later file replace those of
    /// an earlier one, lists are joined. `anchor` is what a path without prefix is relative to.
    pub(crate) fn merge(
        &mut self,
        source: Source,
        anchor: &Path,
        home: Option<&Path>,
        block: &Value,
    ) -> Result<(), String> {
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
        let paths = |key: &str| -> Result<Vec<PathBuf>, String> {
            Ok(list(&filesystem, key)?
                .iter()
                .filter_map(|entry| sandbox_path(entry, anchor, home))
                .collect())
        };

        if let Some(value) = flag(block, "enabled")? {
            self.enabled = value;
        }
        if let Some(value) = flag(block, "failIfUnavailable")? {
            self.fail_if_unavailable = value;
        }
        if let Some(value) = flag(block, "autoAllowBashIfSandboxed")? {
            self.auto_allow_bash_if_sandboxed = value;
        }
        if flag(block, "allowUnsandboxedCommands")? == Some(false) {
            self.allow_unsandboxed_commands = false;
        }
        if let Some(value) = flag(block, "allowNestedUserNamespaces")? {
            self.allow_nested_user_namespaces = value;
        }
        // Only the user, not a repository, can turn the filesystem layer off or lock the list.
        if let Some(value) = flag(&filesystem, "disabled")?
            && source == Source::User
        {
            self.filesystem_disabled = value;
        }
        if let Some(value) = flag(&network, "strictAllowlist")?
            && matches!(source, Source::User | Source::Cli)
        {
            self.strict_allowlist = value;
        }
        if let Some(value) = flag(&network, "allowAllUnixSockets")? {
            self.allow_all_unix_sockets = value;
        }
        self.excluded_commands
            .extend(list(block, "excludedCommands")?);
        self.allow_write.extend(paths("allowWrite")?);
        self.deny_write.extend(paths("denyWrite")?);
        self.deny_read.extend(paths("denyRead")?);
        self.allow_read.extend(paths("allowRead")?);
        self.allowed_domains
            .extend(list(&network, "allowedDomains")?);
        self.denied_domains.extend(list(&network, "deniedDomains")?);
        Ok(())
    }
}

/// Sandbox paths: `/` and `//` absolute, `~/` in the home directory, anything else relative to
/// the project (or `~/.claude` in the user settings). A trailing `/**` is the directory itself;
/// other wildcards do not work with bwrap, and the entry is dropped.
fn sandbox_path(entry: &str, anchor: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let entry = entry.trim();
    let entry = entry.strip_suffix("/**").unwrap_or(entry);
    if entry.contains(['*', '?']) {
        return None;
    }
    let entry = entry.trim_end_matches('/');
    let path = if let Some(rest) = entry.strip_prefix("~/") {
        home?.join(rest)
    } else if entry == "~" {
        home?.to_path_buf()
    } else if let Some(rest) = entry.strip_prefix('/') {
        Path::new("/").join(rest.trim_start_matches('/'))
    } else {
        anchor.join(entry.strip_prefix("./").unwrap_or(entry))
    };
    Some(path)
}

/// What Bash does with a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Run {
    Sandboxed,
    Unsandboxed,
}

impl Policy {
    pub fn sandbox(&self) -> &SandboxSettings {
        &self.sandbox
    }

    /// Tells the policy whether the sandbox can run here. Until then, Bash is not sandboxed.
    pub fn set_sandbox_available(&mut self, available: bool) {
        self.sandbox_available = available;
    }

    /// The sandbox is on and works: Bash commands run in it unless they are excluded or escape.
    pub fn sandbox_active(&self) -> bool {
        self.sandbox.enabled && self.sandbox_available
    }

    /// The directories commands may write to besides the temporary ones: the working
    /// directory and the added directories.
    pub fn working_directories(&self) -> &[PathBuf] {
        &self.directories
    }

    /// Whether a Bash call runs in the sandbox. A call that sets `dangerouslyDisableSandbox`
    /// leaves it only if the settings let it; `check` then asks for `sandbox_escape`.
    pub fn bash_run(&self, input: &Value) -> Run {
        if !self.sandbox_active() {
            return Run::Unsandboxed;
        }
        if self.escape_requested(input) || self.excluded(input) {
            return Run::Unsandboxed;
        }
        Run::Sandboxed
    }

    /// The call asks to run outside the sandbox and the settings allow the request.
    pub(crate) fn escape_requested(&self, input: &Value) -> bool {
        self.sandbox_active()
            && self.sandbox.allow_unsandboxed_commands
            && input.get("dangerouslyDisableSandbox") == Some(&Value::Bool(true))
    }

    /// The decision on the `sandbox_escape` permission, which nothing but a human grants.
    pub(crate) fn escape_decision(&self) -> Decision {
        self.prompt("Bash needs the sandbox_escape permission to run outside the sandbox".into())
    }

    /// Whether a sandboxed part of a Bash call needs no approval: `autoAllowBashIfSandboxed`.
    /// Plan mode keeps asking, and so does a command whose meaning depends on its environment.
    pub(crate) fn auto_allowed(&self, tool: &str, input: &Value, unit: &Unit) -> bool {
        let applies = tool == "Bash"
            && self.sandbox.auto_allow_bash_if_sandboxed
            && self.mode != Mode::Plan
            && self.bash_run(input) == Run::Sandboxed;
        if !applies {
            return false;
        }
        match &unit.subject {
            // A redirect is written inside the sandbox, which enforces the paths.
            Subject::Path { .. } => true,
            Subject::Command(command) => {
                let words = |form: &String| {
                    form.split_whitespace()
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                };
                let eval = command
                    .deny_forms
                    .iter()
                    .any(|form| words(form).first().is_some_and(|word| word == "eval"));
                let make = command.deny_forms.iter().any(|form| {
                    let words = words(form);
                    words.first().is_some_and(|word| word == "make")
                        && words.iter().skip(1).any(|word| word.contains('='))
                });
                // A variable set before the command can change which program runs.
                let unsafe_variable = command.allow_forms.len() != command.deny_forms.len();
                !(eval || make || unsafe_variable)
            }
            _ => false,
        }
    }

    /// Every command of the call matches `excludedCommands`, and none has a shape that keeps a
    /// call in the sandbox anyway.
    fn excluded(&self, input: &Value) -> bool {
        let Some(command) = input.get("command").and_then(Value::as_str) else {
            return false;
        };
        if self.sandbox.excluded_commands.is_empty() {
            return false;
        }
        let Some(parsed) = bash::parse(command) else {
            return false;
        };
        let words = |text: &str| {
            text.split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string()
        };
        let always_sandboxed = ["sudo", "eval", "xargs", "cd", "pushd", "popd"];
        let flow = [
            "if", "for", "while", "until", "case", "select", "{", "(", "function",
        ];
        let pieces = command.split([';', '&', '|', '\n']).map(words);
        let shaped = command.contains("$(")
            || command.contains('`')
            || pieces
                .clone()
                .any(|first| flow.contains(&first.as_str()) || first.starts_with('$'))
            || command.contains("<(")
            || command.contains(">(");
        if shaped
            || !parsed.redirects.is_empty()
            || parsed.changes_dir
            || parsed.commands.is_empty()
        {
            return false;
        }
        parsed.commands.iter().all(|found| {
            let sandboxed = found
                .deny_forms
                .iter()
                .any(|form| always_sandboxed.contains(&words(form).as_str()));
            !sandboxed
                && self.sandbox.excluded_commands.iter().any(|pattern| {
                    found
                        .deny_forms
                        .iter()
                        .any(|form| bash::matches(pattern, form))
                })
        })
    }

    /// The `WebFetch(domain:...)` rules of one behavior.
    fn rule_domains(&self, behavior: Behavior) -> Vec<String> {
        self.rules
            .iter()
            .filter(move |rule| rule.behavior == behavior && rule.tool == "WebFetch")
            .filter_map(|rule| rule.specifier.as_deref()?.trim().strip_prefix("domain:"))
            .map(str::to_string)
            .collect()
    }

    /// The domains `WebSearch` must leave out of its results, as the API's `blocked_domains`
    /// writes them: the denied hosts of the sandbox and of the `WebFetch` deny rules, without
    /// port or `*.` (a subdomain is always included). A pattern the API cannot express is left
    /// out. Sorted, so that the tool definition is the same from one request to the next.
    pub fn blocked_search_domains(&self) -> Vec<String> {
        let mut domains = self
            .sandbox
            .denied_domains
            .iter()
            .cloned()
            .chain(self.rule_domains(Behavior::Deny))
            .filter_map(|entry| {
                let entry = entry.trim().to_ascii_lowercase();
                let host = match entry.split_once(':') {
                    Some((host, port)) if !port.contains(':') => host,
                    _ => entry.as_str(),
                };
                let host = host
                    .strip_prefix("*.")
                    .unwrap_or(host)
                    .trim_end_matches('.');
                (!host.is_empty() && !host.contains(['*', '[', ':'])).then(|| host.to_string())
            })
            .collect::<Vec<_>>();
        domains.sort();
        domains.dedup();
        domains
    }

    /// What a sandboxed command may do on the network: `deniedDomains` and `WebFetch` deny rules
    /// refuse, `allowedDomains` and `WebFetch(domain:...)` allow rules let through, and any other
    /// host is a question for the permission mode.
    pub fn network(&self, host: &str, port: u16) -> Decision {
        let host = host
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let rule_domains = |behavior: Behavior| self.rule_domains(behavior);
        let listed = |entries: &[String]| {
            entries
                .iter()
                .any(|entry| entry_matches(entry, &host, port))
        };
        if listed(&self.sandbox.denied_domains) || listed(&rule_domains(Behavior::Deny)) {
            return Decision::Deny(format!("{host} is denied by the sandbox network rules"));
        }
        if listed(&self.sandbox.allowed_domains) || listed(&rule_domains(Behavior::Allow)) {
            return Decision::Allow;
        }
        let reason = format!("{host}:{port} is not in sandbox.network.allowedDomains");
        match (self.sandbox.strict_allowlist, self.mode) {
            (true, _) => Decision::Deny(format!("{reason} and strictAllowlist is on")),
            (false, Mode::BypassPermissions) => Decision::Allow,
            (false, Mode::DontAsk) => Decision::Deny(format!("{reason}; dontAsk mode refuses it")),
            _ => Decision::Ask(reason),
        }
    }
}

/// An `allowedDomains` entry against a target: a domain, wildcard or IP literal, with an
/// optional `:port`. An IPv6 address is written in brackets to carry a port.
fn entry_matches(entry: &str, host: &str, port: u16) -> bool {
    let entry = entry.trim();
    let (pattern, entry_port) = match entry.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((address, tail)) => (address, tail.strip_prefix(':')),
            None => (entry, None),
        },
        None => match entry.split_once(':') {
            // More than one colon without brackets is an address, not a port.
            Some((name, port)) if !port.contains(':') => (name, Some(port)),
            _ => (entry, None),
        },
    };
    let port_ok = entry_port.is_none_or(|expected| expected.parse::<u16>() == Ok(port));
    port_ok && web::domain_matches(pattern, host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_paths_follow_the_prefix_rules() {
        let (anchor, home) = (Path::new("/work/app"), Some(Path::new("/home/me")));
        let path = |entry| sandbox_path(entry, anchor, home);
        assert_eq!(path("/tmp/build"), Some("/tmp/build".into()));
        assert_eq!(path("//tmp/build"), Some("/tmp/build".into()));
        assert_eq!(path("~/.kube"), Some("/home/me/.kube".into()));
        assert_eq!(path("./out/"), Some("/work/app/out".into()));
        assert_eq!(path("out"), Some("/work/app/out".into()));
        assert_eq!(path("~/build/**"), Some("/home/me/build".into()));
        assert_eq!(path("./src/*.rs"), None);
        assert_eq!(sandbox_path("~/x", anchor, None), None);
    }

    #[test]
    fn domain_entries_match_a_host_and_an_optional_port() {
        assert!(entry_matches("github.com", "github.com", 443));
        assert!(entry_matches("github.com:443", "github.com", 443));
        assert!(!entry_matches("github.com:443", "github.com", 80));
        assert!(entry_matches("*.npmjs.org", "registry.npmjs.org", 443));
        assert!(!entry_matches("*.npmjs.org", "npmjs.org", 443));
        assert!(entry_matches("[::1]", "::1", 80));
        assert!(entry_matches("[::1]:443", "::1", 443));
        assert!(!entry_matches("[::1]:443", "::1", 80));
        assert!(entry_matches("127.0.0.2", "127.0.0.2", 8080));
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
        assert!(sandbox.enabled);
        // A later file cannot re-enable what any file turned off, and a project cannot choose
        // strictAllowlist or turn the filesystem layer off.
        assert!(!sandbox.allow_unsandboxed_commands);
        assert!(!sandbox.strict_allowlist);
        assert!(sandbox.filesystem_disabled);
        assert_eq!(sandbox.allowed_domains, ["github.com", "npmjs.org"]);
        assert_eq!(
            sandbox.allow_write,
            [
                PathBuf::from("/home/me/.kube"),
                PathBuf::from("/work/app/out")
            ]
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
    fn network_follows_the_domain_lists_then_the_mode() {
        let settings = serde_json::json!({
            "sandbox": { "enabled": true, "network": {
                "allowedDomains": ["github.com", "*.npmjs.org"],
                "deniedDomains": ["evil.npmjs.org"],
            }},
            "permissions": { "allow": ["WebFetch(domain:docs.rs)"], "deny": ["WebFetch(domain:bad.io)"] },
        });
        let default = policy(Mode::Default, settings.clone());
        assert_eq!(default.network("github.com", 443), Decision::Allow);
        assert_eq!(default.network("registry.npmjs.org", 443), Decision::Allow);
        assert_eq!(default.network("docs.rs", 443), Decision::Allow);
        assert!(matches!(
            default.network("evil.npmjs.org", 443),
            Decision::Deny(_)
        ));
        assert!(matches!(default.network("bad.io", 443), Decision::Deny(_)));
        assert!(matches!(
            default.network("example.com", 443),
            Decision::Ask(_)
        ));

        assert_eq!(
            policy(Mode::BypassPermissions, settings.clone()).network("example.com", 80),
            Decision::Allow
        );
        assert!(matches!(
            policy(Mode::DontAsk, settings).network("example.com", 80),
            Decision::Deny(_)
        ));
    }

    #[test]
    fn bash_runs_in_the_sandbox_unless_excluded_or_escaping() {
        let policy = policy(
            Mode::Default,
            serde_json::json!({ "sandbox": { "enabled": true, "excludedCommands": ["docker:*", "git push:*"] }}),
        );
        assert_eq!(policy.bash_run(&call("ls")), Run::Sandboxed);
        assert_eq!(policy.bash_run(&call("docker ps")), Run::Unsandboxed);
        assert_eq!(
            policy.bash_run(&call("git push origin main")),
            Run::Unsandboxed
        );
        // Only a command made of excluded commands leaves; the rest of a compound stays.
        assert_eq!(policy.bash_run(&call("docker ps && ls")), Run::Sandboxed);
        assert_eq!(policy.bash_run(&call("sudo docker ps")), Run::Sandboxed);
        assert_eq!(policy.bash_run(&call("eval docker ps")), Run::Sandboxed);
        assert_eq!(
            policy.bash_run(&call("docker ps > out.txt")),
            Run::Sandboxed
        );
        assert_eq!(policy.bash_run(&call("$(echo docker) ps")), Run::Sandboxed);
        let escape = serde_json::json!({ "command": "ls", "dangerouslyDisableSandbox": true });
        assert_eq!(policy.bash_run(&escape), Run::Unsandboxed);

        let mut unavailable = policy.clone();
        unavailable.set_sandbox_available(false);
        assert_eq!(unavailable.bash_run(&call("ls")), Run::Unsandboxed);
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
            policy(Mode::Default, settings(false)).check("Bash", &call("ls")),
            Decision::Ask(_)
        ));
        let auto = policy(Mode::Default, settings(true));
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
            policy(Mode::Plan, settings(true)).check("Bash", &call("ls")),
            Decision::Ask(_) | Decision::Deny(_)
        ));
        // A deny rule still wins.
        let mut denied = policy(Mode::Default, settings(true));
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
            let decision = policy(mode, settings.clone()).check("Bash", &escape);
            assert!(
                matches!(&decision, Decision::Ask(reason) if reason.contains("sandbox_escape")),
                "{mode:?}"
            );
        }
        // `allowUnsandboxedCommands: false` ignores the request: the command stays sandboxed.
        let locked = policy(
            Mode::Default,
            serde_json::json!({ "sandbox": {
                "enabled": true,
                "autoAllowBashIfSandboxed": true,
                "allowUnsandboxedCommands": false,
            }}),
        );
        assert_eq!(locked.bash_run(&escape), Run::Sandboxed);
        assert_eq!(locked.check("Bash", &escape), Decision::Allow);
    }
}

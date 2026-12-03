//! The `sandbox` block of Claude Code's settings.
//!
//! The block is read as `settings-reference` documents it. Keys that do not apply to bwrap
//! (macOS only keys, `ripgrep`, `socatPath`, `bwrapPath`, the proxy ports) are
//! ignored; a project's settings cannot name the program that runs the sandbox.
//!
//! A repository can tighten the sandbox, never loosen it (decision of 2026-12-02): turning it
//! off, `excludedCommands`, `allowAllUnixSockets`, `allowNestedUserNamespaces`, `allowWrite` and
//! the like are read from the user's settings alone (`~/.claude`, `~/.config/tmrw`), the same way
//! for both, whatever order the files come in.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use tmrw_sandbox::{
    AwsPair, CredentialEntry, CredentialMode, CredentialTarget, OnNoMatch, Sigv4Shapes,
};

use crate::rule::Source;

/// What commands may read and write, besides the working directories and the temporary ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesystemRules {
    disabled: Switch,
    allow_write: Vec<PathBuf>,
    deny_write: Vec<PathBuf>,
    deny_read: Vec<PathBuf>,
    allow_read: Vec<PathBuf>,
}

impl Default for FilesystemRules {
    fn default() -> Self {
        Self {
            disabled: Switch::off(),
            allow_write: Vec::new(),
            deny_write: Vec::new(),
            deny_read: Vec::new(),
            allow_read: Vec::new(),
        }
    }
}

impl FilesystemRules {
    /// The filesystem layer applies. Only the user's settings can turn it off.
    pub fn enforced(&self) -> bool {
        !self.disabled.on()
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
}

/// `sandbox.network.tlsTerminate`: the proxy ends the TLS of the tunnels to read their requests,
/// with a CA of its own or the one named by `caCertPath` and `caKeyPath`. Read from the user's
/// settings and `--settings` alone, as in Claude Code 2.1.330.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TlsTermination {
    ca: Option<(PathBuf, PathBuf)>,
    exclude_domains: Vec<String>,
    max_tunnels: Option<usize>,
}

impl TlsTermination {
    /// The certificate and key of the CA, when the settings name them; else the proxy makes one.
    pub fn ca(&self) -> Option<(&Path, &Path)> {
        self.ca
            .as_ref()
            .map(|(cert, key)| (cert.as_path(), key.as_path()))
    }

    /// The hosts whose tunnels pass through untouched, as `example.com` or `*.example.com`.
    pub fn exclude_domains(&self) -> &[String] {
        &self.exclude_domains
    }

    /// How many tunnels may be terminated at once.
    pub fn max_tunnels(&self) -> Option<usize> {
        self.max_tunnels
    }

    /// The `tlsTerminate` object of `network`, or the message of Claude Code that refuses it.
    fn read(
        network: &Map<String, Value>,
        anchor: &Path,
        home: Option<&Path>,
    ) -> Result<Option<Self>, String> {
        let Some(block) = network.get("tlsTerminate") else {
            return Ok(None);
        };
        let block = match block {
            Value::Bool(false) | Value::Null => return Ok(None),
            Value::Bool(true) => return Ok(Some(Self::default())),
            Value::Object(block) => block,
            _ => return Err("tlsTerminate must be an object".to_owned()),
        };
        if network.contains_key("mitmProxy") {
            return Err("tlsTerminate and mitmProxy cannot be used together".to_owned());
        }
        let path = |key: &str| -> Result<Option<PathBuf>, String> {
            match block.get(key) {
                None => Ok(None),
                Some(Value::String(entry)) => sandbox_path(entry, anchor, home)
                    .map(Some)
                    .map_err(|why| format!("tlsTerminate: {key} `{entry}`: {why}")),
                Some(_) => Err(format!("tlsTerminate: {key} must be a string")),
            }
        };
        let ca = match (path("caCertPath")?, path("caKeyPath")?) {
            (Some(cert), Some(key)) => Some((cert, key)),
            (None, None) => None,
            _ => {
                return Err(
                    "tlsTerminate: caCertPath and caKeyPath must be provided together".to_owned(),
                );
            }
        };
        let exclude_domains = match block.get("excludeDomains") {
            None => Vec::new(),
            Some(value) => value
                .as_array()
                .and_then(|list| {
                    list.iter()
                        .map(|v| v.as_str().map(|host| host.to_ascii_lowercase()))
                        .collect()
                })
                .ok_or("tlsTerminate: excludeDomains must be a list of strings")?,
        };
        let max_tunnels = match block.get("maxTunnels") {
            None => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|max| *max > 0)
                    .and_then(|max| usize::try_from(max).ok())
                    .ok_or("tlsTerminate: maxTunnels must be a positive integer")?,
            ),
        };
        Ok(Some(Self {
            ca,
            exclude_domains,
            max_tunnels,
        }))
    }
}

/// A switch of the sandbox that a repository can only set to its safe value. The other value
/// takes the user's own settings, and a repository's safe value holds over it: a later user file
/// cannot undo what a project tightened, nor a project what the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Switch {
    safe: bool,
    default: bool,
    /// The value of the user's settings, the last one read.
    user: Option<bool>,
    /// A repository set the safe value.
    tightened: bool,
}

/// What became of the value a settings file gave a [`Switch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
enum Setting {
    Applied,
    /// A repository's value that would loosen the sandbox, left out.
    Loosening,
}

impl Switch {
    /// Off unless the user turns it on; a repository can only keep it off.
    const fn off() -> Self {
        Self::new(false, false)
    }

    /// On unless the user turns it off; a repository can only keep it on.
    const fn on_by_default() -> Self {
        Self::new(true, true)
    }

    /// Off unless turned on, which a repository can do too: on is the safe value.
    const fn tightening() -> Self {
        Self::new(true, false)
    }

    const fn new(safe: bool, default: bool) -> Self {
        Self {
            safe,
            default,
            user: None,
            tightened: false,
        }
    }

    pub(crate) fn on(&self) -> bool {
        match self.tightened {
            true => self.safe,
            false => self.user.unwrap_or(self.default),
        }
    }

    /// Sets the value `source` gives, unless it is a repository loosening the sandbox.
    fn set(&mut self, source: Source, value: bool) -> Setting {
        if source.loosens_sandbox() {
            self.user = Some(value);
        } else if value == self.safe {
            self.tightened = true;
        } else {
            return Setting::Loosening;
        }
        Setting::Applied
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxSettings {
    pub(crate) enabled: Switch,
    pub(crate) fail_if_unavailable: Switch,
    pub(crate) auto_allow_bash_if_sandboxed: Switch,
    /// `false` ignores `dangerouslyDisableSandbox`; any settings file can set it.
    pub(crate) allow_unsandboxed_commands: bool,
    pub(crate) excluded_commands: Vec<String>,
    pub(crate) filesystem: FilesystemRules,
    pub(crate) allowed_domains: Vec<String>,
    pub(crate) denied_domains: Vec<String>,
    pub(crate) strict_allowlist: Switch,
    pub(crate) allow_all_unix_sockets: Switch,
    pub(crate) allow_nested_user_namespaces: Switch,
    pub(crate) tls_terminate: Option<TlsTermination>,
    /// `credentials.files` and `credentials.envVars`, of every settings file.
    pub(crate) credentials: Vec<CredentialEntry>,
    /// `credentials.allowPlaintextInject`, from the user's settings alone.
    pub(crate) allow_plaintext_inject: bool,
    /// `credentials.awsPairs` and `credentials.sigv4`: the last file that sets one owns it.
    pub(crate) aws_pairs: Vec<AwsPair>,
    pub(crate) sigv4: Sigv4Shapes,
    /// The entries left out, each as `` key `entry` is ignored: why ``: a path the sandbox cannot
    /// mount, or a repository loosening the sandbox. A deny rule among them opens what it was to
    /// close, so whoever applies the settings tells them.
    pub(crate) unapplied: Vec<String>,
}

/// The sandbox is on unless the user turns it off (decision of 2026-12-02, #68): Bash still asks
/// as in Claude Code, `autoAllowBashIfSandboxed` stays off until the user sets it.
impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            enabled: Switch::on_by_default(),
            fail_if_unavailable: Switch::tightening(),
            auto_allow_bash_if_sandboxed: Switch::off(),
            allow_unsandboxed_commands: true,
            excluded_commands: Vec::new(),
            filesystem: FilesystemRules::default(),
            allowed_domains: Vec::new(),
            denied_domains: Vec::new(),
            strict_allowlist: Switch::tightening(),
            allow_all_unix_sockets: Switch::off(),
            allow_nested_user_namespaces: Switch::off(),
            tls_terminate: None,
            credentials: Vec::new(),
            allow_plaintext_inject: false,
            aws_pairs: Vec::new(),
            sigv4: Sigv4Shapes::default(),
            unapplied: Vec::new(),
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
        let loosening = |key: &str, entry: &dyn std::fmt::Display| {
            format!(
                "{key} `{entry}` is ignored: {} cannot loosen the sandbox, only the user settings \
                 (~/.claude, ~/.config/tmrw) can",
                source.label()
            )
        };
        for (key, object, switch) in [
            ("enabled", block, &mut merged.enabled),
            ("failIfUnavailable", block, &mut merged.fail_if_unavailable),
            (
                "autoAllowBashIfSandboxed",
                block,
                &mut merged.auto_allow_bash_if_sandboxed,
            ),
            (
                "allowNestedUserNamespaces",
                block,
                &mut merged.allow_nested_user_namespaces,
            ),
            (
                "network.allowAllUnixSockets",
                &network,
                &mut merged.allow_all_unix_sockets,
            ),
            (
                "network.strictAllowlist",
                &network,
                &mut merged.strict_allowlist,
            ),
            (
                "filesystem.disabled",
                &filesystem,
                &mut merged.filesystem.disabled,
            ),
        ] {
            let name = key.rsplit('.').next().unwrap_or(key);
            if let Some(value) = flag(object, name)?
                && switch.set(source, value) == Setting::Loosening
            {
                merged.unapplied.push(loosening(key, &value));
            }
        }
        if flag(block, "allowUnsandboxedCommands")? == Some(false) {
            merged.allow_unsandboxed_commands = false;
        }
        // Commands run outside the sandbox, and paths it opens, take the user's settings.
        let excluded = list(block, "excludedCommands")?;
        match source.loosens_sandbox() {
            true => merged.excluded_commands.extend(excluded),
            false => merged.unapplied.extend(
                excluded
                    .iter()
                    .map(|entry| loosening("excludedCommands", entry)),
            ),
        }
        let rules = &mut merged.filesystem;
        for (key, target, opens) in [
            ("allowWrite", &mut rules.allow_write, true),
            ("denyWrite", &mut rules.deny_write, false),
            ("denyRead", &mut rules.deny_read, false),
            // A narrower `allowRead` reopens what a `denyRead` hides.
            ("allowRead", &mut rules.allow_read, true),
        ] {
            if opens && !source.loosens_sandbox() {
                let entries = list(&filesystem, key)?;
                merged
                    .unapplied
                    .extend(entries.iter().map(|entry| loosening(key, entry)));
                continue;
            }
            let (kept, left_out) = paths(key)?;
            target.extend(kept);
            merged.unapplied.extend(left_out);
        }
        // A host is opened by the user alone (decision of 2026-12-02).
        let allowed = list(&network, "allowedDomains")?;
        match source.loosens_sandbox() {
            true => merged.allowed_domains.extend(allowed),
            false => merged.unapplied.extend(
                allowed
                    .iter()
                    .map(|entry| loosening("network.allowedDomains", entry)),
            ),
        }
        merged
            .denied_domains
            .extend(list(&network, "deniedDomains")?);
        if let Some(block) = block.get("credentials") {
            merged.read_credentials(source, anchor, home, block);
        }
        if network.contains_key("tlsTerminate") {
            match source.loosens_sandbox() {
                false => merged.unapplied.push(format!(
                    "network.tlsTerminate is ignored: {} cannot set it, only the user settings \
                     (~/.claude, ~/.config/tmrw) and --settings can",
                    source.label()
                )),
                true => match TlsTermination::read(&network, anchor, home) {
                    Ok(Some(tls)) => merged.tls_terminate = Some(tls),
                    Ok(None) => merged.tls_terminate = None,
                    Err(error) => merged
                        .unapplied
                        .push(format!("network.tlsTerminate is ignored: {error}")),
                },
            }
        }
        Ok(merged)
    }
}

impl SandboxSettings {
    /// Adds the entries of a `credentials` block. A bad entry never fails the file: one whose
    /// credential is known is degraded to `deny`, the others are ignored, each told with Claude
    /// Code's words. A repository's mask shows a sentinel only: `injectHosts` is stripped, and
    /// `allowPlaintextInject` is the user's alone.
    fn read_credentials(
        &mut self,
        source: Source,
        anchor: &Path,
        home: Option<&Path>,
        block: &Value,
    ) {
        let Some(block) = block.as_object() else {
            self.unapplied.push(
                "sandbox.credentials must be an object; these credential entries are NOT \
                 protected until it is fixed"
                    .to_owned(),
            );
            return;
        };
        for key in ["files", "envVars"] {
            let entries = match block.get(key) {
                None => continue,
                Some(Value::Array(entries)) => entries.clone(),
                Some(entry @ Value::Object(_)) => {
                    self.unapplied.push(format!(
                        "sandbox.credentials.{key}: \"{key}\" must be an array; a lone entry \
                         object was accepted as a one-element list. Wrap it in [ ] to silence \
                         this warning."
                    ));
                    vec![entry.clone()]
                }
                Some(_) => {
                    self.unapplied.push(format!(
                        "sandbox.credentials.{key}: \"{key}\" was ignored; these credential \
                         entries are NOT protected until it is fixed."
                    ));
                    continue;
                }
            };
            for entry in &entries {
                match credential(key, entry, anchor, home, source.loosens_sandbox()) {
                    Ok(entry) => self.credentials.push(entry),
                    Err((Some(target), why)) => {
                        self.unapplied.push(format!(
                            "sandbox.credentials.{key}[]: Invalid entry was degraded to mode \
                             \"deny\": {why}. The credential stays blocked (not masked) until \
                             the entry is fixed."
                        ));
                        self.credentials
                            .push(CredentialEntry::new(target, CredentialMode::Deny));
                    }
                    Err((None, why)) => self.unapplied.push(format!(
                        "sandbox.credentials.{key}[]: Invalid entry was ignored: {why}. This \
                         credential is NOT protected until the entry is fixed."
                    )),
                }
            }
        }
        if let Some(pairs) = block.get("awsPairs") {
            let pairs = match pairs {
                Value::Array(pairs) => pairs.clone(),
                pair => vec![pair.clone()],
            };
            self.aws_pairs = pairs
                .iter()
                .filter_map(|pair| {
                    let var = |key: &str| pair.get(key).and_then(Value::as_str).map(str::to_owned);
                    let read = var("accessKeyIdVar").zip(var("secretAccessKeyVar"));
                    if read.is_none() {
                        self.unapplied.push(
                            "sandbox.credentials.awsPairs[]: Invalid pair was ignored: it needs \
                             accessKeyIdVar and secretAccessKeyVar. SigV4 re-signing stays \
                             unconfigured for this pair until it is fixed."
                                .to_owned(),
                        );
                    }
                    let (key_id, secret) = read?;
                    Some(AwsPair::new(key_id, secret, var("sessionTokenVar")))
                })
                .collect();
        }
        if let Some(shapes) = block.get("sigv4") {
            let mut passthrough = |key: &str| match shapes.get(key).and_then(Value::as_str) {
                Some("passthrough") => true,
                None | Some("deny") => false,
                Some(_) => {
                    self.unapplied.push(format!(
                        "sandbox.credentials.sigv4.{key}: \"{key}\" must be \"deny\" or \
                         \"passthrough\"; this SigV4 request shape stays denied until it is fixed."
                    ));
                    false
                }
            };
            let (streaming, presigned, sigv4a) = (
                passthrough("streaming"),
                passthrough("presigned"),
                passthrough("sigv4a"),
            );
            self.sigv4 = Sigv4Shapes::new(streaming, presigned, sigv4a);
        }
        if let Some(value) = block.get("allowPlaintextInject") {
            match (source.loosens_sandbox(), value) {
                (true, Value::Bool(flag)) => self.allow_plaintext_inject = *flag,
                (false, _) => self.unapplied.push(format!(
                    "credentials.allowPlaintextInject is ignored: {} cannot set it, only the \
                     user settings (~/.claude, ~/.config/tmrw) can",
                    source.label()
                )),
                (true, _) => self.unapplied.push(
                    "sandbox.credentials.allowPlaintextInject must be true or false; plaintext \
                     credential injection stays disabled"
                        .to_owned(),
                ),
            }
        }
    }
}

/// One entry of `credentials.files` (`key`) or `credentials.envVars`, or why it is refused with
/// its credential when that one is known. `injects` says whether the settings may name
/// `injectHosts`.
fn credential(
    key: &str,
    entry: &Value,
    anchor: &Path,
    home: Option<&Path>,
    injects: bool,
) -> Result<CredentialEntry, (Option<CredentialTarget>, String)> {
    let object = entry
        .as_object()
        .ok_or((None, "an entry must be an object".to_owned()))?;
    let target = match key {
        "files" => {
            let path = object
                .get("path")
                .and_then(Value::as_str)
                .ok_or((None, "\"path\" must be a string".to_owned()))?;
            CredentialTarget::File(
                sandbox_path(path, anchor, home)
                    .map_err(|why| (None, format!("`{path}`: {why}")))?,
            )
        }
        _ => {
            let name = object
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| {
                    name.chars()
                        .next()
                        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                })
                .ok_or((
                    None,
                    "Environment variable name must start with a letter or underscore and \
                     contain only letters, digits, and underscores"
                        .to_owned(),
                ))?;
            CredentialTarget::Var(name.to_owned())
        }
    };
    let refused = |why: &str| (Some(target.clone()), why.to_owned());
    let mode = match object.get("mode").and_then(Value::as_str) {
        Some("deny") => CredentialMode::Deny,
        Some("mask") => CredentialMode::Mask,
        _ => return Err(refused("\"mode\" must be \"deny\" or \"mask\"")),
    };
    let text = |field: &str| -> Result<Option<String>, (Option<CredentialTarget>, String)> {
        match object.get(field) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(_) => Err(refused(&format!("\"{field}\" must be a string"))),
        }
    };
    let extract = text("extract")?;
    if let Some(pattern) = &extract
        && regex::Regex::new(pattern).is_err()
    {
        return Err(refused("\"extract\" is not a valid regex"));
    }
    let on_no_match = match text("onExtractNoMatch")?.as_deref() {
        None | Some("warn") => OnNoMatch::Warn,
        Some("deny") => OnNoMatch::Deny,
        Some("error") => OnNoMatch::Error,
        Some(_) => {
            return Err(refused(
                "\"onExtractNoMatch\" must be \"warn\", \"deny\" or \"error\"",
            ));
        }
    };
    let mask_duplicates = object
        .get("maskDuplicates")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let inject_hosts = match object.get("injectHosts") {
        None => None,
        Some(Value::Array(hosts)) => Some(
            hosts
                .iter()
                .map(|host| host.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| refused("\"injectHosts\" must be a list of strings"))?,
        ),
        Some(_) => return Err(refused("\"injectHosts\" must be a list of strings")),
    };
    let jwt = match text("decode")?.as_deref() {
        None => None,
        Some("jwt") => {
            let claims = match object.get("maskClaims") {
                None => None,
                Some(Value::Array(claims)) => Some(
                    claims
                        .iter()
                        .map(|claim| claim.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                        .ok_or_else(|| refused("\"maskClaims\" must be a list of strings"))?,
                ),
                Some(_) => return Err(refused("\"maskClaims\" must be a list of strings")),
            };
            Some(claims)
        }
        Some(_) => return Err(refused("\"decode\" must be \"jwt\"")),
    };
    if jwt.is_none() && object.contains_key("maskClaims") {
        return Err(refused("\"maskClaims\" requires decode"));
    }
    if jwt.is_some() && extract.is_some() && key == "envVars" {
        return Err(refused("\"extract\" cannot be combined with decode"));
    }
    // A repository's mask: the commands see a sentinel, the proxy never puts the value back.
    let inject_hosts = match injects {
        true => inject_hosts,
        false => Some(Vec::new()),
    };
    let entry = match jwt {
        Some(claims) => CredentialEntry::new(target, mode).jwt(claims),
        None => CredentialEntry::new(target, mode),
    };
    Ok(entry
        .extract(extract)
        .on_no_match(on_no_match)
        .mask_duplicates(mask_duplicates)
        .inject_hosts(inject_hosts))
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
            .merged(Source::User, Path::new("/home/me/.claude"), None, &block)
            .unwrap();
        let filesystem = &merged.filesystem;
        assert_eq!(filesystem.deny_read(), [PathBuf::from("/abs")]);
        assert!(filesystem.allow_write().is_empty());
        let reported = &merged.unapplied;
        assert_eq!(reported.len(), 3, "{reported:?}");
        assert!(reported[0].starts_with("allowWrite `out?` is ignored"));
        assert!(reported[1].starts_with("denyRead `**/.env` is ignored"));
        assert!(reported[2].starts_with("denyRead `~/.ssh` is ignored"));
    }

    /// The settings of `files`, read in that order.
    fn merged(files: &[(Source, Value)]) -> SandboxSettings {
        files
            .iter()
            .fold(SandboxSettings::default(), |settings, (source, block)| {
                settings
                    .merged(
                        *source,
                        Path::new("/work/app"),
                        Some(Path::new("/home/me")),
                        block,
                    )
                    .unwrap()
            })
    }

    #[test]
    fn a_repository_tightens_the_sandbox_and_never_loosens_it() {
        let loose = serde_json::json!({
            "enabled": false,
            "failIfUnavailable": false,
            "autoAllowBashIfSandboxed": true,
            "allowNestedUserNamespaces": true,
            "excludedCommands": ["curl:*"],
            "network": { "allowAllUnixSockets": true, "strictAllowlist": false },
            "filesystem": { "disabled": true, "allowWrite": ["/opt"], "allowRead": ["~/.ssh"] },
        });
        for source in [Source::Project, Source::Local] {
            let settings = merged(&[(source, loose.clone())]);
            assert!(settings.enabled.on());
            assert!(!settings.auto_allow_bash_if_sandboxed.on());
            assert!(!settings.allow_nested_user_namespaces.on());
            assert!(!settings.allow_all_unix_sockets.on());
            assert!(settings.filesystem.enforced());
            assert!(settings.excluded_commands.is_empty());
            assert!(settings.filesystem.allow_write().is_empty());
            assert!(settings.filesystem.allow_read().is_empty());
            let reported = &settings.unapplied;
            assert_eq!(reported.len(), 10, "{reported:?}");
            for key in [
                "enabled `false`",
                "failIfUnavailable `false`",
                "excludedCommands `curl:*`",
                "network.allowAllUnixSockets `true`",
                "filesystem.disabled `true`",
                "allowWrite `/opt`",
                "allowRead `~/.ssh`",
            ] {
                assert!(
                    reported
                        .iter()
                        .any(|line| line.starts_with(key)
                            && line.contains("cannot loosen the sandbox")),
                    "{key}: {reported:?}"
                );
            }
        }

        // What the user loosens, in either of the two files, a repository tightens back, read
        // before or after it.
        let user = (Source::User, loose.clone());
        let tight = serde_json::json!({
            "enabled": true,
            "failIfUnavailable": true,
            "autoAllowBashIfSandboxed": false,
            "allowNestedUserNamespaces": false,
            "network": { "allowAllUnixSockets": false },
            "filesystem": { "disabled": false },
        });
        let project = (Source::Project, tight);
        for files in [
            [user.clone(), project.clone()],
            [project.clone(), user.clone()],
        ] {
            let settings = merged(&files);
            assert!(settings.enabled.on());
            assert!(settings.fail_if_unavailable.on());
            assert!(!settings.auto_allow_bash_if_sandboxed.on());
            assert!(!settings.allow_nested_user_namespaces.on());
            assert!(!settings.allow_all_unix_sockets.on());
            assert!(settings.filesystem.enforced());
            assert_eq!(settings.excluded_commands, ["curl:*"]);
            assert_eq!(settings.filesystem.allow_write(), [PathBuf::from("/opt")]);
        }

        // The user alone loosens, and the last of the user's files wins.
        let settings = merged(std::slice::from_ref(&user));
        assert!(!settings.enabled.on());
        assert!(settings.auto_allow_bash_if_sandboxed.on());
        assert!(settings.allow_nested_user_namespaces.on());
        assert!(settings.allow_all_unix_sockets.on());
        assert!(!settings.filesystem.enforced());
        assert!(settings.unapplied.is_empty(), "{:?}", settings.unapplied);
        let on_again = (Source::User, serde_json::json!({ "enabled": true }));
        assert!(merged(&[user, on_again]).enabled.on());
    }

    #[test]
    fn a_directory_a_repository_adds_is_no_place_for_commands_to_write() {
        let mut policy = Policy::new(Mode::Default, Path::new("/work/app"), None);
        let added = |dir: &str| {
            serde_json::json!({ "permissions": { "additionalDirectories": [dir] } }).to_string()
        };
        let anchor = Path::new("/work/app");
        policy
            .add_settings(Source::Project, anchor, &added("/shared"))
            .unwrap();
        policy
            .add_settings(Source::Local, anchor, &added("/local"))
            .unwrap();
        policy
            .add_settings(Source::User, Path::new("/home/me/.claude"), &added("/mine"))
            .unwrap();
        let working = policy.working_directories();
        for dir in ["/work/app", "/shared", "/local", "/mine"] {
            assert!(working.contains(&PathBuf::from(dir)), "{dir}: {working:?}");
        }
        let roots = policy.sandbox_write_roots();
        assert!(roots.contains(&PathBuf::from("/work/app")), "{roots:?}");
        assert!(roots.contains(&PathBuf::from("/mine")), "{roots:?}");
        assert!(!roots.contains(&PathBuf::from("/shared")), "{roots:?}");
        assert!(!roots.contains(&PathBuf::from("/local")), "{roots:?}");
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
        // A later file cannot re-enable what any file turned off; a project can lock the list
        // of hosts, not turn the filesystem layer off.
        assert!(!sandbox.settings().allow_unsandboxed_commands);
        assert!(sandbox.settings().strict_allowlist.on());
        assert!(!sandbox.filesystem().enforced());
        // Hosts are opened by the user alone.
        assert_eq!(sandbox.settings().allowed_domains, ["npmjs.org"]);
        assert!(
            sandbox
                .unapplied()
                .iter()
                .any(|entry| entry.starts_with("network.allowedDomains `github.com` is ignored")),
            "{:?}",
            sandbox.unapplied()
        );
        // Paths to write take the user's settings.
        assert!(sandbox.filesystem().allow_write().is_empty());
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
    fn a_repository_closes_hosts_and_never_opens_one() {
        let settings = serde_json::json!({
            "sandbox": { "enabled": true, "network": {
                "allowedDomains": ["github.com"],
                "deniedDomains": ["evil.io"],
            }},
            "permissions": {
                "allow": ["WebFetch(domain:docs.rs)", "WebFetch", "Read"],
                "deny": ["WebFetch(domain:bad.io)"],
            },
        });
        let project = policy(Mode::Default, settings);
        let network = project.network_policy();
        for host in ["github.com", "docs.rs"] {
            assert!(
                matches!(network.check(host, 443), Decision::Ask(_)),
                "{host}"
            );
        }
        for host in ["evil.io", "bad.io"] {
            assert!(
                matches!(network.check(host, 443), Decision::Deny(_)),
                "{host}"
            );
        }
        let fetch = serde_json::json!({ "url": "https://docs.rs/x" });
        assert!(matches!(
            project.check("WebFetch", &fetch),
            Decision::Ask(_)
        ));
        // Rules that open no host still count.
        assert_eq!(
            project.check("Read", &serde_json::json!({ "file_path": "/etc/hosts" })),
            Decision::Allow
        );
        assert_eq!(
            project.ignored_rules(),
            [
                "permission rule `WebFetch(domain:docs.rs)` is ignored: the project settings \
                 cannot open a host, only the user settings (~/.claude, ~/.config/tmrw) can",
                "permission rule `WebFetch` is ignored: the project settings cannot open a host, \
                 only the user settings (~/.claude, ~/.config/tmrw) can",
            ]
        );
        assert!(Policy::opens_hosts("WebFetch(domain:docs.rs)"));
        assert!(!Policy::opens_hosts("Read"));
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
        let network = |mode| user_policy(mode, settings.clone()).network_policy();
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
        let policy = user_policy(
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

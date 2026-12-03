//! A language server as a plugin declares it, in its `.lsp.json` or the `lspServers` of its
//! manifest: Claude Code 2.1.330's fields, checked as it checks them.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

/// How long a request waits for its answer when the server names no `requestTimeout`.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(60_000);
/// The crashes a server is restarted after when it names no `maxRestarts`.
const MAX_RESTARTS: u32 = 3;

/// One server: what runs it, the files it handles, and how it is started and kept.
#[derive(Debug, Clone, PartialEq)]
pub struct LspServerConfig {
    command: String,
    args: Vec<String>,
    /// Lower-case extensions with their dot, and the language id `didOpen` gives their files.
    languages: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
    initialization_options: Value,
    settings: Option<Value>,
    workspace_folder: Option<String>,
    startup_timeout: Option<Duration>,
    shutdown_timeout: Option<Duration>,
    request_timeout: Duration,
    restart_on_crash: bool,
    max_restarts: u32,
    diagnostics: bool,
}

/// The fields as written. Those that are only checked: `transport`, as Claude Code speaks stdio
/// whatever it says.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Written {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    extension_to_language: BTreeMap<String, String>,
    #[serde(default)]
    #[allow(dead_code)]
    transport: Option<Transport>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    initialization_options: Option<Value>,
    #[serde(default)]
    settings: Option<Value>,
    #[serde(default)]
    workspace_folder: Option<String>,
    #[serde(default)]
    startup_timeout: Option<u64>,
    #[serde(default)]
    shutdown_timeout: Option<u64>,
    #[serde(default)]
    request_timeout: Option<u64>,
    #[serde(default)]
    restart_on_crash: Option<bool>,
    #[serde(default)]
    max_restarts: Option<u32>,
    #[serde(default)]
    diagnostics: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Stdio,
    Socket,
}

impl LspServerConfig {
    /// The server `entry` describes, or why Claude Code would refuse it: a command with a space
    /// that is not a path, no extension, a timeout of zero.
    pub fn from_json(entry: &Value) -> Result<Self, String> {
        let written: Written =
            serde_json::from_value(entry.clone()).map_err(|error| error.to_string())?;
        if written.command.is_empty() {
            return Err("'command' is empty".into());
        }
        if written.command.contains(' ') && !written.command.starts_with('/') {
            return Err("Command should not contain spaces. Use args array for arguments.".into());
        }
        if written.extension_to_language.is_empty() {
            return Err("extensionToLanguage must have at least one mapping".into());
        }
        let positive = |value: Option<u64>, field: &str| match value {
            Some(0) => Err(format!("'{field}' must be positive")),
            other => Ok(other.map(Duration::from_millis)),
        };
        Ok(Self {
            command: written.command,
            args: written.args,
            languages: written
                .extension_to_language
                .into_iter()
                .map(|(extension, language)| (extension.to_lowercase(), language))
                .collect(),
            env: written.env,
            initialization_options: written
                .initialization_options
                .unwrap_or_else(|| Value::Object(Default::default())),
            settings: written.settings.filter(|settings| !settings.is_null()),
            workspace_folder: written.workspace_folder,
            startup_timeout: positive(written.startup_timeout, "startupTimeout")?,
            shutdown_timeout: positive(written.shutdown_timeout, "shutdownTimeout")?,
            request_timeout: positive(written.request_timeout, "requestTimeout")?
                .unwrap_or(REQUEST_TIMEOUT),
            restart_on_crash: written.restart_on_crash.unwrap_or(true),
            max_restarts: written.max_restarts.unwrap_or(MAX_RESTARTS),
            diagnostics: written.diagnostics.unwrap_or(true),
        })
    }

    /// The program that runs the server.
    pub fn command(&self) -> &str {
        &self.command
    }

    pub(super) fn args(&self) -> &[String] {
        &self.args
    }

    pub(super) fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// The extensions it handles, lower case, with their dot.
    pub fn extensions(&self) -> impl Iterator<Item = &str> {
        self.languages.keys().map(String::as_str)
    }

    /// The language id of a file of `extension` (lower case, with its dot).
    pub(super) fn language(&self, extension: &str) -> &str {
        self.languages
            .get(extension)
            .map_or("plaintext", String::as_str)
    }

    pub(super) fn initialization_options(&self) -> &Value {
        &self.initialization_options
    }

    pub(super) fn settings(&self) -> Option<&Value> {
        self.settings.as_ref()
    }

    pub(super) fn workspace_folder(&self) -> Option<&str> {
        self.workspace_folder.as_deref()
    }

    pub(super) fn startup_timeout(&self) -> Option<Duration> {
        self.startup_timeout
    }

    /// How long a server has to stop on its own: without it, the wait for `shutdown` is bounded
    /// by the request timeout.
    pub(super) fn shutdown_timeout(&self) -> Duration {
        self.shutdown_timeout.unwrap_or(self.request_timeout)
    }

    pub(super) fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    /// Whether the diagnostics it publishes are told to the model.
    pub(super) fn diagnostics(&self) -> bool {
        self.diagnostics
    }

    /// Whether a crash is followed by a restart at the next call, and after how many crashes
    /// the server is given up.
    pub(super) fn restarts(&self) -> Option<u32> {
        self.restart_on_crash.then_some(self.max_restarts)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_server_reads_claude_codes_fields_with_their_defaults() {
        let config = LspServerConfig::from_json(&json!({
            "command": "rust-analyzer",
            "extensionToLanguage": { ".RS": "rust" },
            "transport": "stdio",
        }))
        .unwrap();
        assert_eq!(config.command(), "rust-analyzer");
        assert_eq!(config.extensions().collect::<Vec<_>>(), [".rs"]);
        assert_eq!(config.language(".rs"), "rust");
        assert_eq!(config.language(".txt"), "plaintext");
        assert_eq!(config.request_timeout(), Duration::from_secs(60));
        assert_eq!(config.restarts(), Some(3));
        assert_eq!(config.initialization_options(), &json!({}));
        assert_eq!(config.startup_timeout(), None);
        assert!(config.diagnostics());
    }

    #[test]
    fn a_server_without_extensions_or_with_arguments_in_its_command_is_refused() {
        let refused = |entry| LspServerConfig::from_json(&entry).unwrap_err();
        assert!(refused(json!({ "command": "x", "extensionToLanguage": {} })).contains("at least"));
        assert!(
            refused(json!({ "command": "x --stdio", "extensionToLanguage": { ".a": "a" } }))
                .contains("args")
        );
        assert!(refused(json!({ "extensionToLanguage": { ".a": "a" } })).contains("command"));
        assert!(
            refused(
                json!({ "command": "x", "extensionToLanguage": { ".a": "a" }, "transport": "pipe" })
            )
            .contains("pipe")
        );
        let restarts = LspServerConfig::from_json(
            &json!({ "command": "/opt/my server", "extensionToLanguage": { ".a": "a" }, "restartOnCrash": false }),
        )
        .unwrap();
        assert_eq!(restarts.restarts(), None);
    }
}

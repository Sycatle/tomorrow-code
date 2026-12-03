//! What the settings say of the reasoning and of the fast tier, as Claude Code 2.1.330 reads
//! them: `alwaysThinkingEnabled`, `CLAUDE_CODE_DISABLE_THINKING`, `MAX_THINKING_TOKENS`,
//! `fastMode` and `fastModePerSessionOptIn`. `/fast` remembers its choice in the user's settings
//! unless the fast mode lasts one session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tmrw_policy::{SettingLayers, SettingsFiles};
use tmrw_provider::Thinking;

#[derive(Debug, Clone, Default)]
pub struct ReasoningSettings {
    thinking: Thinking,
    fast: bool,
    per_session: bool,
    user: Option<PathBuf>,
}

impl ReasoningSettings {
    /// Reads the settings files of the project `root` and of the user's `config_dir`, the most
    /// specific winning, and the environment `vars`.
    pub fn read(
        root: &Path,
        config_dir: Option<&Path>,
        layers: &SettingLayers,
        vars: &HashMap<String, String>,
    ) -> Self {
        let mut always_thinking = None;
        let mut summaries = false;
        let (mut fast, mut per_session) = (false, false);
        if let Some(config_dir) = config_dir {
            let found = layers.apply(SettingsFiles::read(root, config_dir));
            for file in found.files() {
                let Ok(json) = serde_json::from_str::<Value>(file.json()) else {
                    continue;
                };
                if let Some(on) = json.get("alwaysThinkingEnabled").and_then(Value::as_bool) {
                    always_thinking = Some(on);
                }
                if let Some(on) = json.get("showThinkingSummaries").and_then(Value::as_bool) {
                    summaries = on;
                }
                if let Some(on) = json.get("fastMode").and_then(Value::as_bool) {
                    fast = on;
                }
                if let Some(on) = json.get("fastModePerSessionOptIn").and_then(Value::as_bool) {
                    per_session = on;
                }
            }
        }
        let set = |name: &str| {
            vars.get(name)
                .is_some_and(|value| !matches!(value.as_str(), "" | "0" | "false"))
        };
        Self {
            thinking: Thinking {
                off: always_thinking == Some(false) || set("CLAUDE_CODE_DISABLE_THINKING"),
                budget: vars
                    .get("MAX_THINKING_TOKENS")
                    .and_then(|tokens| tokens.trim().parse().ok())
                    .filter(|tokens| *tokens > 0),
                summaries,
            },
            fast: fast && !per_session,
            per_session,
            user: config_dir.map(|dir| dir.join("settings.json")),
        }
    }

    pub fn thinking(&self) -> Thinking {
        self.thinking
    }

    /// The sessions start in the fast tier.
    pub fn fast(&self) -> bool {
        self.fast
    }

    /// `/fast on|off`: `fastMode` written into the user's settings, unless the fast mode lasts
    /// one session (`fastModePerSessionOptIn`). Returns whether it was remembered.
    ///
    /// # Errors
    /// A message for the user.
    pub fn remember_fast(&self, on: bool) -> Result<bool, String> {
        let Some(user) = self.user.as_ref().filter(|_| !self.per_session) else {
            return Ok(false);
        };
        let text = match std::fs::read_to_string(user) {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => "{}".to_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
            Err(error) => return Err(error.to_string()),
        };
        let mut document = tmrw_config::Document::new(text);
        document
            .set(&["fastMode"], &Value::from(on))
            .map_err(|error| error.to_string())?;
        if let Some(dir) = user.parent() {
            std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        }
        std::fs::write(user, document.text()).map_err(|error| error.to_string())?;
        Ok(true)
    }
}

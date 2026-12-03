//! The effort the settings choose, as Claude Code 2.1.330 reads it: `effortLevel`, the
//! `effortLevel` and `maxEffortLevel` of `modelSettings.<model>`, the root `maxEffortLevel` (the
//! lowest of the files wins) and `CLAUDE_CODE_EFFORT_LEVEL`. `/effort <level>` remembers the level
//! of the model in the user's settings; `/effort auto` hands the effort back to the table of the
//! core (decision L12-1).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde_json::Value;
use tmrw_policy::{SettingLayers, SettingsFiles};
use tmrw_provider::Effort;

/// What a model's settings say of its effort.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ModelEffort {
    /// `effortLevel`: `Some(None)` when it is `auto` (or `null`), which hands the effort back.
    level: Option<Option<Effort>>,
    max: Option<Effort>,
}

/// The efforts of the settings files and of the environment, and where `/effort` remembers one.
#[derive(Debug, Default)]
pub struct EffortSettings {
    /// `CLAUDE_CODE_EFFORT_LEVEL`, over the files.
    env: Option<Option<Effort>>,
    /// The root `effortLevel` of the most specific file that sets it.
    level: Option<Option<Effort>>,
    /// The lowest root `maxEffortLevel` of the files.
    max: Option<Effort>,
    /// `modelSettings`, the most specific file winning field by field; `/effort` writes here too.
    models: Mutex<HashMap<String, ModelEffort>>,
    /// The user's `settings.json`, where `/effort` remembers a level.
    user: Option<PathBuf>,
}

impl EffortSettings {
    /// Reads the settings files of the project `root` and of the user's `config_dir`, and the
    /// environment `vars`.
    pub fn read(
        root: &Path,
        config_dir: Option<&Path>,
        layers: &SettingLayers,
        vars: &HashMap<String, String>,
    ) -> Self {
        let mut settings = Self {
            env: vars
                .get("CLAUDE_CODE_EFFORT_LEVEL")
                .and_then(|text| Self::level(&Value::from(text.as_str()))),
            user: config_dir.map(|dir| dir.join("settings.json")),
            ..Self::default()
        };
        let Some(config_dir) = config_dir else {
            return settings;
        };
        let found = layers.apply(SettingsFiles::read(root, config_dir));
        let models = settings
            .models
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for file in found.files() {
            let Ok(json) = serde_json::from_str::<Value>(file.json()) else {
                continue;
            };
            if let Some(level) = json.get("effortLevel").and_then(Self::level) {
                settings.level = Some(level);
            }
            if let Some(Some(max)) = json.get("maxEffortLevel").and_then(Self::level) {
                settings.max = Some(settings.max.map_or(max, |was| was.min(max)));
            }
            let Some(entries) = json.get("modelSettings").and_then(Value::as_object) else {
                continue;
            };
            for (model, entry) in entries {
                let known = models.entry(model.clone()).or_default();
                if let Some(level) = entry.get("effortLevel").and_then(Self::level) {
                    known.level = Some(level);
                }
                if let Some(Some(max)) = entry.get("maxEffortLevel").and_then(Self::level) {
                    known.max = Some(known.max.map_or(max, |was| was.min(max)));
                }
            }
        }
        settings
    }

    /// A level of the settings: `Some(None)` for `auto` or `null`, `None` for what is no level.
    fn level(value: &Value) -> Option<Option<Effort>> {
        match value {
            Value::Null => Some(None),
            Value::String(text) if text.eq_ignore_ascii_case("auto") => Some(None),
            Value::String(text) => text.parse().ok().map(Some),
            _ => None,
        }
    }

    fn of(&self, model: &str) -> ModelEffort {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(model)
            .copied()
            .unwrap_or_default()
    }

    /// The level chosen for `model`: the environment's, else the model's, else the root one;
    /// `None` when none is chosen or the choice is `auto`, and the table of the core decides.
    pub fn chosen(&self, model: &str) -> Option<Effort> {
        self.env
            .or(self.of(model).level)
            .or(self.level)
            .flatten()
    }

    /// `effort` brought down to the ceiling of `model`, the lower of the root `maxEffortLevel`
    /// and the model's.
    pub fn capped(&self, model: &str, effort: Effort) -> Effort {
        [self.max, self.of(model).max]
            .into_iter()
            .flatten()
            .fold(effort, Effort::min)
    }

    /// `/effort <level>` (or `auto`, `None`): the level of `model` is written into the user's
    /// settings, the rest of the file as it was.
    ///
    /// # Errors
    /// A message for the user.
    pub fn remember(&self, model: &str, effort: Option<Effort>) -> Result<(), String> {
        let Some(user) = &self.user else {
            return Err("no settings directory to remember the effort in".to_owned());
        };
        let text = match std::fs::read_to_string(user) {
            Ok(text) if !text.trim().is_empty() => text,
            Ok(_) => "{}".to_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
            Err(error) => return Err(error.to_string()),
        };
        let value = effort.map_or(Value::from("auto"), |effort| Value::from(effort.as_str()));
        let mut document = tmrw_config::Document::new(text);
        document
            .set(&["modelSettings", model, "effortLevel"], &value)
            .map_err(|error| error.to_string())?;
        if let Some(dir) = user.parent() {
            std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        }
        std::fs::write(user, document.text()).map_err(|error| error.to_string())?;
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(model.to_owned())
            .or_default()
            .level = Some(effort);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_level_wins_the_lowest_ceiling_caps_and_auto_hands_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("settings.json"),
            r#"{"effortLevel": "low", "maxEffortLevel": "xhigh",
                "modelSettings": {"opus": {"effortLevel": "max", "maxEffortLevel": "high"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
        std::fs::write(
            dir.path().join(".claude/settings.json"),
            r#"{"maxEffortLevel": "medium"}"#,
        )
        .unwrap();
        let settings = EffortSettings::read(
            dir.path(),
            Some(&home),
            &SettingLayers::default(),
            &HashMap::new(),
        );
        assert_eq!(settings.chosen("opus"), Some(Effort::Max));
        assert_eq!(settings.chosen("sonnet"), Some(Effort::Low));
        assert_eq!(settings.capped("opus", Effort::Max), Effort::Medium);
        settings.remember("opus", None).unwrap();
        assert_eq!(settings.chosen("opus"), None);
        let again = EffortSettings::read(
            dir.path(),
            Some(&home),
            &SettingLayers::default(),
            &HashMap::new(),
        );
        assert_eq!(again.chosen("opus"), None, "auto is remembered");
    }
}

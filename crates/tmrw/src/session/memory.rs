//! The settings of Claude Code that decide which instruction files a session reads and where its
//! auto memory lives: `claudeMdExcludes`, `autoMemoryEnabled`, `autoMemoryDirectory` and
//! `CLAUDE_CODE_DISABLE_AUTO_MEMORY`. The files and their order are those of
//! [`tmrw_policy::SettingsFiles`]; this only reads the three keys.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;
use tmrw_context::AutoMemory;
use tmrw_policy::{SettingsFiles, Source};

#[derive(Debug, Default)]
pub(super) struct MemorySettings {
    excludes: Vec<String>,
    enabled: Option<bool>,
    dir: Option<String>,
}

impl MemorySettings {
    /// Reads the settings of the project `root` and of the user's `config_dir`.
    /// `claudeMdExcludes` adds up across the files; the two others take the most specific file
    /// that sets them, and `autoMemoryDirectory` is not taken from the project's shared settings,
    /// which a cloned repository brings, as Claude Code.
    pub(super) fn read(
        root: &Path,
        config_dir: Option<&Path>,
        layers: &tmrw_policy::SettingLayers,
    ) -> Self {
        let mut settings = Self::default();
        let Some(config_dir) = config_dir else {
            return settings;
        };
        let found = layers.apply(SettingsFiles::read(root, config_dir));
        // From the most specific: the first value found wins.
        for file in found.files().iter().rev() {
            if let Ok(json) = serde_json::from_str::<Value>(file.json()) {
                settings.take(file.source(), &json);
            }
        }
        settings
    }

    fn take(&mut self, source: Source, json: &Value) {
        if let Some(patterns) = json.get("claudeMdExcludes").and_then(Value::as_array) {
            self.excludes
                .extend(patterns.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        if self.enabled.is_none() {
            self.enabled = json.get("autoMemoryEnabled").and_then(Value::as_bool);
        }
        if self.dir.is_none() && source != Source::Project {
            self.dir = json
                .get("autoMemoryDirectory")
                .and_then(Value::as_str)
                .filter(|dir| !dir.is_empty())
                .map(str::to_owned);
        }
    }

    pub(super) fn excludes(&self) -> &[String] {
        &self.excludes
    }

    /// The auto memory of the session, its folder created, unless it is turned off or the folder
    /// cannot be made: `CLAUDE_CODE_DISABLE_AUTO_MEMORY` set to a true value turns it off, to a
    /// false one turns it on whatever the settings say; else `autoMemoryEnabled`, on by default.
    pub(super) fn auto_memory(
        &self,
        vars: &HashMap<String, String>,
        config_dir: Option<&Path>,
        home: Option<&Path>,
        cwd: &Path,
    ) -> Option<AutoMemory> {
        let forced = vars
            .get("CLAUDE_CODE_DISABLE_AUTO_MEMORY")
            .map(|value| value.trim().to_ascii_lowercase())
            .and_then(|value| match value.as_str() {
                "1" | "true" | "yes" | "on" => Some(false),
                "0" | "false" | "no" | "off" => Some(true),
                _ => None,
            });
        if !forced.or(self.enabled).unwrap_or(true) {
            return None;
        }
        let dir = match &self.dir {
            Some(dir) => AutoMemory::named_dir(dir, home),
            None => AutoMemory::project_dir(config_dir?, cwd),
        };
        AutoMemory::open(dir).ok()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write(path: &Path, json: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, json).unwrap();
    }

    #[test]
    fn excludes_add_up_and_the_most_specific_file_sets_the_rest() {
        let tree = tempfile::tempdir().unwrap();
        let (root, user, home) = (
            tree.path().join("repo"),
            tree.path().join("home/.claude"),
            tree.path().join("home"),
        );
        write(
            &root.join(".claude/settings.json"),
            r#"{"claudeMdExcludes": ["/p/**"], "autoMemoryDirectory": "/from/the/repo",
                "autoMemoryEnabled": false}"#,
        );
        write(
            &root.join(".claude/settings.local.json"),
            r#"{"claudeMdExcludes": ["/l/**"]}"#,
        );
        write(
            &user.join("settings.json"),
            r#"{"claudeMdExcludes": ["/u/**"], "autoMemoryDirectory": "~/mem",
                "autoMemoryEnabled": true}"#,
        );

        let settings = MemorySettings::read(&root, Some(&user), &Default::default());

        assert_eq!(settings.excludes(), ["/l/**", "/p/**", "/u/**"]);
        let vars = HashMap::new();
        assert_eq!(
            settings.auto_memory(&vars, Some(&user), Some(&home), &root),
            None,
            "the project turned it off"
        );
        let on = HashMap::from([("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), "0".into())]);
        let memory = settings
            .auto_memory(&on, Some(&user), Some(&home), &root)
            .unwrap();
        assert_eq!(
            memory.dir(),
            home.join("mem"),
            "the user's folder, not the repository's"
        );
        assert!(memory.dir().is_dir(), "created");
    }

    #[test]
    fn without_settings_the_memory_is_on_in_the_config_directory() {
        let tree = tempfile::tempdir().unwrap();
        let config = tree.path().join(".claude");
        let settings = MemorySettings::read(tree.path(), Some(&config), &Default::default());

        let memory = settings
            .auto_memory(&HashMap::new(), Some(&config), None, tree.path())
            .unwrap();

        assert!(memory.dir().starts_with(config.join("projects")));
        let off = HashMap::from([("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), "1".into())]);
        assert_eq!(
            settings.auto_memory(&off, Some(&config), None, tree.path()),
            None
        );
    }
}

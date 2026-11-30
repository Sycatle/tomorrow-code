//! The settings files of Claude Code: where they are, and what one of them adds to a policy.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::rule::{Behavior, Rule, Source};
use crate::sandbox::SandboxSettings;

/// What one settings file adds to a policy, validated as a whole: either all of it can be used or
/// none of it.
pub(crate) struct Settings {
    /// The sandbox settings once the file is merged into the ones it was read against.
    pub(crate) sandbox: Option<SandboxSettings>,
    pub(crate) rules: Vec<Rule>,
    pub(crate) directories: Vec<PathBuf>,
}

impl Settings {
    /// Reads `permissions` and `sandbox` from the content of a settings file. `anchor` is what a
    /// leading `/` in a path rule is relative to: the project directory, or `~/.claude` for the
    /// user settings. `current` is what the policy holds, which the `sandbox` block adds to.
    pub(crate) fn parse(
        source: Source,
        anchor: &Path,
        home: Option<&Path>,
        current: &SandboxSettings,
        json: &str,
    ) -> Result<Self, String> {
        let settings = serde_json::from_str::<Value>(json).map_err(|error| error.to_string())?;
        let sandbox = settings
            .get("sandbox")
            .map(|block| current.merged(source, anchor, home, block))
            .transpose()?;
        let mut parsed = Self {
            sandbox,
            rules: Vec::new(),
            directories: Vec::new(),
        };
        let Some(permissions) = settings.get("permissions") else {
            return Ok(parsed);
        };
        let permissions = permissions
            .as_object()
            .ok_or("`permissions` must be an object")?;
        let strings = |key: &str| -> Result<Vec<&str>, String> {
            let Some(list) = permissions.get(key) else {
                return Ok(Vec::new());
            };
            list.as_array()
                .and_then(|list| list.iter().map(Value::as_str).collect())
                .ok_or(format!("`permissions.{key}` must be a list of strings"))
        };
        for (key, behavior) in [
            ("allow", Behavior::Allow),
            ("ask", Behavior::Ask),
            ("deny", Behavior::Deny),
        ] {
            let rules = strings(key)?
                .into_iter()
                .filter_map(|text| Rule::parse(behavior, source, anchor.to_path_buf(), text));
            parsed.rules.extend(rules);
        }
        parsed.directories = strings("additionalDirectories")?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        Ok(parsed)
    }
}

/// A settings file that was read.
pub(crate) struct SettingsFile {
    pub(crate) source: Source,
    pub(crate) path: PathBuf,
    pub(crate) anchor: PathBuf,
    pub(crate) json: String,
}

/// The settings files found, in the order they apply, and why one of them could not be read.
pub(crate) struct SettingsFiles {
    pub(crate) files: Vec<SettingsFile>,
    pub(crate) unreadable: Option<String>,
}

impl SettingsFiles {
    /// Reads the three settings files of Claude Code: `settings.json` in `config_dir`
    /// (`~/.claude`), then `.claude/settings.json` and `.claude/settings.local.json` of `cwd`. A
    /// missing file is skipped.
    pub(crate) fn read(cwd: &Path, config_dir: &Path) -> Self {
        let project = cwd.join(".claude");
        let candidates = [
            (Source::User, config_dir.join("settings.json"), config_dir),
            (Source::Project, project.join("settings.json"), cwd),
            (Source::Local, project.join("settings.local.json"), cwd),
        ];
        let mut found = Self {
            files: Vec::new(),
            unreadable: None,
        };
        for (source, path, anchor) in candidates {
            match std::fs::read_to_string(&path) {
                Ok(json) => found.files.push(SettingsFile {
                    source,
                    path,
                    anchor: anchor.to_path_buf(),
                    json,
                }),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    found.unreadable = Some(format!("cannot read {}: {error}", path.display()));
                }
            }
        }
        found
    }
}

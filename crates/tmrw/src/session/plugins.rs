//! The Claude Code plugins a session enables, and where their hooks are: `enabledPlugins` of
//! the settings, `~/.claude/plugins/installed_plugins.json`, and each plugin's hooks files.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::Value;
use tmrw_hooks::Plugin;

/// `enabledPlugins` of the settings files, in the order the ids first appear; a later file
/// changes the value of an id, not its place.
#[derive(Debug, Default)]
pub struct EnabledPlugins(Vec<(String, bool)>);

impl EnabledPlugins {
    /// Adds the `enabledPlugins` of the settings file `json`, a more specific one than those
    /// added before.
    pub fn add(&mut self, json: &str) {
        let Ok(Settings { enabled }) = serde_json::from_str::<Settings>(json) else {
            return;
        };
        for (id, on) in enabled.map(|ordered| ordered.0).unwrap_or_default() {
            let Some(on) = on.as_bool() else { continue };
            match self.0.iter_mut().find(|(known, _)| *known == id) {
                Some(entry) => entry.1 = on,
                None => self.0.push((id, on)),
            }
        }
    }

    /// The ids turned on, in order; of two plugins of one name from two marketplaces, the first.
    fn ids(&self) -> Vec<&str> {
        let mut names = HashSet::new();
        self.0
            .iter()
            .filter(|(_, on)| *on)
            .map(|(id, _)| id.as_str())
            .filter(|id| names.insert(id.split('@').next().unwrap_or(id)))
            .collect()
    }
}

/// The part of a settings file that names the plugins, read in its order.
#[derive(Deserialize)]
struct Settings {
    #[serde(rename = "enabledPlugins", default)]
    enabled: Option<Ordered>,
}

/// A JSON object as its entries, in the order of the text.
struct Ordered(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Ordered;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, Value>()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }
        deserializer.deserialize_map(Entries)
    }
}

/// The installed plugins of the user: what `installed_plugins.json` of `~/.claude/plugins`
/// knows.
pub struct PluginCatalog {
    /// `~/.claude/plugins`.
    dir: PathBuf,
    /// The project root: its own installs win over the user's.
    root: PathBuf,
}

impl PluginCatalog {
    pub fn new(config_dir: &Path, root: &Path) -> Self {
        Self {
            dir: config_dir.join("plugins"),
            root: root.to_path_buf(),
        }
    }

    /// The enabled plugins that have hooks, in the order of `enabled`, each with its hooks
    /// files' content: `hooks/hooks.json` first, then what its manifest names or holds. A file
    /// that is not there says nothing; anything else that cannot be used is a warning. Their
    /// data folder is made.
    pub fn hooks(
        &self,
        enabled: &EnabledPlugins,
        warnings: &mut Vec<String>,
    ) -> Vec<(Plugin, Vec<Value>)> {
        let ids = enabled.ids();
        if ids.is_empty() {
            return Vec::new();
        }
        let path = self.dir.join("installed_plugins.json");
        let installed = match read_json(&path) {
            Ok(Some(installed)) => installed,
            Ok(None) => {
                warnings.push(format!(
                    "plugins {} are enabled but none is installed ({} is missing)",
                    ids.join(", "),
                    path.display()
                ));
                return Vec::new();
            }
            Err(error) => {
                warnings.push(error);
                return Vec::new();
            }
        };
        ids.into_iter()
            .filter_map(|id| self.plugin(&installed, id, warnings))
            .collect()
    }

    fn plugin(
        &self,
        installed: &Value,
        id: &str,
        warnings: &mut Vec<String>,
    ) -> Option<(Plugin, Vec<Value>)> {
        let Some(installs) = installed["plugins"][id].as_array() else {
            warnings.push(format!("plugin {id} is enabled but not installed"));
            return None;
        };
        let for_root = |install: &&Value| {
            install["scope"] == "project"
                && install["projectPath"].as_str().map(Path::new) == Some(self.root.as_path())
        };
        let install = installs
            .iter()
            .find(for_root)
            .or_else(|| installs.iter().find(|install| install["scope"] == "user"))?;
        let Some(install_path) = install["installPath"].as_str() else {
            warnings.push(format!(
                "plugin {id} has no installPath in installed_plugins.json"
            ));
            return None;
        };
        // `name@marketplace` keeps its data in the folder `name-marketplace`.
        let data = id
            .chars()
            .map(
                |c| match c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    true => c,
                    false => '-',
                },
            )
            .collect::<String>();
        let plugin = match Plugin::new(
            id,
            Path::new(install_path),
            &self.dir.join("data").join(data),
        ) {
            Ok(plugin) => plugin,
            Err(error) => {
                warnings.push(format!("plugin {id}: {error}"));
                return None;
            }
        };
        let files = hook_files(&plugin, warnings);
        if files.is_empty() {
            return None;
        }
        if let Err(error) = std::fs::create_dir_all(plugin.data()) {
            warnings.push(format!(
                "plugin {id}: its data folder {} cannot be made: {error}",
                plugin.data().display()
            ));
        }
        Some((plugin, files))
    }
}

/// The hooks files of `plugin`: `hooks/hooks.json`, then the path, the paths or the inline
/// object that the `hooks` of its manifest gives; a file read once whatever names it.
fn hook_files(plugin: &Plugin, warnings: &mut Vec<String>) -> Vec<Value> {
    let root = plugin.root();
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut read = |path: PathBuf, warnings: &mut Vec<String>, named: bool| {
        let canonical = match path.canonicalize() {
            Ok(canonical) => canonical,
            Err(_) if !named => return,
            Err(error) => {
                warnings.push(format!(
                    "plugin {}: hooks file {} specified in manifest cannot be read: {error}",
                    plugin.id(),
                    path.display()
                ));
                return;
            }
        };
        if !seen.insert(canonical.clone()) {
            return;
        }
        match read_json(&canonical) {
            Ok(Some(value)) => files.push(value),
            Ok(None) => {}
            Err(error) => warnings.push(format!("plugin {}: {error}", plugin.id())),
        }
    };
    read(root.join("hooks/hooks.json"), warnings, false);
    let manifest = match read_json(&root.join(".claude-plugin/plugin.json")) {
        Ok(manifest) => manifest.unwrap_or_default(),
        Err(error) => {
            warnings.push(format!("plugin {}: {error}", plugin.id()));
            Value::Null
        }
    };
    let mut inline = None;
    let named = match &manifest["hooks"] {
        Value::String(path) => vec![path.clone()],
        Value::Array(paths) => paths
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        // Inline: the events themselves, or a hooks file's object.
        Value::Object(hooks) => {
            inline = Some(match hooks.contains_key("hooks") {
                true => manifest["hooks"].clone(),
                false => serde_json::json!({ "hooks": manifest["hooks"] }),
            });
            Vec::new()
        }
        _ => Vec::new(),
    };
    for path in named {
        match plugin.inside(&path) {
            Some(path) => read(path, warnings, true),
            None => warnings.push(format!(
                "plugin {}: Hooks file {path} specified in manifest but escapes plugin directory",
                plugin.id()
            )),
        }
    }
    files.extend(inline);
    files
}

/// The JSON of the file at `path`; `None` when there is no such file.
fn read_json(path: &Path) -> Result<Option<Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{} cannot be read: {error}", path.display())),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| format!("{} is not valid JSON: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A `~/.claude` with the plugins `name@market` installed for the user, each with the files
    /// `files` gives (path below its root, content).
    fn claude_with(dir: &Path, plugins: &[(&str, &[(&str, Value)])]) -> PathBuf {
        let claude = dir.join("claude");
        let mut installed = serde_json::Map::new();
        for (name, files) in plugins {
            let root = claude.join(format!("plugins/cache/market/{name}/1.0.0"));
            for (path, content) in *files {
                let path = root.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, content.to_string()).unwrap();
            }
            std::fs::create_dir_all(&root).unwrap();
            installed.insert(
                format!("{name}@market"),
                json!([{"scope": "user", "installPath": root}]),
            );
        }
        std::fs::create_dir_all(claude.join("plugins")).unwrap();
        std::fs::write(
            claude.join("plugins/installed_plugins.json"),
            json!({"version": 2, "plugins": installed}).to_string(),
        )
        .unwrap();
        claude
    }

    fn hooks_file(event: &str) -> Value {
        json!({"hooks": {event: [{"hooks": [{"command": "true"}]}]}})
    }

    fn enabled(json: &str) -> EnabledPlugins {
        let mut enabled = EnabledPlugins::default();
        enabled.add(json);
        enabled
    }

    #[test]
    fn plugins_come_in_the_order_they_are_enabled_and_one_name_once() {
        let mut list =
            enabled(r#"{"enabledPlugins": {"zeta@a": true, "alpha@a": true, "off@a": false}}"#);
        list.add(r#"{"enabledPlugins": {"zeta@b": true, "alpha@a": false, "mid@a": true}}"#);
        assert_eq!(list.ids(), ["zeta@a", "mid@a"]);
    }

    #[test]
    fn the_standard_file_comes_first_then_the_manifest_and_a_file_is_read_once() {
        let dir = tempfile::tempdir().unwrap();
        let claude = claude_with(
            dir.path(),
            &[(
                "both",
                &[
                    ("hooks/hooks.json", hooks_file("PreToolUse")),
                    ("extra/more.json", hooks_file("Stop")),
                    (
                        ".claude-plugin/plugin.json",
                        json!({"name": "both", "hooks": ["./extra/more.json", "hooks/hooks.json"]}),
                    ),
                ],
            )],
        );
        let catalog = PluginCatalog::new(&claude, dir.path());
        let mut warnings = Vec::new();
        let found = catalog.hooks(
            &enabled(r#"{"enabledPlugins": {"both@market": true}}"#),
            &mut warnings,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let (plugin, files) = &found[0];
        assert_eq!(files, &[hooks_file("PreToolUse"), hooks_file("Stop")]);
        assert!(plugin.data().is_dir(), "the data folder is made");
        assert!(plugin.data().ends_with("plugins/data/both-market"));
    }

    #[test]
    fn a_manifest_path_out_of_the_plugin_is_refused_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("outside.json"),
            hooks_file("Stop").to_string(),
        )
        .unwrap();
        let claude = claude_with(
            dir.path(),
            &[(
                "sly",
                &[(
                    ".claude-plugin/plugin.json",
                    json!({"hooks": "../../../../../../outside.json"}),
                )],
            )],
        );
        let catalog = PluginCatalog::new(&claude, dir.path());
        let mut warnings = Vec::new();
        let found = catalog.hooks(
            &enabled(r#"{"enabledPlugins": {"sly@market": true}}"#),
            &mut warnings,
        );
        assert!(found.is_empty());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("specified in manifest but escapes plugin directory"),
            "{warnings:?}"
        );
    }

    #[test]
    fn what_cannot_be_used_is_told_and_a_missing_file_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let claude = claude_with(dir.path(), &[("quiet", &[]), ("broken", &[])]);
        let broken = claude.join("plugins/cache/market/broken/1.0.0/hooks");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join("hooks.json"), "{ not json").unwrap();
        let catalog = PluginCatalog::new(&claude, dir.path());
        let mut warnings = Vec::new();
        let list = enabled(
            r#"{"enabledPlugins": {"quiet@market": true, "broken@market": true, "ghost@market": true}}"#,
        );
        assert!(catalog.hooks(&list, &mut warnings).is_empty());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("is not valid JSON"), "{warnings:?}");
        assert!(
            warnings[1].contains("ghost@market is enabled but not installed"),
            "{warnings:?}"
        );
    }
}

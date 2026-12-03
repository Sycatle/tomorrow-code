//! Where the plugins of a session come from: the folders of `--plugin-dir` (`name@inline`), and
//! the enabled plugins that Claude Code installed in `~/.claude/plugins`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::archive::PluginArchive;
use super::choices::PluginChoices;
use super::{LoadedPlugin, PluginError, read_json};

/// The plugins of `--plugin-dir`: a folder, or a `.zip`, that is a plugin or a folder of plugins
/// (each child that has a manifest), each named by its manifest, else by its folder.
pub(super) fn inline(
    dirs: &[PathBuf],
    cwd: &Path,
    data_dir: &Path,
    warnings: &mut Vec<String>,
    errors: &mut Vec<PluginError>,
) -> Vec<LoadedPlugin> {
    let mut loaded = Vec::new();
    for (index, dir) in dirs.iter().enumerate() {
        let mut dir = cwd.join(dir);
        let entry = dir.clone();
        let tag = format!("inline[{index}]");
        if dir.is_file() && PluginArchive::names(&dir) {
            match PluginArchive::folder_of(&dir) {
                Ok(folder) => dir = folder,
                Err(error) => {
                    warnings.push(format!("--plugin-dir: {}: {error}", dir.display()));
                    errors.push(PluginError::new(&tag, "generic-error", error).at(&entry));
                    continue;
                }
            }
        }
        if !dir.is_dir() {
            let message = format!("Plugin path not found: {}", dir.display());
            warnings.push(format!("--plugin-dir: Path not found: {}", dir.display()));
            errors.push(PluginError::new(&tag, "path-not-found", message).at(&entry));
            continue;
        }
        let roots = match has_manifest(&dir) {
            true => vec![dir],
            false => {
                let children = children_with_manifest(&dir);
                match children.is_empty() {
                    true => vec![dir],
                    false => children,
                }
            }
        };
        for root in roots {
            let folder = root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let name = match read_json(&root.join(".claude-plugin/plugin.json")) {
                Ok(Some(manifest)) => manifest["name"].as_str().unwrap_or(&folder).to_owned(),
                _ => folder,
            };
            let id = format!("{name}@inline");
            loaded.extend(LoadedPlugin::open(&id, &root, data_dir, warnings, errors));
        }
    }
    loaded
}

fn has_manifest(dir: &Path) -> bool {
    dir.join(".claude-plugin/plugin.json").is_file()
}

fn children_with_manifest(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut children = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| has_manifest(path))
        .collect::<Vec<_>>();
    children.sort();
    children
}

/// What Claude Code installed: `installed_plugins.json`, `known_marketplaces.json` and
/// `blocklist.json` of `~/.claude/plugins`.
pub(super) struct Installed {
    /// `~/.claude/plugins`.
    dir: PathBuf,
    /// The project root: its own installs win over the user's.
    root: PathBuf,
}

impl Installed {
    pub(super) fn new(plugins_dir: &Path, root: &Path) -> Self {
        Self {
            dir: plugins_dir.to_path_buf(),
            root: root.to_path_buf(),
        }
    }

    /// The enabled plugins, in the order of `choices`, but those whose name `taken` holds. A
    /// plugin whose marketplace is not known, or that is on the blocklist, is left out with a
    /// warning, as is one enabled but not installed.
    pub(super) fn load(
        &self,
        choices: &PluginChoices,
        taken: &HashSet<String>,
        warnings: &mut Vec<String>,
        errors: &mut Vec<PluginError>,
    ) -> Vec<LoadedPlugin> {
        let ids = choices
            .ids()
            .into_iter()
            .filter(|id| !taken.contains(id.split('@').next().unwrap_or(id)))
            .collect::<Vec<_>>();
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
                errors.extend(ids.iter().map(|id| not_installed(id)));
                return Vec::new();
            }
            Err(error) => {
                warnings.push(error);
                return Vec::new();
            }
        };
        let known = self.optional("known_marketplaces.json", warnings);
        let blocklist = self.optional("blocklist.json", warnings);
        let mut loaded = Vec::new();
        for id in ids {
            if blocked(&blocklist, id, warnings, errors)
                || !known_market(&known, choices, id, warnings, errors)
            {
                continue;
            }
            if let Some(mut plugin) = self.plugin(&installed, &known, id, warnings, errors) {
                plugin.plugin.set_options(choices.options(id));
                loaded.push(plugin);
            }
        }
        loaded
    }

    /// The JSON of a file of `~/.claude/plugins` that may be missing.
    fn optional(&self, file: &str, warnings: &mut Vec<String>) -> Value {
        match read_json(&self.dir.join(file)) {
            Ok(value) => value.unwrap_or_default(),
            Err(error) => {
                warnings.push(error);
                Value::Null
            }
        }
    }

    fn plugin(
        &self,
        installed: &Value,
        known: &Value,
        id: &str,
        warnings: &mut Vec<String>,
        errors: &mut Vec<PluginError>,
    ) -> Option<LoadedPlugin> {
        let Some(installs) = installed["plugins"][id].as_array() else {
            warnings.push(format!("plugin {id} is enabled but not installed"));
            errors.push(not_installed(id));
            return None;
        };
        let for_root = |install: &&Value| {
            matches!(install["scope"].as_str(), Some("local" | "project"))
                && install["projectPath"].as_str().map(Path::new) == Some(self.root.as_path())
        };
        let install = installs
            .iter()
            .find(for_root)
            .or_else(|| installs.iter().find(|install| install["scope"] == "user"))?;
        let root = match from_folder_market(known, id) {
            Some(root) => root,
            None => {
                let Some(path) = install["installPath"].as_str() else {
                    let message =
                        format!("plugin {id} has no installPath in installed_plugins.json");
                    warnings.push(message.clone());
                    errors.push(PluginError::new(id, "generic-error", message));
                    return None;
                };
                PathBuf::from(path)
            }
        };
        LoadedPlugin::open(id, &root, &self.dir.join("data"), warnings, errors)
    }
}

/// `plugin-not-found`: `id` is enabled, but no install of it is recorded.
fn not_installed(id: &str) -> PluginError {
    let (name, market) = id.split_once('@').unwrap_or((id, ""));
    let message = format!("Plugin {name} not found in marketplace {market}");
    PluginError::new(id, "plugin-not-found", message)
}

/// Whether `id` is on the blocklist; if so, says so.
fn blocked(
    blocklist: &Value,
    id: &str,
    warnings: &mut Vec<String>,
    errors: &mut Vec<PluginError>,
) -> bool {
    let Some(entry) = blocklist["plugins"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["plugin"] == id))
    else {
        return false;
    };
    let why = [&entry["reason"], &entry["text"]]
        .into_iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(": ");
    let message = format!("plugin {id} is not loaded: it is blocked ({why})");
    warnings.push(message.clone());
    errors.push(PluginError::new(id, "generic-error", message));
    true
}

/// Whether the marketplace of `id` is known, as Claude Code requires: recorded in
/// `known_marketplaces.json`, or declared from a folder or a file in the settings.
fn known_market(
    known: &Value,
    choices: &PluginChoices,
    id: &str,
    warnings: &mut Vec<String>,
    errors: &mut Vec<PluginError>,
) -> bool {
    let Some((_, market)) = id.split_once('@') else {
        return true;
    };
    if known.get(market).is_some() || choices.declares_market(market) {
        return true;
    }
    warnings.push(format!(
        "plugin \"{id}\" not loaded (hooks module, commands, skills, servers: none of it): its \
         marketplace \"{market}\" is not known here: neither recorded in known_marketplaces.json \
         nor declared with a directory or file source under extraKnownMarketplaces in an enabled \
         settings source; `claude plugin marketplace add <path-or-repo>` registers it"
    ));
    let message = format!("Marketplace '{market}' not found");
    errors.push(PluginError::new(id, "marketplace-not-found", message));
    false
}

/// For a marketplace of a local folder, the plugin's folder in it, which Claude Code reads in
/// place of its cached copy.
pub(super) fn from_folder_market(known: &Value, id: &str) -> Option<PathBuf> {
    let (name, market) = id.split_once('@')?;
    let entry = &known[market];
    if entry["source"]["source"] != "directory" {
        return None;
    }
    let location = entry["installLocation"]
        .as_str()
        .or_else(|| entry["source"]["path"].as_str())?;
    let location = Path::new(location);
    let catalog = read_json(&location.join(".claude-plugin/marketplace.json")).ok()??;
    let source = catalog["plugins"]
        .as_array()?
        .iter()
        .find(|plugin| plugin["name"] == name)?["source"]
        .as_str()?;
    let root = location.join(source.trim_start_matches("./"));
    root.is_dir().then_some(root)
}

//! The Claude Code plugins of a session: those of `--plugin-dir`, then the enabled ones that
//! Claude Code installed (`enabledPlugins` of the settings, `~/.claude/plugins`). Each brings its
//! skills, commands and agents (`plugin:name`), its hooks, its MCP servers
//! (`plugin:<plugin>:<server>`), its language servers (named the same way) and its `bin` folder, which Bash adds to `PATH`. Its manifest may
//! hold other fields, `tomorrow.*` among them (spec 3): they are not read here, and say nothing.

mod archive;
mod catalog;
mod choices;
mod components;
mod manage;
mod ordered;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use tmrw_hooks::Plugin;
use tmrw_policy::{SettingsFiles, Source};
use tmrw_tools::PluginParts;

pub(crate) use archive::PluginArchive;
pub use choices::PluginChoices;
pub use manage::PluginHome;

use crate::trust::{FolderTrust, Kind};

/// Where the plugins of a session are looked for.
pub struct PluginSources<'a> {
    /// `~/.claude`, or `$CLAUDE_CONFIG_DIR`.
    pub config_dir: Option<&'a Path>,
    /// `~/.config/tmrw`, whose settings may enable plugins too.
    pub tmrw_dir: Option<&'a Path>,
    /// The project root: its own installs win over the user's.
    pub root: &'a Path,
    /// What a relative `--plugin-dir` is relative to.
    pub cwd: &'a Path,
    /// `--plugin-dir`, and the folders of the archives `--plugin-url` fetched.
    pub dirs: &'a [PathBuf],
    /// The levels `--setting-sources` reads, and `--settings`.
    pub layers: &'a tmrw_policy::SettingLayers,
}

/// The plugins a session loads, in order: those of `--plugin-dir` first.
#[derive(Debug, Default)]
pub struct Plugins {
    loaded: Vec<LoadedPlugin>,
}

impl Plugins {
    /// The plugins of `--plugin-dir`, then the enabled ones installed: those the user's settings
    /// enable, and those of the project's files as far as `trust` lets them (in `-p`, all). A plugin of `--plugin-dir` replaces an
    /// installed one of its name. Their data folder is made.
    pub fn load(
        sources: &PluginSources<'_>,
        trust: &FolderTrust,
        warnings: &mut Vec<String>,
    ) -> Self {
        let plugins_dir = sources.config_dir.map_or_else(
            || std::env::temp_dir().join("tmrw-plugins"),
            |dir| dir.join("plugins"),
        );
        let mut loaded = catalog::inline(
            sources.dirs,
            sources.cwd,
            &plugins_dir.join("data"),
            warnings,
        );
        if sources.config_dir.is_some() {
            let taken = loaded
                .iter()
                .map(|plugin| plugin.name().to_owned())
                .collect::<HashSet<_>>();
            let choices = Self::choices(sources, trust, warnings);
            let installed = catalog::Installed::new(&plugins_dir, sources.root);
            loaded.extend(installed.load(&choices, &taken, warnings));
        }
        for plugin in &loaded {
            let data = plugin.hooks_plugin().data();
            if let Err(error) = std::fs::create_dir_all(data) {
                warnings.push(format!(
                    "plugin {}: its data folder {} cannot be made: {error}",
                    plugin.id(),
                    data.display()
                ));
            }
        }
        Self { loaded }
    }

    /// The plugin choices of the settings files, the least specific first, as far as the folder
    /// is trusted; a file whose plugins wait for the folder's trust is named in a warning.
    fn choices(
        sources: &PluginSources<'_>,
        trust: &FolderTrust,
        warnings: &mut Vec<String>,
    ) -> PluginChoices {
        let mut found = Vec::new();
        if let Some(config_dir) = sources.config_dir {
            let mut files = sources
                .layers
                .apply(SettingsFiles::read(sources.root, config_dir));
            let held = trust
                .sift(&mut files, &[Kind::Plugin])
                .iter()
                .map(|file| file.display().to_string())
                .collect::<Vec<_>>();
            if !held.is_empty() {
                warnings.push(format!(
                    "the plugins that {} enable are not loaded: this folder is not trusted",
                    held.join(", ")
                ));
            }
            found.push(files);
        }
        if let Some(tmrw_dir) = sources.tmrw_dir {
            found.push(
                sources
                    .layers
                    .apply_user(SettingsFiles::read_user_tmrw(tmrw_dir)),
            );
        }
        let mut files = found
            .iter()
            .flat_map(SettingsFiles::files)
            .collect::<Vec<_>>();
        files.sort_by_key(|file| match file.source() {
            Source::User => 0,
            Source::Project => 1,
            Source::Local | Source::Cli => 2,
        });
        let mut choices = PluginChoices::default();
        for file in files {
            choices.add(file.json());
        }
        choices
    }

    /// Their skills, commands and agents.
    pub fn parts(&self, warnings: &mut Vec<String>) -> Vec<PluginParts> {
        self.loaded
            .iter()
            .map(|plugin| PluginParts::new(plugin.name(), plugin.vars(), plugin.folders(warnings)))
            .collect()
    }

    /// Those that have hooks, each with the content of its hooks files.
    pub fn hooks(&self, warnings: &mut Vec<String>) -> Vec<(Plugin, Vec<Value>)> {
        self.loaded
            .iter()
            .map(|plugin| (plugin.hooks_plugin().clone(), plugin.hook_files(warnings)))
            .filter(|(_, files)| !files.is_empty())
            .collect()
    }

    /// Their MCP servers, named `plugin:<plugin>:<server>`.
    pub fn mcp_servers(&self, warnings: &mut Vec<String>) -> Map<String, Value> {
        self.loaded
            .iter()
            .flat_map(|plugin| plugin.mcp_servers(warnings))
            .collect()
    }

    /// Their language servers, named `plugin:<plugin>:<server>`, in the order of the plugins
    /// (those of one plugin by name);
    /// `env` holds the variables their entries may name, `project` is `CLAUDE_PROJECT_DIR`.
    pub fn lsp_servers(
        &self,
        env: &HashMap<String, String>,
        project: &Path,
        warnings: &mut Vec<String>,
    ) -> Vec<(String, tmrw_tools::LspServerConfig)> {
        self.loaded
            .iter()
            .flat_map(|plugin| plugin.lsp_servers(env, project, warnings))
            .collect()
    }

    /// The places of their output styles.
    pub fn output_styles(&self) -> Vec<tmrw_context::PluginStyles> {
        self.loaded
            .iter()
            .filter_map(LoadedPlugin::output_styles)
            .collect()
    }

    /// Their `bin` folders, which Bash adds to `PATH`.
    pub fn bin_dirs(&self) -> Vec<PathBuf> {
        self.loaded
            .iter()
            .map(|plugin| plugin.root().join("bin"))
            .filter(|dir| dir.is_dir())
            .collect()
    }

    /// The `plugins` of the `system/init` line: name, folder, `name@marketplace`, version.
    pub fn describe(&self) -> Vec<Value> {
        self.loaded.iter().map(LoadedPlugin::describe).collect()
    }
}

/// A plugin the session loads: where it is, its data folder, and its manifest.
#[derive(Debug)]
struct LoadedPlugin {
    /// Its id, root and data folder, as its hooks know them.
    plugin: Plugin,
    /// The name its definitions are prefixed with: the id before `@`.
    name: String,
    /// `.claude-plugin/plugin.json`, or `null` when it has none.
    manifest: Value,
}

impl LoadedPlugin {
    /// The plugin `id` at `root`, its data in `data_dir`; `None`, with a warning, when its
    /// manifest cannot be read or its root is not an absolute folder.
    fn open(id: &str, root: &Path, data_dir: &Path, warnings: &mut Vec<String>) -> Option<Self> {
        if !root.is_dir() {
            warnings.push(format!(
                "plugin {id}: its folder {} is missing",
                root.display()
            ));
            return None;
        }
        let manifest = match read_json(&root.join(".claude-plugin/plugin.json")) {
            Ok(manifest) => manifest.unwrap_or_default(),
            Err(error) => {
                warnings.push(format!("plugin {id}: {error}"));
                return None;
            }
        };
        let plugin = match Plugin::new(id, root, &data_dir.join(data_folder(id))) {
            Ok(plugin) => plugin,
            Err(error) => {
                warnings.push(format!("plugin {id}: {error}"));
                return None;
            }
        };
        Some(Self {
            name: id.split('@').next().unwrap_or(id).to_owned(),
            plugin,
            manifest,
        })
    }

    fn id(&self) -> &str {
        self.plugin.id()
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn root(&self) -> &Path {
        self.plugin.root()
    }

    fn hooks_plugin(&self) -> &Plugin {
        &self.plugin
    }

    fn describe(&self) -> Value {
        let mut line = json!({
            "name": self.name,
            "path": self.root().display().to_string(),
            "source": self.id(),
        });
        if let Some(version) = self.manifest["version"].as_str() {
            line["version"] = version.into();
        }
        line
    }
}

/// The folder of the data of the plugin `id`: `name@marketplace` keeps it in `name-marketplace`.
fn data_folder(id: &str) -> String {
    id.chars()
        .map(
            |c| match c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                true => c,
                false => '-',
            },
        )
        .collect()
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
mod tests;

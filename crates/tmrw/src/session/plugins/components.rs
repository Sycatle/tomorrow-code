//! What a plugin holds, as Claude Code finds it: the folders of its skills, commands and agents,
//! its hooks files, its MCP servers and its language servers, from its standard places and from
//! its manifest.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use tmrw_tools::{LspServerConfig, PluginFolders, PluginVars};

use super::{LoadedPlugin, read_json};

/// A kind of definition a manifest may point to.
#[derive(Clone, Copy)]
enum Kind {
    Commands,
    Agents,
    Skills,
}

impl Kind {
    fn field(self) -> &'static str {
        match self {
            Self::Commands => "commands",
            Self::Agents => "agents",
            Self::Skills => "skills",
        }
    }

    /// The word of Claude Code's warnings.
    fn label(self) -> &'static str {
        match self {
            Self::Commands => "Command",
            Self::Agents => "Agent",
            Self::Skills => "Skill",
        }
    }
}

impl LoadedPlugin {
    /// Where its skills, commands and agents are. A manifest that names commands or agents
    /// replaces the standard folder; skills it names come beside the `skills` folder; a plugin
    /// with neither and a `SKILL.md` at its root is a skill itself.
    pub(super) fn folders(&self, warnings: &mut Vec<String>) -> PluginFolders {
        let mut folders = PluginFolders {
            commands: self.named_or_standard(Kind::Commands, warnings),
            agents: self.named_or_standard(Kind::Agents, warnings),
            skills: Vec::new(),
            inline_commands: self.inline_commands(),
        };
        let standard = self.root().join("skills");
        if standard.is_dir() {
            folders.skills.push(standard.clone());
        }
        let named = self.named(Kind::Skills, warnings);
        let named_any = !named.is_empty();
        folders
            .skills
            .extend(named.into_iter().filter(|path| *path != standard));
        if folders.skills.is_empty() && !named_any && self.root().join("SKILL.md").is_file() {
            folders.skills.push(self.root().to_path_buf());
        }
        folders
    }

    /// Its output styles: the `output-styles` folder, then the folders and `.md` files the
    /// `outputStyles` of its manifest names, each below the plugin's root.
    pub(super) fn output_styles(&self) -> Option<tmrw_context::PluginStyles> {
        let standard = self.root().join("output-styles");
        let named = match &self.manifest["outputStyles"] {
            Value::String(path) => vec![path.as_str()],
            Value::Array(paths) => paths.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        let paths = std::iter::once(standard)
            .chain(
                named
                    .into_iter()
                    .filter_map(|path| self.hooks_plugin().inside(path)),
            )
            .filter(|path| path.exists())
            .collect();
        tmrw_context::PluginStyles::new(self.name(), paths)
    }

    /// `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}`.
    pub(super) fn vars(&self) -> PluginVars {
        PluginVars::new(self.root(), self.hooks_plugin().data())
            .with_options(self.hooks_plugin().options().to_vec())
    }

    /// The commands the manifest's `commands` object holds as `content`, named by their key.
    fn inline_commands(&self) -> Vec<(String, String)> {
        let Value::Object(entries) = &self.manifest["commands"] else {
            return Vec::new();
        };
        entries
            .iter()
            .filter_map(|(name, entry)| {
                let content = entry["content"].as_str()?;
                Some(match entry["description"].as_str() {
                    Some(text) if !content.starts_with("---") => (
                        name.clone(),
                        format!("---\ndescription: {text}\n---\n{content}"),
                    ),
                    _ => (name.clone(), content.to_owned()),
                })
            })
            .collect()
    }

    fn named_or_standard(&self, kind: Kind, warnings: &mut Vec<String>) -> Vec<PathBuf> {
        if self
            .manifest
            .get(kind.field())
            .is_some_and(|value| !value.is_null())
        {
            return self.named(kind, warnings);
        }
        let standard = self.root().join(kind.field());
        match standard.exists() {
            true => vec![standard],
            false => Vec::new(),
        }
    }

    /// The paths the manifest gives for `kind`: one, a list, or for commands an object whose
    /// entries have a `source`; each one below the plugin's root and there.
    fn named(&self, kind: Kind, warnings: &mut Vec<String>) -> Vec<PathBuf> {
        let paths = match &self.manifest[kind.field()] {
            Value::String(path) => vec![path.clone()],
            Value::Array(paths) => paths
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            Value::Object(entries) => entries
                .values()
                .filter_map(|entry| entry["source"].as_str())
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        let mut found = Vec::new();
        for path in paths {
            match self.hooks_plugin().inside(&path) {
                Some(full) if full.exists() => found.push(full),
                Some(_) => warnings.push(format!(
                    "plugin {}: {} path {path} specified in manifest but not found",
                    self.id(),
                    kind.label()
                )),
                None => warnings.push(format!(
                    "plugin {}: {} path {path} specified in manifest but escapes plugin directory",
                    self.id(),
                    kind.label()
                )),
            }
        }
        found
    }

    /// Its hooks files: `hooks/hooks.json`, then the path, the paths or the inline object that
    /// the `hooks` of its manifest gives; a file read once whatever names it.
    pub(super) fn hook_files(&self, warnings: &mut Vec<String>) -> Vec<Value> {
        let mut seen = HashSet::new();
        let mut files = Vec::new();
        let mut read = |path: PathBuf, warnings: &mut Vec<String>, named: bool| {
            let canonical = match path.canonicalize() {
                Ok(canonical) => canonical,
                Err(_) if !named => return,
                Err(error) => {
                    warnings.push(format!(
                        "plugin {}: hooks file {} specified in manifest cannot be read: {error}",
                        self.id(),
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
                Err(error) => warnings.push(format!("plugin {}: {error}", self.id())),
            }
        };
        read(self.root().join("hooks/hooks.json"), warnings, false);
        let mut inline = None;
        let named = match &self.manifest["hooks"] {
            Value::String(path) => vec![path.clone()],
            Value::Array(paths) => paths
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            // Inline: the events themselves, or a hooks file's object.
            Value::Object(hooks) => {
                inline = Some(match hooks.contains_key("hooks") {
                    true => self.manifest["hooks"].clone(),
                    false => serde_json::json!({ "hooks": self.manifest["hooks"] }),
                });
                Vec::new()
            }
            _ => Vec::new(),
        };
        for path in named {
            match self.hooks_plugin().inside(&path) {
                Some(path) => read(path, warnings, true),
                None => warnings.push(format!(
                    "plugin {}: Hooks file {path} specified in manifest but escapes plugin directory",
                    self.id()
                )),
            }
        }
        files.extend(inline);
        files
    }

    /// Its MCP servers, named `plugin:<plugin>:<server>`: those of its `.mcp.json`, then those
    /// its manifest's `mcpServers` gives (a file, files, or the servers themselves). The
    /// plugin's variables are put in their command, arguments, URL, headers and environment,
    /// and a stdio server gets `CLAUDE_PLUGIN_ROOT` and `CLAUDE_PLUGIN_DATA`, as in Claude Code.
    pub(super) fn mcp_servers(&self, warnings: &mut Vec<String>) -> Map<String, Value> {
        let mut servers = Map::new();
        let mut take = |value: Value| {
            let list = match value.get("mcpServers") {
                Some(Value::Object(list)) => list.clone(),
                _ => value.as_object().cloned().unwrap_or_default(),
            };
            servers.extend(list);
        };
        let mut read = |path: PathBuf, warnings: &mut Vec<String>| match read_json(&path) {
            Ok(Some(value)) => take(value),
            Ok(None) => {}
            Err(error) => warnings.push(format!("plugin {}: {error}", self.id())),
        };
        read(self.root().join(".mcp.json"), warnings);
        match &self.manifest["mcpServers"] {
            Value::String(path) => self.read_named(path, &mut read, warnings),
            Value::Array(paths) => {
                for path in paths.iter().filter_map(Value::as_str) {
                    self.read_named(path, &mut read, warnings);
                }
            }
            Value::Object(_) => take(self.manifest["mcpServers"].clone()),
            _ => {}
        }
        let vars = self.vars();
        servers
            .into_iter()
            .map(|(server, entry)| {
                let name = format!("plugin:{}:{server}", self.name());
                (name, self.with_vars(entry, &vars))
            })
            .collect()
    }

    fn read_named(
        &self,
        path: &str,
        read: &mut impl FnMut(PathBuf, &mut Vec<String>),
        warnings: &mut Vec<String>,
    ) {
        match self.hooks_plugin().inside(path) {
            Some(full) => read(full, warnings),
            None => warnings.push(format!(
                "plugin {}: MCP servers file {path} specified in manifest but escapes plugin \
                 directory",
                self.id()
            )),
        }
    }

    /// A server entry with the plugin's variables in place.
    fn with_vars(&self, mut entry: Value, vars: &PluginVars) -> Value {
        let expand = |value: &mut Value| {
            if let Value::String(text) = value {
                *text = vars.expand(text);
            }
        };
        for key in ["command", "url"] {
            if let Some(value) = entry.get_mut(key) {
                expand(value);
            }
        }
        for key in ["args"] {
            if let Some(Value::Array(items)) = entry.get_mut(key) {
                items.iter_mut().for_each(expand);
            }
        }
        if let Some(Value::Object(headers)) = entry.get_mut("headers") {
            headers.values_mut().for_each(expand);
        }
        let stdio = matches!(entry["type"].as_str(), None | Some("stdio"));
        if stdio && entry.is_object() {
            let mut env = Map::new();
            env.insert(
                "CLAUDE_PLUGIN_ROOT".into(),
                self.root().display().to_string().into(),
            );
            env.insert(
                "CLAUDE_PLUGIN_DATA".into(),
                self.hooks_plugin().data().display().to_string().into(),
            );
            if let Some(Value::Object(own)) = entry.get("env") {
                for (key, value) in own {
                    let mut value = value.clone();
                    expand(&mut value);
                    env.insert(key.clone(), value);
                }
            }
            entry["env"] = Value::Object(env);
        }
        entry
    }

    /// Its language servers, named `plugin:<plugin>:<server>`: those of its `.lsp.json`, then
    /// those its manifest's `lspServers` gives (a file, the servers themselves, or a list of
    /// both). As in Claude Code, the plugin's variables and `${VAR}` of `env` are put in the
    /// command, its arguments, its environment and its workspace folder, and in the strings of
    /// its options and settings; the server gets `CLAUDE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_DATA` and
    /// `CLAUDE_PROJECT_DIR`. A server Claude Code would refuse is left out with a warning.
    pub(super) fn lsp_servers(
        &self,
        env: &HashMap<String, String>,
        project: &Path,
        warnings: &mut Vec<String>,
    ) -> Vec<(String, LspServerConfig)> {
        let mut declared = Map::new();
        let mut read = |path: PathBuf, warnings: &mut Vec<String>| match read_json(&path) {
            Ok(Some(Value::Object(servers))) => declared.extend(servers),
            Ok(Some(_)) => warnings.push(format!(
                "plugin {}: {} does not hold LSP servers by name",
                self.id(),
                path.display()
            )),
            Ok(None) => {}
            Err(error) => warnings.push(format!("plugin {}: {error}", self.id())),
        };
        read(self.root().join(".lsp.json"), warnings);
        let named = match &self.manifest["lspServers"] {
            Value::Array(items) => items.clone(),
            Value::Null => Vec::new(),
            item => vec![item.clone()],
        };
        let mut inline = Map::new();
        for item in named {
            match item {
                Value::String(path) => match self.hooks_plugin().inside(&path) {
                    Some(full) => read(full, warnings),
                    None => warnings.push(format!(
                        "plugin {}: LSP servers file {path} specified in manifest but escapes \
                         plugin directory",
                        self.id()
                    )),
                },
                Value::Object(servers) => inline.extend(servers),
                _ => {}
            }
        }
        declared.extend(inline);
        let vars = self.vars();
        let expand = |text: &str| tmrw_mcp::expand_vars(&vars.expand(text), env);
        declared
            .into_iter()
            .filter_map(|(server, entry)| {
                let entry = self.lsp_entry(entry, &expand, project);
                match LspServerConfig::from_json(&entry) {
                    Ok(config) => Some((format!("plugin:{}:{server}", self.name()), config)),
                    Err(error) => {
                        warnings.push(format!(
                            "plugin {}: LSP server {server} is invalid: {error}",
                            self.id()
                        ));
                        None
                    }
                }
            })
            .collect()
    }

    /// A language server's entry with its variables in place.
    fn lsp_entry(
        &self,
        mut entry: Value,
        expand: &impl Fn(&str) -> String,
        project: &Path,
    ) -> Value {
        fn strings(value: &mut Value, expand: &impl Fn(&str) -> String) {
            match value {
                Value::String(text) => *text = expand(text),
                Value::Array(items) => items.iter_mut().for_each(|item| strings(item, expand)),
                Value::Object(fields) => fields.values_mut().for_each(|item| strings(item, expand)),
                _ => {}
            }
        }
        if !entry.is_object() {
            return entry;
        }
        for key in [
            "command",
            "args",
            "workspaceFolder",
            "initializationOptions",
            "settings",
        ] {
            if let Some(value) = entry.get_mut(key) {
                strings(value, expand);
            }
        }
        let mut env = Map::new();
        env.insert(
            "CLAUDE_PLUGIN_ROOT".into(),
            self.root().display().to_string().into(),
        );
        env.insert(
            "CLAUDE_PLUGIN_DATA".into(),
            self.hooks_plugin().data().display().to_string().into(),
        );
        env.insert(
            "CLAUDE_PROJECT_DIR".into(),
            project.display().to_string().into(),
        );
        if let Some(Value::Object(own)) = entry.get_mut("env") {
            for (key, value) in own.iter_mut() {
                strings(value, expand);
                env.insert(key.clone(), value.clone());
            }
        }
        entry["env"] = Value::Object(env);
        entry
    }
}

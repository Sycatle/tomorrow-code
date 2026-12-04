//! `tmrw plugin`: the plugins Claude Code installed listed, enabled, disabled and uninstalled,
//! its marketplaces listed and removed. It writes what `claude plugin` 2.1.330 writes
//! (`enabledPlugins` of the settings, `installed_plugins.json`, `known_marketplaces.json`) and
//! says what it says, `--json` included; the files keep the order of their keys.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::catalog::from_folder_market;
use super::ordered::{self, Ending, Node};
use super::range::dependencies;
use super::{data_folder, read_json};
use crate::cli::{MarketplaceCommand, PluginCommand, PluginScope};

/// The files `tmrw plugin` reads and writes: those of `~/.claude` and of the project.
#[derive(Clone)]
pub struct PluginHome {
    /// `~/.claude`, or `$CLAUDE_CONFIG_DIR`.
    config_dir: PathBuf,
    /// The project root, whose `.claude` holds the project and local settings.
    root: PathBuf,
    /// What a marketplace's relative path is relative to.
    cwd: PathBuf,
    /// What the person said ahead of a command source's run (`-y`, `--accept-command`).
    consent: std::sync::Arc<std::sync::Mutex<super::command_source::Consent>>,
    /// Run from a session (`/plugin`): no question is asked on the terminal.
    in_session: bool,
}

impl PluginHome {
    pub fn new(config_dir: &Path, root: &Path) -> Self {
        Self {
            config_dir: config_dir.to_path_buf(),
            root: root.to_path_buf(),
            cwd: root.to_path_buf(),
            consent: std::sync::Arc::default(),
            in_session: false,
        }
    }

    /// The home of the process's variables and of `cwd`; `None` without `HOME` nor
    /// `CLAUDE_CONFIG_DIR`.
    pub fn from_env(cwd: &Path, vars: &HashMap<String, String>) -> Option<Self> {
        let var = |name: &str| vars.get(name).filter(|value| !value.is_empty());
        let home = var("HOME").map(PathBuf::from);
        let config_dir = var("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".claude")))?;
        let root = tmrw_config::project_root(cwd, home.as_deref());
        Some(Self {
            cwd: cwd.to_path_buf(),
            ..Self::new(&config_dir, &root)
        })
    }

    fn settings_file(&self, scope: PluginScope) -> PathBuf {
        match scope {
            PluginScope::User => self.config_dir.join("settings.json"),
            PluginScope::Project => self.root.join(".claude/settings.json"),
            PluginScope::Local => self.root.join(".claude/settings.local.json"),
        }
    }

    fn plugins_dir(&self) -> PathBuf {
        self.config_dir.join("plugins")
    }

    fn installed_file(&self) -> PathBuf {
        self.plugins_dir().join("installed_plugins.json")
    }

    fn known_file(&self) -> PathBuf {
        self.plugins_dir().join("known_marketplaces.json")
    }

    /// The data folder of the plugin `id`.
    fn data_dir(&self, id: &str) -> PathBuf {
        self.plugins_dir().join("data").join(data_folder(id))
    }

    /// The same home, for `/plugin` in a session: the terminal belongs to the session.
    pub fn in_session(self) -> Self {
        Self {
            in_session: true,
            ..self
        }
    }

    /// Whether a person can answer on this terminal.
    pub(super) fn can_ask(&self) -> bool {
        !self.in_session && super::command_source::at_terminal()
    }

    /// `/plugin args`: the command of `tmrw plugin args`, its output as the answer; the installed
    /// plugins and the marketplaces without arguments.
    pub fn slash(&self, args: &str) -> String {
        use clap::Parser;
        let words: Vec<&str> = args.split_whitespace().collect();
        let words = if words.is_empty() {
            vec!["list"]
        } else {
            words
        };
        let cli = match crate::cli::Cli::try_parse_from(
            ["tmrw", "plugin"].into_iter().chain(words.iter().copied()),
        ) {
            Ok(cli) => cli,
            Err(error) => return error.to_string(),
        };
        let Some(crate::cli::Command::Plugin(command)) = cli.command else {
            return "Usage: /plugin [list|install|enable|disable|uninstall|update|marketplace …]"
                .to_owned();
        };
        let listing = matches!(command, PluginCommand::List { .. }) && args.trim().is_empty();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = self.run(command, &mut out, &mut err);
        if listing {
            let _ = self.run(
                PluginCommand::Marketplace(MarketplaceCommand::List { json: false }),
                &mut out,
                &mut err,
            );
        }
        let mut text = String::from_utf8_lossy(&out).into_owned();
        text.push_str(&String::from_utf8_lossy(&err));
        match (code, text.trim().is_empty()) {
            (0, true) => "Done.".to_owned(),
            (_, true) => format!("The command failed (exit {code})."),
            _ => text.trim_end().to_owned(),
        }
    }

    /// Runs `command`; its exit code.
    pub fn run(&self, command: PluginCommand, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        let result = match command {
            PluginCommand::List { json } => self.list(json, out),
            PluginCommand::Enable {
                plugin,
                scope,
                json,
            } => self
                .switch(&plugin, scope, true)
                .map(|report| report.print(json, out, err)),
            PluginCommand::Disable {
                plugin: Some(plugin),
                all: false,
                scope,
                json,
            } => self
                .switch(&plugin, scope, false)
                .map(|report| report.print(json, out, err)),
            PluginCommand::Disable {
                all: true,
                scope,
                json,
                ..
            } => self
                .disable_all(scope)
                .map(|report| report.print(json, out, err)),
            PluginCommand::Disable { .. } => {
                let _ = writeln!(
                    err,
                    "Please specify a plugin name or use --all to disable all plugins"
                );
                Ok(1)
            }
            PluginCommand::Uninstall {
                plugin,
                scope,
                keep_data,
                prune,
                json,
            } => self
                .uninstall(&plugin, scope, keep_data, prune)
                .map(|report| report.print(json, out, err)),
            PluginCommand::Install {
                plugin,
                scope,
                config,
                marketplace,
                json,
                yes,
                accept_command,
            } => {
                *self
                    .consent
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    super::command_source::Consent {
                        yes,
                        accept: accept_command,
                    };
                let added = marketplace.map(|source| self.add_market(&source, scope, &[]));
                match added {
                    Some(Ok(added)) if !added.succeeded() => Ok(added.print(json, out, err)),
                    Some(Err(error)) => Err(error),
                    _ => self
                        .install(&plugin, scope, &config)
                        .map(|report| report.print(json, out, err)),
                }
            }
            PluginCommand::Update {
                plugin,
                scope,
                json,
                yes,
                accept_command,
            } => {
                *self
                    .consent
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    super::command_source::Consent {
                        yes,
                        accept: accept_command,
                    };
                self.update(&plugin, scope.as_deref())
                    .map(|outcome| outcome.print(json, out, err))
            }
            PluginCommand::Details { name } => self.details(&name, out, err),
            PluginCommand::Configure {
                plugin,
                json,
                values_stdin,
            } => self.configure(&plugin, json, values_stdin, out, err),
            PluginCommand::Validate { path } => Ok(self.validate(&path, out, err)),
            PluginCommand::Eval(args) => crate::bench::plugin_eval::run(*args),
            PluginCommand::Marketplace(MarketplaceCommand::Add {
                source,
                scope,
                sparse,
                json,
            }) => self
                .add_market(&source, scope, &sparse)
                .map(|report| report.print(json, out, err)),
            PluginCommand::Marketplace(MarketplaceCommand::List { json }) => {
                self.list_markets(json, out)
            }
            PluginCommand::Marketplace(MarketplaceCommand::Remove { name, scope, json }) => self
                .remove_market(&name, scope)
                .map(|report| report.print(json, out, err)),
            PluginCommand::Marketplace(MarketplaceCommand::Update { name, json }) => self
                .update_markets(name.as_deref())
                .map(|report| report.print(json, out, err)),
        };
        result.unwrap_or_else(|error| {
            let _ = writeln!(err, "✘ {error}");
            1
        })
    }

    /// `validate <path>`: checks the manifest of a plugin or of a marketplace.
    fn validate(&self, path: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        let path = self.cwd.join(path);
        let file = match path.is_dir() {
            false => path.clone(),
            true => {
                let market = path.join(".claude-plugin/marketplace.json");
                match market.is_file() {
                    true => market,
                    false => path.join(".claude-plugin/plugin.json"),
                }
            }
        };
        let _ = writeln!(out, "Validating manifest: {}\n", file.display());
        let mut problems = Vec::new();
        match read_json(&file) {
            Ok(None) => problems.push(format!("File not found: {}", file.display())),
            Err(error) => problems.push(error),
            Ok(Some(manifest)) => {
                let named = manifest["name"]
                    .as_str()
                    .is_some_and(|name| !name.is_empty() && !name.contains(char::is_whitespace));
                if !named {
                    problems.push("name: required, without spaces".to_owned());
                }
                if file
                    .file_name()
                    .is_some_and(|name| name == "marketplace.json")
                {
                    if !manifest["plugins"].is_array() {
                        problems.push("plugins: required array".to_owned());
                    }
                    if !manifest["owner"]["name"].is_string() {
                        problems.push("owner.name: required".to_owned());
                    }
                }
            }
        }
        if problems.is_empty() {
            let _ = writeln!(out, "✔ Validation passed");
            return 0;
        }
        let _ = writeln!(err, "✘ Found {} error(s):\n", problems.len());
        for problem in &problems {
            let _ = writeln!(err, "  ❯ {problem}");
        }
        let _ = writeln!(err, "\n✘ Validation failed");
        1
    }

    /// The three settings files, from the least specific.
    fn settings(&self) -> Result<SettingsSet, String> {
        let files = [PluginScope::User, PluginScope::Project, PluginScope::Local]
            .into_iter()
            .map(|scope| {
                let path = self.settings_file(scope);
                Ok(Settings {
                    scope,
                    node: ordered::read(&path)?,
                    path,
                    changed: false,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(SettingsSet { files })
    }

    fn list(&self, json: bool, out: &mut dyn Write) -> Result<i32, String> {
        let installed = ordered::read(&self.installed_file())?;
        let known = read_json(&self.known_file())?.unwrap_or_default();
        let settings = self.settings()?;
        let mut records = installed.get("plugins").map(Node::keys).unwrap_or_default();
        records.sort_unstable();
        let mut listed = Vec::new();
        for id in records {
            let entries = match installed.get("plugins").and_then(|all| all.get(id)) {
                Some(Node::Array(entries)) => entries.clone(),
                _ => continue,
            };
            for entry in entries {
                listed.push(Listed::new(id, &entry, &known, &settings));
            }
        }
        let text = match json {
            true => {
                let items = listed.iter().map(Listed::json).collect::<Vec<_>>();
                serde_json::to_string_pretty(&Node::Array(items)).map_err(|e| e.to_string())?
            }
            false if listed.is_empty() => {
                "No plugins installed. Use `claude plugin install` to install a plugin.".to_owned()
            }
            false => {
                let blocks = listed.iter().map(Listed::text).collect::<String>();
                // The last block's blank line ends the output.
                format!("Installed plugins:\n\n{}", blocks.trim_end_matches('\n')) + "\n"
            }
        };
        let _ = writeln!(out, "{text}");
        Ok(0)
    }

    /// `enable` or `disable` one plugin, in `scope` or where its setting is decided.
    fn switch(&self, arg: &str, scope: Option<PluginScope>, on: bool) -> Result<Report, String> {
        let command = match on {
            true => "enable",
            false => "disable",
        };
        let mut report = Report::new(command, format!("Failed to {command} plugin \"{arg}\""));
        report.field("plugin", arg);
        let mut settings = self.settings()?;
        let Some(id) = settings.resolve(arg) else {
            if let Some(scope) = scope {
                report.field("scope", scope.name());
            }
            let place = match scope {
                Some(_) => "settings",
                None => "any editable settings scope",
            };
            return Ok(report.failed(
                format!("Plugin \"{arg}\" not found in {place}. Use plugin@marketplace format."),
                "ambiguous_marketplace",
            ));
        };
        let current = match scope {
            Some(scope) if on => settings.value_in(scope, &id),
            _ => settings.effective(&id),
        };
        let already = match on {
            true => current == Some(true),
            false => current != Some(true),
        };
        if already {
            if let Some(scope) = scope {
                report.field("scope", scope.name());
            }
            let state = match on {
                true => "enabled",
                false => "disabled",
            };
            report.extra("alreadyInGoalState", Node::Scalar(true.into()));
            return Ok(report.failed(
                format!("Plugin \"{arg}\" is already {state}"),
                "already_in_goal_state",
            ));
        }
        let target = scope
            .or_else(|| settings.deciding_scope(&id))
            .or_else(|| self.installed_scope(&id))
            .unwrap_or(PluginScope::User);
        settings.enable(target, &id, on)?;
        settings.save()?;
        report.field("pluginId", id.as_str());
        report.field("scope", target.name());
        Ok(report.ok(format!(
            "Successfully {command}d plugin: {} (scope: {})",
            name_of(&id),
            target.name()
        )))
    }

    /// `disable --all`: each plugin turned on, turned off where its setting is decided.
    fn disable_all(&self, scope: Option<PluginScope>) -> Result<Report, String> {
        let mut report = Report::new("disable", String::new());
        report.field("all", true);
        let mut settings = self.settings()?;
        let ids = settings.ids();
        let mut count = 0;
        for id in ids {
            let target = match scope {
                Some(scope) if settings.value_in(scope, &id) == Some(true) => scope,
                Some(_) => continue,
                None if settings.effective(&id) == Some(true) => {
                    settings.deciding_scope(&id).unwrap_or(PluginScope::User)
                }
                None => continue,
            };
            settings.enable(target, &id, false)?;
            count += 1;
        }
        settings.save()?;
        Ok(report.ok(match count {
            0 => "No enabled plugins to disable".to_owned(),
            1 => "Disabled 1 plugin".to_owned(),
            count => format!("Disabled {count} plugins"),
        }))
    }

    /// The scope `id` is installed in, the first of its records.
    fn installed_scope(&self, id: &str) -> Option<PluginScope> {
        let installed = ordered::read(&self.installed_file()).ok()?;
        let entries = installed.get("plugins")?.get(id)?;
        let Node::Array(entries) = entries else {
            return None;
        };
        entries
            .first()?
            .get("scope")?
            .as_str()
            .and_then(PluginScope::parse)
    }

    fn uninstall(
        &self,
        arg: &str,
        scope: PluginScope,
        keep_data: bool,
        prune: bool,
    ) -> Result<Report, String> {
        let mut report = Report::new("uninstall", format!("Failed to uninstall plugin \"{arg}\""));
        report.field("plugin", arg);
        let path = self.installed_file();
        let mut installed = ordered::read(&path)?;
        let ids = installed
            .get("plugins")
            .map(Node::keys)
            .unwrap_or_default()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let found = ids
            .into_iter()
            .find(|id| id == arg || (!arg.contains('@') && name_of(id) == arg));
        let Some(id) = found else {
            report.field("scope", scope.name());
            return Ok(report.failed(
                format!("Plugin \"{arg}\" not found in installed plugins"),
                "not_installed",
            ));
        };
        let Some(entries) = installed
            .entry("plugins")
            .and_then(|all| all.entry(&id))
            .and_then(Node::items_mut)
        else {
            return Err(format!(
                "{}: {id} is not a list of installs",
                path.display()
            ));
        };
        let at = entries.iter().position(|entry| {
            entry.get("scope").and_then(Node::as_str) == Some(scope.name())
                && (scope == PluginScope::User
                    || entry.get("projectPath").and_then(Node::as_str)
                        == Some(&*self.root.to_string_lossy()))
        });
        let Some(at) = at else {
            let elsewhere = entries
                .first()
                .and_then(|entry| entry.get("scope"))
                .and_then(Node::as_str)
                .unwrap_or("another")
                .to_owned();
            report.field("scope", scope.name());
            report.extra("installedScope", Node::Scalar(elsewhere.clone().into()));
            return Ok(report.failed(
                format!(
                    "Plugin \"{arg}\" is installed in {elsewhere} scope, not {}. Use --scope \
                     {elsewhere} to uninstall.",
                    scope.name()
                ),
                "not_installed_at_scope",
            ));
        };
        let freed = entries[at]
            .get("installPath")
            .and_then(Node::as_str)
            .map(PathBuf::from);
        entries.remove(at);
        let last = entries.is_empty();
        if last && let Some(all) = installed.entry("plugins") {
            all.remove(&id);
        }
        ordered::write(&path, &installed, Ending::Brace)?;
        let mut settings = self.settings()?;
        settings.forget(Some(scope), |key| key == id);
        settings.save()?;
        if last && !keep_data {
            remove_dir(&self.data_dir(&id))?;
        }
        if prune && let Some(freed) = freed {
            self.prune_dependencies(&id, &freed, scope, keep_data)?;
        }
        report.field("pluginId", id.as_str());
        report.field("scope", scope.name());
        if keep_data {
            report.field("keptData", true);
        }
        Ok(report.ok(format!(
            "Successfully uninstalled plugin: {} (scope: {})",
            name_of(&id),
            scope.name()
        )))
    }

    /// `uninstall --prune`: the dependencies of the plugin just removed (its manifest is at
    /// `freed`) that no plugin still installed in `scope` lists are uninstalled in turn.
    fn prune_dependencies(
        &self,
        id: &str,
        freed: &Path,
        scope: PluginScope,
        keep_data: bool,
    ) -> Result<(), String> {
        let manifest_of = |dir: &Path| {
            read_json(&dir.join(".claude-plugin/plugin.json"))
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        let listed = |manifest: &serde_json::Value, owner: &str| {
            let market = owner.split_once('@').map_or("", |(_, market)| market);
            ["dependencies", "optionalDependencies"]
                .into_iter()
                .flat_map(|key| dependencies(manifest, key))
                .map(|(name, _)| match name.contains('@') {
                    true => name,
                    false => format!("{name}@{market}"),
                })
                .collect::<Vec<_>>()
        };
        let candidates = listed(&manifest_of(freed), id);
        let installed = ordered::read(&self.installed_file())?;
        let mut kept = Vec::new();
        for other in installed.get("plugins").map(Node::keys).unwrap_or_default() {
            let Some(Node::Array(entries)) =
                installed.get("plugins").and_then(|all| all.get(other))
            else {
                continue;
            };
            for entry in entries
                .iter()
                .filter(|entry| entry.get("scope").and_then(Node::as_str) == Some(scope.name()))
            {
                if let Some(dir) = entry.get("installPath").and_then(Node::as_str) {
                    kept.extend(listed(&manifest_of(Path::new(dir)), other));
                }
            }
        }
        for dependency in candidates.into_iter().filter(|name| !kept.contains(name)) {
            self.uninstall(&dependency, scope, keep_data, true)?;
        }
        Ok(())
    }

    fn list_markets(&self, json: bool, out: &mut dyn Write) -> Result<i32, String> {
        let known = ordered::read(&self.known_file())?;
        let names = known.keys();
        let text = match json {
            true => {
                let mut sorted = names.clone();
                sorted.sort_unstable();
                let items = sorted
                    .into_iter()
                    .map(|name| market_json(name, known.get(name)))
                    .collect::<Vec<_>>();
                serde_json::to_string_pretty(&Node::Array(items)).map_err(|e| e.to_string())?
            }
            false if names.is_empty() => "No marketplaces configured".to_owned(),
            false => {
                let blocks = names
                    .iter()
                    .map(|name| market_text(name, known.get(name)))
                    .collect::<String>();
                format!(
                    "Configured marketplaces:\n\n{}",
                    blocks.trim_end_matches('\n')
                ) + "\n"
            }
        };
        let _ = writeln!(out, "{text}");
        Ok(0)
    }

    /// Removes the marketplace `name`: its record, its copy, the plugins installed from it and
    /// what the settings say of them.
    fn remove_market(&self, name: &str, scope: Option<PluginScope>) -> Result<Report, String> {
        let mut report = Report::new(
            "marketplace-remove",
            "Failed to remove marketplace".to_owned(),
        );
        report.field("marketplace", name);
        let known_path = self.known_file();
        let mut known = ordered::read(&known_path)?;
        let Some(entry) = known.get(name).cloned() else {
            return Ok(report.failed(format!("Marketplace '{name}' not found"), "not_configured"));
        };
        let suffix = format!("@{name}");
        if let Some(scope) = scope {
            let mut settings = self.settings()?;
            if let Some(file) = settings.file_mut(scope) {
                file.forget(&|id| id.ends_with(&suffix));
                file.drop_market(name);
            }
            settings.save()?;
            return Ok(report.ok(format!(
                "Successfully removed marketplace: {name} (undeclared in {} settings)",
                scope.name()
            )));
        }
        let installed_path = self.installed_file();
        let mut installed = ordered::read(&installed_path)?;
        let removed = installed
            .get("plugins")
            .map(Node::keys)
            .unwrap_or_default()
            .into_iter()
            .filter(|id| id.ends_with(&suffix))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if !removed.is_empty() {
            if let Some(all) = installed.entry("plugins") {
                for id in &removed {
                    all.remove(id);
                }
            }
            ordered::write(&installed_path, &installed, Ending::Brace)?;
        }
        let mut settings = self.settings()?;
        settings.forget(None, |id| id.ends_with(&suffix));
        settings.drop_market(name);
        settings.save()?;
        known.remove(name);
        ordered::write(&known_path, &known, Ending::Brace)?;
        for id in &removed {
            remove_dir(&self.data_dir(id))?;
        }
        let copies = self.plugins_dir().join("marketplaces");
        if let Some(location) = entry.get("installLocation").and_then(Node::as_str) {
            let location = Path::new(location);
            if location.parent() == Some(copies.as_path()) {
                remove_dir(location)?;
            }
        }
        let mut message = format!("Successfully removed marketplace: {name}");
        if !removed.is_empty() {
            let plural = match removed.len() {
                1 => "",
                _ => "s",
            };
            message.push_str(&format!(
                "\nAlso uninstalled {} plugin{plural} from this marketplace:\n{}\nThe removal also \
                 deletes their saved options, secrets and data where it can.\nTo use a plugin \
                 again, add the marketplace back and reinstall the plugin.",
                removed.len(),
                removed
                    .iter()
                    .map(|id| format!("  {id}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        Ok(report.ok(message))
    }
}

/// A settings file of a scope, as `tmrw plugin` changes it: `changed` says whether it must be
/// written back, and only its own methods change it.
struct Settings {
    scope: PluginScope,
    path: PathBuf,
    node: Node,
    changed: bool,
}

impl Settings {
    fn enabled(&self) -> Option<&Node> {
        self.node.get("enabledPlugins")
    }

    fn value(&self, id: &str) -> Option<bool> {
        self.enabled()?.get(id)?.as_bool()
    }

    fn ids(&self) -> Vec<String> {
        self.enabled()
            .map(Node::keys)
            .unwrap_or_default()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Sets `enabledPlugins[id]`; an error when the file or its `enabledPlugins` is not an
    /// object.
    fn enable(&mut self, id: &str, on: bool) -> Result<(), String> {
        let enabled = self
            .node
            .entry("enabledPlugins")
            .filter(|enabled| matches!(enabled, Node::Object(_)))
            .ok_or_else(|| format!("{}: enabledPlugins is not an object", self.path.display()))?;
        enabled.set(id, Node::Scalar(on.into()));
        self.changed = true;
        Ok(())
    }

    /// Sets `pluginConfigs[id].options[key]` to `value` unless the file already gives it.
    fn default_option(&mut self, id: &str, key: &str, value: Node) -> Result<(), String> {
        let path = self.path.display().to_string();
        let not_object = || format!("{path}: pluginConfigs is not an object");
        let configs = self
            .node
            .entry("pluginConfigs")
            .filter(|configs| matches!(configs, Node::Object(_)))
            .ok_or_else(not_object)?;
        let options = configs
            .entry(id)
            .filter(|config| matches!(config, Node::Object(_)))
            .and_then(|config| config.entry("options"))
            .filter(|options| matches!(options, Node::Object(_)))
            .ok_or_else(not_object)?;
        if options.get(key).is_none() {
            options.set(key, value);
            self.changed = true;
        }
        Ok(())
    }

    /// Sets `pluginConfigs[id].options[key]` to `value`.
    fn set_option(&mut self, id: &str, key: &str, value: Node) -> Result<(), String> {
        let path = self.path.display().to_string();
        let not_object = || format!("{path}: pluginConfigs is not an object");
        let options = self
            .node
            .entry("pluginConfigs")
            .filter(|configs| matches!(configs, Node::Object(_)))
            .and_then(|configs| configs.entry(id))
            .filter(|config| matches!(config, Node::Object(_)))
            .and_then(|config| config.entry("options"))
            .filter(|options| matches!(options, Node::Object(_)))
            .ok_or_else(not_object)?;
        options.set(key, value);
        self.changed = true;
        Ok(())
    }

    /// Takes the ids `matches` keeps out of `enabledPlugins`.
    fn forget(&mut self, matches: &impl Fn(&str) -> bool) {
        let ids = self
            .ids()
            .into_iter()
            .filter(|id| matches(id))
            .collect::<Vec<_>>();
        if let Some(enabled) = self
            .node
            .entry("enabledPlugins")
            .filter(|_| !ids.is_empty())
        {
            for id in ids {
                enabled.remove(&id);
            }
            self.changed = true;
        }
    }

    /// Takes the marketplace `name` out of `extraKnownMarketplaces`.
    fn drop_market(&mut self, name: &str) {
        let Some(mut markets) = self.node.get("extraKnownMarketplaces").cloned() else {
            return;
        };
        if markets.remove(name) {
            self.node.set("extraKnownMarketplaces", markets);
            self.changed = true;
        }
    }

    /// Declares the marketplace `name` in `extraKnownMarketplaces`.
    fn declare_market(&mut self, name: &str, source: Node) -> Result<(), String> {
        let markets = self
            .node
            .entry("extraKnownMarketplaces")
            .filter(|markets| matches!(markets, Node::Object(_)))
            .ok_or_else(|| {
                format!(
                    "{}: extraKnownMarketplaces is not an object",
                    self.path.display()
                )
            })?;
        markets.set(name, Node::Object(vec![("source".into(), source)]));
        self.changed = true;
        Ok(())
    }

    fn save(&self) -> Result<(), String> {
        match self.changed {
            true => ordered::write(&self.path, &self.node, Ending::Newline),
            false => Ok(()),
        }
    }
}

/// The user, project and local settings files, from the least specific: what they come to for a
/// plugin, and the changes `tmrw plugin` makes to them.
struct SettingsSet {
    files: Vec<Settings>,
}

impl SettingsSet {
    fn file(&self, scope: PluginScope) -> Option<&Settings> {
        self.files.iter().find(|file| file.scope == scope)
    }

    fn file_mut(&mut self, scope: PluginScope) -> Option<&mut Settings> {
        self.files.iter_mut().find(|file| file.scope == scope)
    }

    /// The id `arg` names: itself with a marketplace, else the first id of its name that the
    /// settings mention, the most specific first.
    fn resolve(&self, arg: &str) -> Option<String> {
        if arg.contains('@') {
            return Some(arg.to_owned());
        }
        self.files
            .iter()
            .rev()
            .flat_map(Settings::ids)
            .find(|id| name_of(id) == arg)
    }

    /// Every id the files mention, once, in the order they first appear.
    fn ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for id in self.files.iter().flat_map(Settings::ids) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    fn value_in(&self, scope: PluginScope, id: &str) -> Option<bool> {
        self.file(scope).and_then(|file| file.value(id))
    }

    /// The value of `id` the settings come to: the most specific file that sets it.
    fn effective(&self, id: &str) -> Option<bool> {
        self.files.iter().rev().find_map(|file| file.value(id))
    }

    /// The most specific scope whose settings set `id`.
    fn deciding_scope(&self, id: &str) -> Option<PluginScope> {
        self.files
            .iter()
            .rev()
            .find(|file| file.value(id).is_some())
            .map(|file| file.scope)
    }

    fn enable(&mut self, scope: PluginScope, id: &str, on: bool) -> Result<(), String> {
        match self.file_mut(scope) {
            Some(file) => file.enable(id, on),
            None => Ok(()),
        }
    }

    fn set_option(
        &mut self,
        scope: PluginScope,
        id: &str,
        key: &str,
        value: Node,
    ) -> Result<(), String> {
        match self.file_mut(scope) {
            Some(file) => file.set_option(id, key, value),
            None => Ok(()),
        }
    }

    fn default_option(
        &mut self,
        scope: PluginScope,
        id: &str,
        key: &str,
        value: Node,
    ) -> Result<(), String> {
        match self.file_mut(scope) {
            Some(file) => file.default_option(id, key, value),
            None => Ok(()),
        }
    }

    /// Takes the ids `matches` keeps out of `enabledPlugins`, in `scope` or in every file.
    fn forget(&mut self, scope: Option<PluginScope>, matches: impl Fn(&str) -> bool) {
        for file in self
            .files
            .iter_mut()
            .filter(|file| scope.is_none_or(|scope| file.scope == scope))
        {
            file.forget(&matches);
        }
    }

    fn declare_market(
        &mut self,
        scope: PluginScope,
        name: &str,
        source: Node,
    ) -> Result<(), String> {
        match self.file_mut(scope) {
            Some(file) => file.declare_market(name, source),
            None => Ok(()),
        }
    }

    fn drop_market(&mut self, name: &str) {
        for file in &mut self.files {
            file.drop_market(name);
        }
    }

    /// Writes the files that changed.
    fn save(&self) -> Result<(), String> {
        self.files.iter().try_for_each(Settings::save)
    }
}

fn remove_dir(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{} cannot be removed: {error}", dir.display())),
    }
}

fn name_of(id: &str) -> &str {
    id.split('@').next().unwrap_or(id)
}

/// The outcome of a command that changes something, said as Claude Code says it: a line of
/// text, or with `--json` one line of JSON on stdout (and the failure on stderr too).
struct Report {
    /// What the human output says before the outcome: `Installing plugin "x"...`.
    progress: Option<String>,
    /// Whether the progress is a line still open, which a failure ends.
    open: bool,
    fields: Vec<(String, Node)>,
    extras: Vec<(String, Node)>,
    /// What a failure's message follows: `Failed to enable plugin "x"`.
    failure: String,
    message: String,
    ok: bool,
}

impl Report {
    fn new(command: &str, failure: String) -> Self {
        Self {
            progress: None,
            open: true,
            fields: vec![("command".into(), Node::Scalar(command.into()))],
            extras: Vec::new(),
            failure,
            message: String::new(),
            ok: false,
        }
    }

    /// A field of the JSON line, before `message`.
    fn field(&mut self, key: &str, value: impl Into<Value>) {
        self.fields
            .push((key.to_owned(), Node::Scalar(value.into())));
    }

    /// What the human output says first, the outcome on its line.
    fn progress(&mut self, text: String) {
        self.progress = Some(text);
    }

    /// What the human output says first, as lines of their own.
    fn progress_lines(&mut self, text: String) {
        self.progress = Some(text);
        self.open = false;
    }

    /// A field of the JSON line, after `message`.
    fn extra(&mut self, key: &str, value: Node) {
        self.extras.push((key.to_owned(), value));
    }

    pub(super) fn succeeded(&self) -> bool {
        self.ok
    }

    pub(super) fn message(&self) -> &str {
        &self.message
    }

    fn ok(mut self, message: String) -> Self {
        self.ok = true;
        self.message = message;
        self
    }

    /// A command source that did not run: its refusal, with the command as shown.
    fn refused(mut self, refusal: super::command_source::Refusal) -> Self {
        if let Some(shown) = refusal.shown
            && let Ok(node) = serde_json::from_value::<Node>(shown)
        {
            self.extra("shownCommand", node);
        }
        self.failed(refusal.message, refusal.code)
    }

    fn failed(mut self, message: String, code: &str) -> Self {
        self.message = message;
        self.extras
            .insert(0, ("failureCode".into(), Node::Scalar(code.into())));
        self
    }

    fn print(self, json: bool, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        if json {
            let outcome = match self.ok {
                true => "ok",
                false => "failed",
            };
            let mut entries = self.fields.clone();
            // `outcome` comes second, but after the name of a marketplace it failed to remove.
            let at = match self.fields.get(1) {
                Some((key, _)) if key == "marketplace" && !self.ok => 2,
                _ => 1,
            };
            entries.insert(at, ("outcome".into(), Node::Scalar(outcome.into())));
            entries.push(("message".into(), Node::Scalar(self.message.clone().into())));
            entries.extend(self.extras.iter().cloned());
            let line = serde_json::to_string(&Node::Object(entries)).unwrap_or_default();
            let _ = writeln!(out, "{line}");
        }
        let progress = self.progress.as_ref().filter(|_| !json);
        if let Some(progress) = progress {
            let _ = write!(out, "{progress}");
            let _ = out.flush();
        }
        match self.ok {
            true if !json => {
                let _ = writeln!(out, "✔ {}", self.message);
            }
            true => {}
            false => {
                let _ = match self.failure.is_empty() {
                    true => writeln!(err, "✘ {}", self.message),
                    false => writeln!(err, "✘ {}: {}", self.failure, self.message),
                };
                // The line the progress began ends after the failure, as Claude Code ends it.
                if progress.is_some() && self.open {
                    let _ = writeln!(out);
                }
            }
        }
        i32::from(!self.ok)
    }
}

/// A record of `installed_plugins.json`, as `plugin list` shows it.
struct Listed {
    id: String,
    entry: Node,
    enabled: bool,
    project_enabled: bool,
    /// The plugin's folder in its local marketplace, read in place of the cached copy.
    folder: Option<PathBuf>,
    folder_version: Option<String>,
    /// The MCP servers it declares, as written.
    mcp_servers: Option<Node>,
    error: Option<String>,
}

impl Listed {
    fn new(id: &str, entry: &Node, known: &Value, settings: &SettingsSet) -> Self {
        let enabled = settings.effective(id) == Some(true);
        let project_enabled = settings.value_in(PluginScope::Project, id) == Some(true);
        let folder = from_folder_market(known, id);
        let market = id.split_once('@').map_or("", |(_, market)| market);
        let folder_market = known[market]["source"]["source"] == "directory";
        let root = folder.clone().or_else(|| {
            entry
                .get("installPath")
                .and_then(Node::as_str)
                .map(PathBuf::from)
        });
        let error = match (&root, folder_market && folder.is_none()) {
            _ if !enabled => None,
            (_, true) => Some(format!(
                "Plugin {} not found in marketplace {market}",
                name_of(id)
            )),
            (Some(root), false) if root.is_dir() => None,
            (root, false) => Some(format!(
                "Plugin directory not found at path: {}. Check that the marketplace entry has \
                 the correct path.",
                root.as_deref().unwrap_or(Path::new("")).display()
            )),
        };
        let mcp_servers = root.as_deref().and_then(servers_of);
        let folder_version = match (&folder, enabled) {
            (Some(folder), true) => read_json(&folder.join(".claude-plugin/plugin.json"))
                .ok()
                .flatten()
                .and_then(|manifest| manifest["version"].as_str().map(str::to_owned)),
            _ => None,
        };
        Self {
            id: id.to_owned(),
            entry: entry.clone(),
            enabled,
            project_enabled,
            folder,
            folder_version,
            mcp_servers,
            error,
        }
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.entry.get(key).and_then(Node::as_str)
    }

    fn text(&self) -> String {
        let mut text = format!("  ❯ {}\n", self.id);
        if let Some(version) = self.get("version") {
            text.push_str(&format!("    Version: {version}\n"));
        }
        if let Some(folder) = &self.folder {
            text.push_str(&format!("    Read from: {}\n", folder.display()));
        }
        if let Some(scope) = self.get("scope") {
            text.push_str(&format!("    Scope: {scope}\n"));
        }
        let status = match (&self.error, self.enabled) {
            (Some(_), _) => "✘ failed to load",
            (None, true) => "✔ enabled",
            (None, false) => "✘ disabled",
        };
        text.push_str(&format!("    Status: {status}\n"));
        if let Some(error) = &self.error {
            text.push_str(&format!("    Error: {error}\n"));
        }
        text.push('\n');
        text
    }

    fn json(&self) -> Node {
        let text = |value: &str| Node::Scalar(value.into());
        let mut entries = vec![("id".to_owned(), text(&self.id))];
        for key in ["version", "scope"] {
            if let Some(value) = self.entry.get(key) {
                entries.push((key.to_owned(), value.clone()));
            }
        }
        entries.push(("enabled".into(), Node::Scalar(self.enabled.into())));
        if let Some(value) = self.entry.get("installPath") {
            entries.push(("installPath".into(), value.clone()));
        }
        if let Some(folder) = &self.folder {
            entries.push(("readFromFolder".into(), text(&folder.display().to_string())));
        }
        if let Some(version) = &self.folder_version {
            entries.push(("folderVersion".into(), text(version)));
        }
        for key in ["installedAt", "lastUpdated", "projectPath"] {
            if let Some(value) = self.entry.get(key) {
                entries.push((key.to_owned(), value.clone()));
            }
        }
        if let Some(servers) = &self.mcp_servers {
            entries.push(("mcpServers".into(), servers.clone()));
        }
        if let Some(error) = &self.error {
            entries.push(("errors".into(), Node::Array(vec![text(error)])));
        }
        entries.push((
            "projectEnabled".into(),
            Node::Scalar(self.project_enabled.into()),
        ));
        Node::Object(entries)
    }
}

/// The MCP servers a plugin at `root` declares, as written: those of its `.mcp.json`, then
/// those its manifest holds; `None` when it has none.
fn servers_of(root: &Path) -> Option<Node> {
    let mut servers = Vec::new();
    let mut take = |node: Node| {
        let list = match node.get("mcpServers") {
            Some(Node::Object(list)) => list.clone(),
            _ => match node {
                Node::Object(list) => list,
                _ => Vec::new(),
            },
        };
        for (name, server) in list {
            servers.retain(|(known, _): &(String, Node)| *known != name);
            servers.push((name, server));
        }
    };
    if let Ok(node) = ordered::read(&root.join(".mcp.json")) {
        take(node);
    }
    if let Ok(manifest) = ordered::read(&root.join(".claude-plugin/plugin.json"))
        && let Some(inline @ Node::Object(_)) = manifest.get("mcpServers")
    {
        take(inline.clone());
    }
    (!servers.is_empty()).then_some(Node::Object(servers))
}

/// A marketplace of `marketplace list`, as text.
fn market_text(name: &str, entry: Option<&Node>) -> String {
    let source = entry.and_then(|entry| entry.get("source"));
    let field = |key: &str| {
        source
            .and_then(|source| source.get(key))
            .and_then(Node::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let at_ref = match field("ref").as_str() {
        "" => String::new(),
        reference => format!("@{reference}"),
    };
    let line = match field("source").as_str() {
        "github" => Some(format!("GitHub ({}{at_ref})", field("repo"))),
        "git" => Some(format!("Git ({}{at_ref})", field("url"))),
        "url" => Some(format!("URL ({})", field("url"))),
        "directory" => Some(format!("Folder ({})", field("path"))),
        "file" => Some(format!("File ({})", field("path"))),
        _ => None,
    };
    match line {
        Some(line) => format!("  ❯ {name}\n    Source: {line}\n\n"),
        None => format!("  ❯ {name}\n\n"),
    }
}

/// A marketplace of `marketplace list --json`.
fn market_json(name: &str, entry: Option<&Node>) -> Node {
    let source = entry.and_then(|entry| entry.get("source"));
    let field = |key: &str| source.and_then(|source| source.get(key)).cloned();
    let kind = field("source");
    let mut entries = vec![("name".to_owned(), Node::Scalar(name.into()))];
    entries.extend(kind.clone().map(|kind| ("source".to_owned(), kind)));
    let extra = match kind.as_ref().and_then(Node::as_str) {
        Some("github") => "repo",
        Some("git" | "url") => "url",
        Some("directory" | "file") => "path",
        _ => "",
    };
    entries.extend(field(extra).map(|value| (extra.to_owned(), value)));
    if matches!(kind.as_ref().and_then(Node::as_str), Some("github" | "git")) {
        entries.extend(field("ref").map(|value| ("ref".to_owned(), value)));
    }
    entries.extend(
        entry
            .and_then(|entry| entry.get("installLocation"))
            .cloned()
            .map(|value| ("installLocation".to_owned(), value)),
    );
    Node::Object(entries)
}

#[path = "inspect.rs"]
mod inspect;
#[path = "install.rs"]
mod install;
#[path = "update.rs"]
mod update;

#[cfg(test)]
#[path = "manage_tests.rs"]
mod tests;

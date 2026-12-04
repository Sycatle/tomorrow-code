//! Where MCP servers are declared, as Claude Code does: `.mcp.json` of the project, `mcpServers`
//! of `~/.claude.json` (global, and per project), and `--mcp-config`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::options::Options;
use crate::transport::{self, ServerTransport};

/// Where a server is declared. A later scope overrides an earlier one of the same name:
/// user, then project, then local, then `--mcp-config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// `mcpServers` of the project entry of `~/.claude.json`, private to the user.
    Local,
    /// `.mcp.json` at the root of the project, shared through version control.
    Project,
    /// `mcpServers` at the top of `~/.claude.json`, for every project.
    User,
    /// `--mcp-config`.
    Dynamic,
    /// The `.mcp.json` or the `mcpServers` of an enabled plugin.
    Plugin,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Project => "project",
            Self::User => "user",
            Self::Dynamic => "dynamic",
            Self::Plugin => "plugin",
        }
    }

    /// The wording of `claude mcp get`.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Local => "Local config (private to you in this project)",
            Self::Project => "Project config (shared via .mcp.json)",
            Self::User => "User config (available in all your projects)",
            Self::Dynamic => "Dynamic config (--mcp-config)",
            Self::Plugin => "Plugin config (from an enabled plugin)",
        }
    }
}

/// Where the files live: the project directory, `~/.claude.json` and `~/.claude/settings.json`, or
/// both in `$CLAUDE_CONFIG_DIR`.
#[derive(Debug, Clone)]
pub struct Paths {
    pub(crate) cwd: PathBuf,
    /// `None` leaves the user and local scopes empty.
    pub(crate) claude_json: Option<PathBuf>,
    /// The user's `settings.json` of Claude Code.
    user_settings: Option<PathBuf>,
    /// `--settings`, over the files.
    flag: Option<Value>,
}

impl Paths {
    /// `$CLAUDE_CONFIG_DIR/.claude.json` and `$CLAUDE_CONFIG_DIR/settings.json` when the variable
    /// is set, else `~/.claude.json` and `~/.claude/settings.json`.
    pub fn from_env(cwd: PathBuf, env: &HashMap<String, String>) -> Self {
        let set = |key: &str| env.get(key).filter(|dir| !dir.is_empty()).map(Path::new);
        let (claude_json, user_settings) = match (set("CLAUDE_CONFIG_DIR"), set("HOME")) {
            (Some(dir), _) => (
                Some(dir.join(".claude.json")),
                Some(dir.join("settings.json")),
            ),
            (None, Some(home)) => (
                Some(home.join(".claude.json")),
                Some(home.join(".claude").join("settings.json")),
            ),
            (None, None) => (None, None),
        };
        Self {
            cwd,
            claude_json,
            user_settings,
            flag: None,
        }
    }

    /// Adds the settings of `--settings` (a JSON object), the strongest level.
    #[must_use]
    pub fn with_flag(mut self, json: &str) -> Self {
        self.flag = serde_json::from_str::<Value>(json)
            .ok()
            .filter(Value::is_object);
        self
    }

    /// `~/.claude/ide` (or in `$CLAUDE_CONFIG_DIR`): where the extensions of IDEs write their locks.
    pub(crate) fn ide_dir(&self) -> Option<PathBuf> {
        Some(self.user_settings.as_ref()?.parent()?.join("ide"))
    }

    /// The project's `.claude/settings.local.json`, private to the user.
    fn local_settings(&self) -> PathBuf {
        self.cwd.join(".claude").join("settings.local.json")
    }

    /// The settings files of Claude Code, the strongest first: local, project, user.
    fn settings_files(&self) -> impl Iterator<Item = PathBuf> {
        [
            Some(self.local_settings()),
            Some(self.cwd.join(".claude").join("settings.json")),
            self.user_settings.clone(),
        ]
        .into_iter()
        .flatten()
    }

    /// The file a scope is written to.
    pub fn file(&self, scope: Scope) -> Option<PathBuf> {
        match scope {
            Scope::Project => Some(self.cwd.join(".mcp.json")),
            Scope::Local | Scope::User => self.claude_json.clone(),
            Scope::Dynamic | Scope::Plugin => None,
        }
    }
}

/// A server as declared, with its configuration checked and its `${VAR}` expanded.
#[derive(Debug)]
pub(crate) struct Declared {
    pub(crate) name: String,
    pub(crate) scope: Scope,
    /// `Err` is why the entry cannot be used: the server is then reported as failed.
    pub(crate) transport: Result<Box<dyn ServerTransport>, String>,
    pub(crate) options: Options,
}

#[derive(Debug, Default)]
pub(crate) struct Config {
    pub(crate) servers: Vec<Declared>,
    /// Files that could not be read: their servers are missing.
    pub(crate) warnings: Vec<String>,
    /// The `--mcp-config` entries that failed validation.
    pub(crate) errors: Vec<ConfigError>,
}

impl Config {
    /// The servers of type `sdk` get the SDK client that hosts them, and those it named in
    /// `initialize` without another entry join as `--mcp-config` ones.
    pub(crate) fn host_sdk_servers(&mut self, sdk: Option<&crate::SdkServers>) {
        let host = sdk.map(|sdk| sdk.host.clone());
        for declared in &mut self.servers {
            if declared
                .transport
                .as_ref()
                .is_ok_and(|transport| transport.kind() == "sdk")
            {
                declared.transport = Ok(Box::new(crate::sdk::SdkServer::new(
                    declared.name.clone(),
                    host.clone(),
                )));
            }
        }
        for name in sdk.map(|sdk| sdk.names.as_slice()).unwrap_or_default() {
            if self.servers.iter().all(|declared| &declared.name != name) {
                self.servers.push(Declared {
                    name: name.clone(),
                    scope: Scope::Dynamic,
                    transport: Ok(Box::new(crate::sdk::SdkServer::new(
                        name.clone(),
                        host.clone(),
                    ))),
                    options: Options::default(),
                });
            }
        }
    }
}

/// An `--mcp-config` entry that failed validation, as the `mcp_server_errors` of Claude Code's
/// `system/init` line gives it: the server is reported as failed and left out of `mcp_servers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub name: String,
    /// Claude Code's category: `unknown_type` or `invalid_config`.
    pub kind: &'static str,
    pub message: String,
}

impl ConfigError {
    fn of(name: &str, raw: &Value, why: &str) -> Self {
        let known = ["stdio", "http", "sse"];
        let kind = match raw.get("type").and_then(Value::as_str) {
            Some(kind) if !known.contains(&kind) => "unknown_type",
            _ => "invalid_config",
        };
        Self {
            name: name.to_string(),
            kind,
            message: format!("Skipped \u{2014} invalid MCP server config for \"{name}\": {why}"),
        }
    }
}

/// Raw entries by name, with the scope each was taken from.
pub(crate) type RawServers = BTreeMap<String, (Scope, Value)>;

/// The servers of every scope, or only those of `--mcp-config` with `strict`, unparsed and merged
/// by name; those of the plugins (`plugin:<plugin>:<server>`) come first. An `--mcp-config` that
/// cannot be read is an error: the user named it.
pub(crate) fn merged(
    paths: &Paths,
    dynamic: &[String],
    strict: bool,
    plugins: &Map<String, Value>,
) -> Result<(RawServers, Vec<String>), String> {
    let mut warnings = Vec::new();
    let mut layers = Vec::<(Scope, Map<String, Value>)>::new();
    if !strict {
        layers.push((Scope::Plugin, plugins.clone()));
        let mut layer = |scope: Scope, servers: Result<Map<String, Value>, String>| match servers {
            Ok(servers) => layers.push((scope, servers)),
            Err(warning) => warnings.push(warning),
        };
        layer(Scope::User, read_scope(paths, Scope::User));
        // Several `.mcp.json` up the tree: the nearest one wins.
        for dir in paths.cwd.ancestors().collect::<Vec<_>>().into_iter().rev() {
            layer(Scope::Project, read_servers(&dir.join(".mcp.json"), None));
        }
        layer(Scope::Local, read_scope(paths, Scope::Local));
    }
    for source in dynamic {
        layers.push((Scope::Dynamic, read_dynamic(source)?));
    }
    let merged = layers
        .into_iter()
        .flat_map(|(scope, servers)| {
            servers
                .into_iter()
                .map(move |(name, raw)| (name, (scope, raw)))
        })
        .collect();
    Ok((merged, warnings))
}

/// [`merged`], each entry checked and with its `${VAR}` expanded.
pub(crate) fn load(
    paths: &Paths,
    dynamic: &[String],
    strict: bool,
    plugins: &Map<String, Value>,
    env: &HashMap<String, String>,
) -> Result<Config, String> {
    let (merged, warnings) = merged(paths, dynamic, strict, plugins)?;
    let mut errors = Vec::new();
    let servers = merged
        .into_iter()
        .map(|(name, (scope, raw))| {
            let transport =
                transport::parse(&raw).and_then(|transport| transport::expand(transport, env));
            if let (Scope::Dynamic, Err(why)) = (scope, &transport) {
                errors.push(ConfigError::of(&name, &raw, why));
            }
            Declared {
                transport,
                name,
                scope,
                options: Options::of(&raw),
            }
        })
        .collect();
    Ok(Config {
        servers,
        warnings,
        errors,
    })
}

/// The servers declared in one scope, unparsed.
/// Whether a server of that name is declared in `scope`.
pub fn declared(paths: &Paths, scope: Scope, name: &str) -> Result<bool, String> {
    Ok(read_scope(paths, scope)?.contains_key(name))
}

/// Declares the server `name` in `scope`, as `tmrw import` brings it from another tool: a name
/// already declared there is left as it is, and `false` says so.
pub fn import_server(
    paths: &Paths,
    scope: Scope,
    name: &str,
    entry: Value,
) -> Result<bool, String> {
    if declared(paths, scope, name)? {
        return Ok(false);
    }
    crate::transport::parse(&entry)?;
    write_server(paths, scope, name, Some(entry))?;
    Ok(true)
}

pub(crate) fn read_scope(paths: &Paths, scope: Scope) -> Result<Map<String, Value>, String> {
    let user_file = paths.claude_json.as_deref();
    match scope {
        Scope::Project => read_servers(&paths.cwd.join(".mcp.json"), None),
        Scope::User => user_file.map_or(Ok(Map::new()), |file| read_servers(file, None)),
        Scope::Local => {
            user_file.map_or(Ok(Map::new()), |file| read_servers(file, Some(&paths.cwd)))
        }
        Scope::Dynamic | Scope::Plugin => Ok(Map::new()),
    }
}

/// `mcpServers` of a file, or of one project entry of `~/.claude.json`.
fn read_servers(file: &Path, project: Option<&Path>) -> Result<Map<String, Value>, String> {
    let Some(root) = read_json(file)? else {
        return Ok(Map::new());
    };
    let holder = match project {
        Some(project) => root["projects"]
            .get(project.to_string_lossy().as_ref())
            .or_else(|| {
                let real = project.canonicalize().ok()?;
                root["projects"].get(real.to_string_lossy().as_ref())
            }),
        None => Some(&root),
    };
    Ok(holder
        .and_then(|holder| holder["mcpServers"].as_object())
        .cloned()
        .unwrap_or_default())
}

fn read_json(file: &Path) -> Result<Option<Value>, String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", file.display())),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| format!("{}: invalid JSON: {error}", file.display()))
}

/// A `--mcp-config` value: inline JSON or the path of a file, of the shape `{"mcpServers": {...}}`.
fn read_dynamic(source: &str) -> Result<Map<String, Value>, String> {
    let root = if source.trim_start().starts_with('{') {
        serde_json::from_str::<Value>(source)
            .map_err(|error| format!("Invalid MCP configuration: {error}"))?
    } else {
        read_json(Path::new(source))
            .map_err(|error| format!("Invalid MCP configuration: {error}"))?
            .ok_or_else(|| format!("Invalid MCP configuration: {source} does not exist"))?
    };
    root["mcpServers"]
        .as_object()
        .cloned()
        .ok_or_else(|| format!("Invalid MCP configuration: {source} has no \"mcpServers\" object"))
}

/// Writes `entry` under `name` in a scope, or removes it when `entry` is `None`. Everything else
/// in the file stays as it is. Returns whether the name was there before.
pub(crate) fn write_server(
    paths: &Paths,
    scope: Scope,
    name: &str,
    entry: Option<Value>,
) -> Result<bool, String> {
    let file = paths
        .file(scope)
        .ok_or_else(|| format!("no file for the {} scope", scope.name()))?;
    // A shared `.mcp.json` is created readable; `~/.claude.json` holds credentials and is private.
    let new_mode = if scope == Scope::Project {
        0o644
    } else {
        0o600
    };
    edit(&file, new_mode, |object| {
        let holder = if scope == Scope::Local {
            let project = paths.cwd.to_string_lossy().into_owned();
            let projects = object
                .entry("projects")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or("\"projects\" is not an object")?;
            projects
                .entry(project)
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or("the project entry is not an object")?
        } else {
            object
        };
        let servers = holder
            .entry("mcpServers")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or("\"mcpServers\" is not an object")?;
        Ok(match entry {
            Some(entry) => servers.insert(name.to_string(), entry).is_some(),
            None => servers.remove(name).is_some(),
        })
    })
}

/// The keys where Claude Code keeps the approvals and rejections of the `.mcp.json` servers.
const PROJECT_CHOICES: [&str; 3] = [
    "enabledMcpjsonServers",
    "disabledMcpjsonServers",
    "enableAllProjectMcpServers",
];

/// What the user chose about the servers of this project, where Claude Code stores it: the
/// `.mcp.json` servers rejected (`disabledMcpjsonServers` of the settings files, or of the project
/// entry of `~/.claude.json` where older versions kept it), and the servers cut with
/// `/mcp disable` (`disabledMcpServers` of the project entry). tmrw asks no approval: a project
/// server connects unless it was rejected.
#[derive(Debug, Default)]
pub(crate) struct Choices {
    rejected: BTreeSet<String>,
    disabled: BTreeSet<String>,
}

impl Choices {
    /// Files that cannot be read count as choosing nothing.
    pub(crate) fn load(paths: &Paths) -> Self {
        let names = |value: Option<&Value>| -> Vec<String> {
            value
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|name| name.as_str().map(String::from))
                .collect()
        };
        let mut choices = Self::default();
        let project = project_entry(paths);
        for settings in paths
            .flag
            .clone()
            .into_iter()
            .chain(
                paths
                    .settings_files()
                    .filter_map(|file| read_json(&file).ok().flatten()),
            )
            .chain(project.clone())
        {
            choices
                .rejected
                .extend(names(settings.get("disabledMcpjsonServers")));
        }
        if let Some(project) = &project {
            choices
                .disabled
                .extend(names(project.get("disabledMcpServers")));
        }
        choices
    }

    /// Whether the server stays off: a rejected `.mcp.json` server, or one cut with `/mcp disable`.
    pub(crate) fn keeps_off(&self, name: &str, scope: Scope) -> bool {
        self.disabled.contains(name) || (scope == Scope::Project && self.rejected.contains(name))
    }
}

/// The entry of this project in `~/.claude.json`, under its path or its real path.
fn project_entry(paths: &Paths) -> Option<Value> {
    let root = read_json(paths.claude_json.as_deref()?).ok()??;
    project_keys(paths)
        .into_iter()
        .find_map(|key| root["projects"].get(&key).cloned())
}

/// The names this project may have in `projects` of `~/.claude.json`.
fn project_keys(paths: &Paths) -> Vec<String> {
    let mut keys = vec![paths.cwd.to_string_lossy().into_owned()];
    if let Ok(real) = paths.cwd.canonicalize() {
        let real = real.to_string_lossy().into_owned();
        if real != keys[0] {
            keys.push(real);
        }
    }
    keys
}

/// `claude mcp reset-project-choices`: forgets the approvals and rejections of the `.mcp.json`
/// servers kept for this project, in the project entry of `~/.claude.json` and in
/// `.claude/settings.local.json`. Returns the `.mcp.json` servers that other settings files still
/// reject.
pub(crate) fn reset_project_choices(paths: &Paths) -> Result<Vec<String>, String> {
    let holds = |value: &Value| PROJECT_CHOICES.iter().any(|key| value.get(key).is_some());
    if let Some(file) = &paths.claude_json
        && project_entry(paths).is_some_and(|entry| holds(&entry))
    {
        edit(file, 0o600, |root| {
            let Some(projects) = root.get_mut("projects").and_then(Value::as_object_mut) else {
                return Ok(());
            };
            for key in project_keys(paths) {
                if let Some(entry) = projects.get_mut(&key).and_then(Value::as_object_mut) {
                    PROJECT_CHOICES.iter().for_each(|choice| {
                        entry.remove(*choice);
                    });
                }
            }
            Ok(())
        })
        .map_err(|error| {
            format!(
                "legacy approvals in ~/.claude.json could not be cleared ({error}). Nothing was \
                 changed."
            )
        })?;
    }
    let local = paths.local_settings();
    if read_json(&local)
        .ok()
        .flatten()
        .is_some_and(|value| holds(&value))
    {
        edit(&local, 0o644, |settings| {
            PROJECT_CHOICES.iter().for_each(|choice| {
                settings.remove(*choice);
            });
            Ok(())
        })
        .map_err(|error| {
            format!(
                "{error} (legacy approvals in ~/.claude.json were cleared; local settings were not)"
            )
        })?;
    }
    let choices = Choices::load(paths);
    Ok(read_scope(paths, Scope::Project)?
        .keys()
        .filter(|name| choices.keeps_off(name, Scope::Project))
        .cloned()
        .collect())
}

/// The servers declared for the project of `paths`, plugins aside, by name: the scope that wins
/// and whether the user keeps it off. What the extensions of the web list, without a manager.
pub fn listed(paths: &Paths) -> Vec<(String, Scope, bool)> {
    let Ok((merged, _)) = merged(paths, &[], false, &Map::new()) else {
        return Vec::new();
    };
    let choices = Choices::load(paths);
    merged
        .into_iter()
        .map(|(name, (scope, _))| {
            let off = choices.keeps_off(&name, scope);
            (name, scope, off)
        })
        .collect()
}

/// Turns a server off or on for the project of `paths`, as `/mcp disable` and `/mcp enable` do,
/// without a manager.
pub fn set_off(paths: &Paths, name: &str, off: bool) -> Result<(), String> {
    keep_off(paths, name, off)
}

/// `/mcp disable` and `/mcp enable`: adds the server to `disabledMcpServers` of the project entry
/// of `~/.claude.json`, or takes it out. Enabling also takes a `.mcp.json` server out of the
/// `disabledMcpjsonServers` of `.claude/settings.local.json`, where a rejection is kept.
pub(crate) fn keep_off(paths: &Paths, name: &str, off: bool) -> Result<(), String> {
    fn without<'a>(list: &'a mut Value, name: &str) -> Option<&'a mut Vec<Value>> {
        let names = list.as_array_mut()?;
        names.retain(|listed| listed.as_str() != Some(name));
        Some(names)
    }
    if let Some(file) = &paths.claude_json {
        let held = project_entry(paths).and_then(|entry| {
            entry["disabledMcpServers"]
                .as_array()
                .map(|names| names.iter().any(|listed| listed.as_str() == Some(name)))
        });
        if off || held == Some(true) {
            let key = project_keys(paths)
                .into_iter()
                .find(|key| {
                    read_json(file)
                        .ok()
                        .flatten()
                        .is_some_and(|root| root["projects"].get(key).is_some())
                })
                .unwrap_or_else(|| paths.cwd.to_string_lossy().into_owned());
            edit(file, 0o600, |root| {
                let entry = root
                    .entry("projects")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("\"projects\" is not an object")?
                    .entry(key)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("the project entry is not an object")?;
                let list = entry
                    .entry("disabledMcpServers")
                    .or_insert_with(|| json!([]));
                let names = without(list, name).ok_or("\"disabledMcpServers\" is not a list")?;
                if off {
                    names.push(json!(name));
                }
                Ok(())
            })?;
        }
    }
    let local = paths.local_settings();
    let rejected = read_json(&local).ok().flatten().is_some_and(|settings| {
        settings["disabledMcpjsonServers"]
            .as_array()
            .is_some_and(|names| names.iter().any(|listed| listed.as_str() == Some(name)))
    });
    if !off && rejected {
        edit(&local, 0o644, |settings| {
            if let Some(list) = settings.get_mut("disabledMcpjsonServers") {
                without(list, name);
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// Changes the JSON object of a file (an empty one when it does not exist) and saves it.
fn edit<T>(
    file: &Path,
    new_mode: u32,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<T, &'static str>,
) -> Result<T, String> {
    let mut root = read_json(file)?.unwrap_or_else(|| json!({}));
    let object = root
        .as_object_mut()
        .ok_or_else(|| format!("{}: not a JSON object", file.display()))?;
    let result = change(object).map_err(|error| format!("{}: {error}", file.display()))?;
    save(file, &root, new_mode).map_err(|error| format!("{}: {error}", file.display()))?;
    Ok(result)
}

/// Replaces the file atomically, keeping its permissions (`new_mode` when it does not exist yet).
/// The temporary file is created with them, so it is never readable by others, even briefly.
fn save(file: &Path, value: &Value, new_mode: u32) -> std::io::Result<()> {
    use std::io::Write;

    let mut text = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    text.push('\n');
    let temp = file.with_extension(format!("tmp-{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode =
            std::fs::metadata(file).map_or(new_mode, |meta| meta.permissions().mode() & 0o777);
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = new_mode;
    options.open(&temp)?.write_all(text.as_bytes())?;
    std::fs::rename(&temp, file).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

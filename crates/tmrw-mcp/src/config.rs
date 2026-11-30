//! Where MCP servers are declared, as Claude Code does: `.mcp.json` of the project, `mcpServers`
//! of `~/.claude.json` (global, and per project), and `--mcp-config`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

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
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Project => "project",
            Self::User => "user",
            Self::Dynamic => "dynamic",
        }
    }

    /// The wording of `claude mcp get`.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Local => "Local config (private to you in this project)",
            Self::Project => "Project config (shared via .mcp.json)",
            Self::User => "User config (available in all your projects)",
            Self::Dynamic => "Dynamic config (--mcp-config)",
        }
    }
}

/// Where the files live: the project directory and `~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`.
#[derive(Debug, Clone)]
pub struct Paths {
    pub cwd: PathBuf,
    /// `None` leaves the user and local scopes empty.
    pub claude_json: Option<PathBuf>,
}

impl Paths {
    /// `$CLAUDE_CONFIG_DIR/.claude.json` when the variable is set, else `~/.claude.json`.
    pub fn from_env(cwd: PathBuf, env: &HashMap<String, String>) -> Self {
        let dir = env
            .get("CLAUDE_CONFIG_DIR")
            .or_else(|| env.get("HOME"))
            .filter(|dir| !dir.is_empty());
        Self {
            cwd,
            claude_json: dir.map(|dir| Path::new(dir).join(".claude.json")),
        }
    }

    /// The file a scope is written to.
    pub fn file(&self, scope: Scope) -> Option<PathBuf> {
        match scope {
            Scope::Project => Some(self.cwd.join(".mcp.json")),
            Scope::Local | Scope::User => self.claude_json.clone(),
            Scope::Dynamic => None,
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
}

#[derive(Debug, Default)]
pub(crate) struct Config {
    pub(crate) servers: Vec<Declared>,
    /// Files that could not be read: their servers are missing.
    pub(crate) warnings: Vec<String>,
}

/// Raw entries by name, with the scope each was taken from.
pub(crate) type RawServers = BTreeMap<String, (Scope, Value)>;

/// The servers of every scope, or only those of `--mcp-config` with `strict`, unparsed and merged
/// by name. An `--mcp-config` that cannot be read is an error: the user named it.
pub(crate) fn merged(
    paths: &Paths,
    dynamic: &[String],
    strict: bool,
) -> Result<(RawServers, Vec<String>), String> {
    let mut warnings = Vec::new();
    let mut layers = Vec::<(Scope, Map<String, Value>)>::new();
    if !strict {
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
    env: &HashMap<String, String>,
) -> Result<Config, String> {
    let (merged, warnings) = merged(paths, dynamic, strict)?;
    Ok(Config {
        servers: merged
            .into_iter()
            .map(|(name, (scope, raw))| Declared {
                transport: transport::parse(&raw)
                    .and_then(|transport| transport::expand(transport, env)),
                name,
                scope,
            })
            .collect(),
        warnings,
    })
}

/// The servers declared in one scope, unparsed.
pub(crate) fn read_scope(paths: &Paths, scope: Scope) -> Result<Map<String, Value>, String> {
    let user_file = paths.claude_json.as_deref();
    match scope {
        Scope::Project => read_servers(&paths.cwd.join(".mcp.json"), None),
        Scope::User => user_file.map_or(Ok(Map::new()), |file| read_servers(file, None)),
        Scope::Local => {
            user_file.map_or(Ok(Map::new()), |file| read_servers(file, Some(&paths.cwd)))
        }
        Scope::Dynamic => Ok(Map::new()),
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
    let mut root = read_json(&file)?.unwrap_or_else(|| json!({}));
    let Some(object) = root.as_object_mut() else {
        return Err(format!("{}: not a JSON object", file.display()));
    };
    let holder = if scope == Scope::Local {
        let project = paths.cwd.to_string_lossy().into_owned();
        let projects = object
            .entry("projects")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| format!("{}: \"projects\" is not an object", file.display()))?;
        projects
            .entry(project)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| format!("{}: the project entry is not an object", file.display()))?
    } else {
        object
    };
    let servers = holder
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("{}: \"mcpServers\" is not an object", file.display()))?;
    let existed = match entry {
        Some(entry) => servers.insert(name.to_string(), entry).is_some(),
        None => servers.remove(name).is_some(),
    };
    // A shared `.mcp.json` is created readable; `~/.claude.json` holds credentials and is private.
    let new_mode = if scope == Scope::Project {
        0o644
    } else {
        0o600
    };
    save(&file, &root, new_mode).map_err(|error| format!("{}: {error}", file.display()))?;
    Ok(existed)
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

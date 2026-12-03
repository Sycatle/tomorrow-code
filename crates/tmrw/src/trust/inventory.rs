//! What a folder brings that runs or applies without asking: the commands of its hooks, its MCP
//! servers, its helpers, its allow rules, its added directories and the plugins it enables. Each
//! is a [`Key`], the same in the inventory, in `trust.json` and in what a grant keeps.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tmrw_policy::SettingsFiles;
use tmrw_tools::{ExtensionRoots, Skills, load_agents};

/// Where a project keeps its `.rules` files, from its root.
pub const PROJECT_RULES: &str = ".codex/rules";

/// The kinds of what a folder runs, in the order the trust screen shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Hook,
    Server,
    Helper,
    Allow,
    Directory,
    Plugin,
    Rules,
}

impl Kind {
    /// The title of the kind's group on the trust screen.
    pub fn title(self) -> &'static str {
        match self {
            Self::Hook => "Hooks",
            Self::Server => "MCP servers",
            Self::Helper => "Helpers",
            Self::Allow => "Allow rules",
            Self::Directory => "Added directories",
            Self::Plugin => "Plugins",
            Self::Rules => "Execution rules",
        }
    }
}

/// One thing a folder runs or applies, from one start to the next.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Key {
    /// A hook handler: its event, its group's matcher, and what it runs.
    Hook {
        event: String,
        matcher: String,
        command: String,
    },
    /// A `.mcp.json` server: its name, and its command and arguments or its URL.
    Server {
        name: String,
        command: String,
    },
    /// A command the screen runs: `statusLine`.
    Helper {
        name: String,
        command: String,
    },
    Allow {
        rule: String,
    },
    Directory {
        path: String,
    },
    Plugin {
        id: String,
    },
    /// A `.rules` file of the project: its path and the digest of its content.
    Rules {
        file: String,
        digest: String,
    },
}

impl Key {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Hook { .. } => Kind::Hook,
            Self::Server { .. } => Kind::Server,
            Self::Helper { .. } => Kind::Helper,
            Self::Allow { .. } => Kind::Allow,
            Self::Directory { .. } => Kind::Directory,
            Self::Plugin { .. } => Kind::Plugin,
            Self::Rules { .. } => Kind::Rules,
        }
    }

    /// The `.rules` file at `file`, as it reads now.
    pub fn rules(file: &Path) -> Option<Self> {
        let digest = Sha256::digest(std::fs::read(file).ok()?)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Some(Self::Rules {
            file: file.display().to_string(),
            digest,
        })
    }

    /// The `statusLine` that runs `command`.
    pub fn status_line(command: &str) -> Self {
        Self::Helper {
            name: "statusLine".into(),
            command: command.into(),
        }
    }

    fn hook(event: &str, group: &Value, handler: &Value) -> Self {
        Self::Hook {
            event: event.to_owned(),
            matcher: group
                .get("matcher")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            command: handler_text(handler),
        }
    }

    /// How the trust screen names it: `PostToolUse Edit → pnpm prettier`, `db → npx db-mcp`.
    pub fn line(&self) -> String {
        match self {
            Self::Hook {
                event,
                matcher,
                command,
            } => match matcher.as_str() {
                "" | "*" => format!("{event} → {command}"),
                matcher => format!("{event} {matcher} → {command}"),
            },
            Self::Server { name, command } | Self::Helper { name, command } => {
                format!("{name} → {command}")
            }
            Self::Allow { rule } => rule.clone(),
            Self::Directory { path } => path.clone(),
            Self::Plugin { id } => id.clone(),
            Self::Rules { file, .. } => file.clone(),
        }
    }
}

impl fmt::Display for Key {
    /// The form `tomorrow.untrusted_ran` lists: `hook:<event>:<matcher>:<command>`,
    /// `mcp:<name>:<command>`, `helper:statusLine:<command>`, `allow:<rule>`, `directory:<path>`,
    /// `plugin:<id>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hook {
                event,
                matcher,
                command,
            } => write!(f, "hook:{event}:{matcher}:{command}"),
            Self::Server { name, command } => write!(f, "mcp:{name}:{command}"),
            Self::Helper { name, command } => write!(f, "helper:{name}:{command}"),
            Self::Allow { rule } => write!(f, "allow:{rule}"),
            Self::Directory { path } => write!(f, "directory:{path}"),
            Self::Plugin { id } => write!(f, "plugin:{id}"),
            Self::Rules { file, digest } => write!(f, "rules:{file}:{digest}"),
        }
    }
}

/// One thing a folder runs or applies, and the file that declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runnable {
    key: Key,
    file: PathBuf,
}

impl Runnable {
    pub fn key(&self) -> &Key {
        &self.key
    }

    pub fn file(&self) -> &Path {
        &self.file
    }
}

/// What a hook handler runs: its command, its argv, its URL or its prompt.
fn handler_text(handler: &Value) -> String {
    if let Some(args) = handler.get("args").and_then(Value::as_array) {
        let words = args.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        if !words.is_empty() {
            return words.join(" ");
        }
    }
    ["command", "url", "prompt"]
        .into_iter()
        .find_map(|field| handler.get(field)?.as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Calls `found` for each hook handler of a settings file: its key.
fn each_hook(settings: &Value, mut found: impl FnMut(Key)) {
    let Some(events) = settings.get("hooks").and_then(Value::as_object) else {
        return;
    };
    for (event, groups) in events {
        for group in groups.as_array().into_iter().flatten() {
            for handler in group
                .get("hooks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                found(Key::hook(event, group, handler));
            }
        }
    }
}

/// The strings of `permissions.<field>` of a settings file.
fn permission_strings<'a>(settings: &'a Value, field: &str) -> Vec<&'a str> {
    settings
        .get("permissions")
        .and_then(|permissions| permissions.get(field))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// The key of an entry of `permissions.allow` or `permissions.additionalDirectories`.
fn permission_key(field: &str, text: &str) -> Key {
    match field {
        "allow" => Key::Allow { rule: text.into() },
        _ => Key::Directory { path: text.into() },
    }
}

/// The plugins `enabledPlugins` turns on.
fn enabled_plugins(settings: &Value) -> Vec<&str> {
    settings
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, on)| on.as_bool() == Some(true))
        .map(|(id, _)| id.as_str())
        .collect()
}

/// The command of a `statusLine` setting.
fn status_command(settings: &Value) -> Option<&str> {
    settings.get("statusLine")?.get("command")?.as_str()
}

/// What an MCP server entry starts: its command and arguments, or its URL.
fn server_text(entry: &Value) -> String {
    if let Some(url) = entry.get("url").and_then(Value::as_str) {
        return url.to_owned();
    }
    let command = entry.get("command").and_then(Value::as_str).unwrap_or("");
    let args = entry
        .get("args")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    std::iter::once(command)
        .chain(args)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Everything a folder runs or applies without asking, read from the files it brings.
#[derive(Debug, Clone, Default)]
pub struct Inventory {
    items: Vec<Runnable>,
}

impl Inventory {
    /// Reads the settings files of the project `root` (Claude Code's and tmrw's, shared and
    /// local) and the `.mcp.json` files of `cwd` and the folders above it, the nearest first.
    /// A file that cannot be read declares nothing: the policy says what is wrong with it.
    pub fn read(root: &Path, cwd: &Path) -> Self {
        let mut inventory = Self::default();
        for file in SettingsFiles::read_project(root).files() {
            if let Ok(settings) = serde_json::from_str::<Value>(file.json()) {
                inventory.add_settings(file.path(), &settings);
            }
        }
        inventory.add_servers(cwd);
        for file in tmrw_policy::ExecRules::files_in(&root.join(PROJECT_RULES)) {
            if let Some(key) = Key::rules(&file) {
                inventory.push(key, &file);
            }
        }
        inventory.add_frontmatter(cwd);
        inventory
    }

    /// The hooks of the frontmatter of the skills, commands and agents of the project, under
    /// `cwd`, each filed under its own file.
    fn add_frontmatter(&mut self, cwd: &Path) {
        let roots = ExtensionRoots::new(cwd, &[]);
        let skills = Skills::load(&roots);
        let skills = skills
            .iter()
            .filter_map(|skill| Some((skill.file().to_path_buf(), skill.hooks()?.clone())));
        let agents = load_agents(&roots)
            .into_iter()
            .filter_map(|agent| Some((agent.file?, agent.hooks?)));
        for (file, hooks) in skills.chain(agents).collect::<Vec<_>>() {
            let mut keys = Vec::new();
            each_hook(&serde_json::json!({ "hooks": hooks }), |key| keys.push(key));
            for key in keys {
                self.push(key, &file);
            }
        }
    }

    fn push(&mut self, key: Key, file: &Path) {
        if !self.items.iter().any(|item| item.key == key) {
            self.items.push(Runnable {
                key,
                file: file.to_path_buf(),
            });
        }
    }

    fn add_settings(&mut self, file: &Path, settings: &Value) {
        let mut keys = Vec::new();
        each_hook(settings, |key| keys.push(key));
        keys.extend(status_command(settings).map(Key::status_line));
        keys.extend(
            permission_strings(settings, "allow")
                .into_iter()
                .map(|rule| Key::Allow { rule: rule.into() }),
        );
        keys.extend(
            permission_strings(settings, "additionalDirectories")
                .into_iter()
                .map(|path| Key::Directory { path: path.into() }),
        );
        keys.extend(
            enabled_plugins(settings)
                .into_iter()
                .map(|id| Key::Plugin { id: id.into() }),
        );
        for key in keys {
            self.push(key, file);
        }
    }

    /// The servers of the `.mcp.json` files here and above: a nearer file hides a server of the
    /// same name further up, as when they are loaded.
    fn add_servers(&mut self, cwd: &Path) {
        let mut seen = BTreeSet::new();
        for dir in cwd.ancestors() {
            let file = dir.join(".mcp.json");
            let Some(servers) = std::fs::read_to_string(&file)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .and_then(|value| value.get("mcpServers").and_then(Value::as_object).cloned())
            else {
                continue;
            };
            for (name, entry) in servers {
                if seen.insert(name.clone()) {
                    let command = server_text(&entry);
                    self.push(Key::Server { name, command }, &file);
                }
            }
        }
    }

    pub fn items(&self) -> &[Runnable] {
        &self.items
    }

    /// The keys of what the folder runs.
    pub fn keys(&self) -> BTreeSet<Key> {
        self.items.iter().map(|item| item.key.clone()).collect()
    }

    /// The fingerprint of what the folder runs: a change elsewhere in its files leaves it as it
    /// is.
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        for key in self.keys() {
            hash.update(key.to_string().as_bytes());
            hash.update(b"\n");
        }
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The names of the `.mcp.json` servers `kept` does not keep.
    pub(super) fn servers_outside(&self, kept: &dyn Fn(&Key) -> bool) -> BTreeSet<String> {
        self.items
            .iter()
            .filter(|item| !kept(&item.key))
            .filter_map(|item| match &item.key {
                Key::Server { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Takes out of a settings file of the project what `kept` does not keep: hook handlers, the
/// `statusLine`, allow rules, added directories, enabled plugins. Returns the kinds it took.
pub(super) fn sift(settings: &mut Value, kept: &dyn Fn(&Key) -> bool) -> BTreeSet<Kind> {
    let mut taken = BTreeSet::new();
    if let Some(events) = settings.get_mut("hooks").and_then(Value::as_object_mut) {
        for (event, groups) in events.iter_mut() {
            let Some(groups) = groups.as_array_mut() else {
                continue;
            };
            for group in groups.iter_mut() {
                let snapshot = group.clone();
                if let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                    let before = handlers.len();
                    handlers.retain(|handler| kept(&Key::hook(event, &snapshot, handler)));
                    if handlers.len() != before {
                        taken.insert(Kind::Hook);
                    }
                }
            }
            groups.retain(|group| {
                group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .is_none_or(|handlers| !handlers.is_empty())
            });
        }
        events.retain(|_, groups| groups.as_array().is_none_or(|groups| !groups.is_empty()));
    }
    if let Some(command) = status_command(settings)
        && !kept(&Key::status_line(command))
        && let Some(object) = settings.as_object_mut()
    {
        object.remove("statusLine");
        taken.insert(Kind::Helper);
    }
    if let Some(permissions) = settings
        .get_mut("permissions")
        .and_then(Value::as_object_mut)
    {
        for field in ["allow", "additionalDirectories"] {
            if let Some(list) = permissions.get_mut(field).and_then(Value::as_array_mut) {
                list.retain(|entry| {
                    let Some(key) = entry.as_str().map(|text| permission_key(field, text)) else {
                        return true;
                    };
                    let keeps = kept(&key);
                    if !keeps {
                        taken.insert(key.kind());
                    }
                    keeps
                });
            }
        }
    }
    if let Some(plugins) = settings
        .get_mut("enabledPlugins")
        .and_then(Value::as_object_mut)
    {
        let before = plugins.len();
        plugins
            .retain(|id, on| on.as_bool() != Some(true) || kept(&Key::Plugin { id: id.clone() }));
        if plugins.len() != before {
            taken.insert(Kind::Plugin);
        }
    }
    taken
}

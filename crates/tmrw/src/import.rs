//! `tmrw import` and `/import [codex|gemini|cursor|opencode] [--dry-run]`: the instructions, MCP
//! servers, commands, agents and skills of other coding agents, brought into the files of Claude
//! Code, which tmrw reads. Nothing already there is overwritten; `--dry-run` shows without
//! writing.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use serde_json::{Map, Value, json};
use tmrw_mcp::Scope;

/// A tool whose setup can be imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Source {
    Codex,
    Gemini,
    Cursor,
    Opencode,
}

impl Source {
    pub const ALL: [Self; 4] = [Self::Codex, Self::Gemini, Self::Cursor, Self::Opencode];

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Gemini => "Gemini CLI",
            Self::Cursor => "Cursor",
            Self::Opencode => "opencode",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|source| format!("{source:?}").eq_ignore_ascii_case(name))
    }
}

/// What one import brings.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Change {
    /// A file written as it is converted.
    File { to: PathBuf, content: String },
    /// A folder copied as it is (a skill).
    Folder { from: PathBuf, to: PathBuf },
    /// A `CLAUDE.md` that gets an `@` import of the other tool's instructions.
    Instructions { claude_md: PathBuf, line: String },
    /// An MCP server declared in a scope of Claude Code.
    Server {
        scope: Scope,
        name: String,
        entry: Value,
    },
}

/// One thing to import: where it comes from, what kind it is, and what it changes.
#[derive(Debug, Clone)]
pub struct Item {
    source: Source,
    kind: &'static str,
    from: PathBuf,
    change: Change,
}

impl Item {
    pub fn source(&self) -> Source {
        self.source
    }

    /// `MCP server github (~/.codex/config.toml) -> user config`
    pub fn describe(&self) -> String {
        let target = match &self.change {
            Change::File { to, .. } | Change::Folder { to, .. } => to.display().to_string(),
            Change::Instructions { claude_md, line } => {
                format!("{line} in {}", claude_md.display())
            }
            Change::Server { scope, name, .. } => format!("{name} in {} config", scope.name()),
        };
        format!("{} {} -> {target}", self.kind, self.from.display())
    }
}

/// Where the tools keep their setup, and where Claude Code reads it.
#[derive(Debug, Clone)]
pub struct Importer {
    root: PathBuf,
    home: PathBuf,
    claude_dir: PathBuf,
    codex: PathBuf,
    gemini: PathBuf,
    opencode: PathBuf,
    mcp: tmrw_mcp::Paths,
}

impl Importer {
    /// `None` without `HOME`.
    pub fn new(cwd: &Path, vars: &HashMap<String, String>) -> Option<Self> {
        let var = |name: &str| {
            vars.get(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = var("HOME")?;
        let root = tmrw_config::project_root(cwd, Some(&home));
        Some(Self {
            claude_dir: var("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.join(".claude")),
            codex: var("CODEX_HOME").unwrap_or_else(|| home.join(".codex")),
            gemini: var("GEMINI_CLI_HOME")
                .map_or_else(|| home.join(".gemini"), |dir| dir.join(".gemini")),
            opencode: var("XDG_CONFIG_HOME")
                .unwrap_or_else(|| home.join(".config"))
                .join("opencode"),
            mcp: tmrw_mcp::Paths::from_env(root.clone(), vars),
            root,
            home,
        })
    }

    /// What there is to import from `sources`, what is already there left out.
    pub fn plan(&self, sources: &[Source]) -> Vec<Item> {
        let mut items = Vec::new();
        for &source in sources {
            match source {
                Source::Codex => self.codex(&mut items),
                Source::Gemini => self.gemini(&mut items),
                Source::Cursor => self.cursor(&mut items),
                Source::Opencode => self.opencode(&mut items),
            }
        }
        let mut seen = Vec::new();
        items.retain(|item| {
            let fresh = !seen.contains(&item.change) && !self.present(&item.change);
            seen.push(item.change.clone());
            fresh
        });
        items
    }

    /// The tools that have something to import.
    pub fn detect(&self) -> Vec<Source> {
        Source::ALL
            .into_iter()
            .filter(|source| !self.plan(&[*source]).is_empty())
            .collect()
    }

    /// `/import` and `tmrw import`: `args` are the tools and `--dry-run`. Returns the text to
    /// show, and whether something failed.
    pub fn command(&self, args: &str) -> (String, bool) {
        let mut sources = Vec::new();
        let mut dry_run = false;
        for word in args.split_whitespace() {
            match word {
                "--dry-run" => dry_run = true,
                _ => match Source::named(word) {
                    Some(source) => sources.push(source),
                    None => {
                        return (
                            format!(
                                "Unknown source: {word}. Use one of: codex, gemini, cursor, opencode\n"
                            ),
                            true,
                        );
                    }
                },
            }
        }
        if sources.is_empty() {
            sources = Source::ALL.to_vec();
        }
        let items = self.plan(&sources);
        let claude = if self.claude_dir.is_dir() {
            format!(
                "Claude Code: read in place from {}, nothing to import.\n",
                self.claude_dir.display()
            )
        } else {
            String::new()
        };
        if items.is_empty() {
            let names = sources
                .iter()
                .map(|source| source.label())
                .collect::<Vec<_>>()
                .join(", ");
            return (format!("{claude}Nothing to import from {names}.\n"), false);
        }
        if dry_run {
            return (
                claude + &render("Would import (dry run, nothing written):", &items),
                false,
            );
        }
        let (done, failed) = self.apply(&items);
        let mut text = render("Imported:", &done);
        if !failed.is_empty() {
            let _ = writeln!(text, "Failed:");
            for (item, why) in &failed {
                let _ = writeln!(text, "  {}: {why}", item.describe());
            }
        }
        (text, !failed.is_empty())
    }

    /// Writes `items`; returns those written and those that failed, with why.
    pub fn apply(&self, items: &[Item]) -> (Vec<Item>, Vec<(Item, String)>) {
        let mut done = Vec::new();
        let mut failed = Vec::new();
        for item in items {
            match self.write(&item.change) {
                Ok(()) => done.push(item.clone()),
                Err(why) => failed.push((item.clone(), why)),
            }
        }
        (done, failed)
    }

    fn write(&self, change: &Change) -> Result<(), String> {
        let parent = |path: &Path| {
            path.parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .map_err(|error| error.to_string())
        };
        match change {
            Change::File { to, content } => {
                parent(to)?;
                std::fs::write(to, content).map_err(|error| error.to_string())
            }
            Change::Folder { from, to } => copy_dir(from, to).map_err(|error| error.to_string()),
            Change::Instructions { claude_md, line } => {
                parent(claude_md)?;
                let mut text = std::fs::read_to_string(claude_md).unwrap_or_default();
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(line);
                text.push('\n');
                std::fs::write(claude_md, text).map_err(|error| error.to_string())
            }
            Change::Server { scope, name, entry } => {
                tmrw_mcp::import_server(&self.mcp, *scope, name, entry.clone()).map(|_| ())
            }
        }
    }

    /// Whether the change is already made.
    fn present(&self, change: &Change) -> bool {
        match change {
            Change::File { to, .. } | Change::Folder { to, .. } => to.exists(),
            Change::Instructions { claude_md, line } => std::fs::read_to_string(claude_md)
                .is_ok_and(|text| text.lines().any(|known| known.trim() == line)),
            Change::Server { scope, name, .. } => {
                tmrw_mcp::declared(&self.mcp, *scope, name).unwrap_or(true)
            }
        }
    }

    fn user_commands(&self) -> PathBuf {
        self.claude_dir.join("commands")
    }

    fn project_claude(&self) -> PathBuf {
        self.root.join(".claude")
    }

    /// `~/.codex/AGENTS.md`, the project's `AGENTS.md`, the servers of `config.toml`, the prompts
    /// and the skills.
    fn codex(&self, items: &mut Vec<Item>) {
        let source = Source::Codex;
        self.user_instructions(items, source, &self.codex.join("AGENTS.md"));
        self.project_instructions(items, source, "AGENTS.md");
        let config = self.codex.join("config.toml");
        if let Some(table) = std::fs::read_to_string(&config)
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            && let Ok(Value::Object(servers)) = serde_json::to_value(
                table
                    .get("mcp_servers")
                    .cloned()
                    .unwrap_or(toml::Value::Table(toml::Table::new())),
            )
        {
            for (name, server) in servers {
                if let Some(entry) = codex_server(&server) {
                    items.push(server_item(source, &config, Scope::User, name, entry));
                }
            }
        }
        for (from, name) in files(&self.codex.join("prompts"), "md") {
            if let Ok(content) = std::fs::read_to_string(&from) {
                let to = self.user_commands().join(format!("{name}.md"));
                items.push(file_item(source, "command", from, to, content));
            }
        }
        self.skills(items, source, &self.codex.join("skills"), &self.claude_dir);
    }

    /// `GEMINI.md`, the servers of `settings.json`, the TOML commands, the agents and the skills,
    /// the user's and the project's.
    fn gemini(&self, items: &mut Vec<Item>) {
        let source = Source::Gemini;
        let project = self.root.join(".gemini");
        self.user_instructions(items, source, &self.gemini.join("GEMINI.md"));
        self.project_instructions(items, source, "GEMINI.md");
        for (dir, scope) in [(&self.gemini, Scope::User), (&project, Scope::Project)] {
            let file = dir.join("settings.json");
            for (name, server) in json_servers(&file, "mcpServers") {
                if let Some(entry) = gemini_server(&server) {
                    items.push(server_item(source, &file, scope, name, entry));
                }
            }
        }
        for (dir, claude) in [
            (&self.gemini, &self.claude_dir),
            (&project, &self.project_claude()),
        ] {
            for (from, name) in files_deep(&dir.join("commands"), "toml") {
                let Some(content) = std::fs::read_to_string(&from)
                    .ok()
                    .and_then(|text| gemini_command(&text))
                else {
                    continue;
                };
                let to = claude.join("commands").join(format!("{name}.md"));
                items.push(file_item(source, "command", from, to, content));
            }
            self.agents(items, source, &dir.join("agents"), claude);
            self.skills(items, source, &dir.join("skills"), claude);
        }
    }

    /// `.cursorrules`, the rules of `.cursor/rules`, the servers of `mcp.json`, the commands and
    /// the skills.
    fn cursor(&self, items: &mut Vec<Item>) {
        let source = Source::Cursor;
        let user = self.home.join(".cursor");
        let project = self.root.join(".cursor");
        self.project_instructions(items, source, ".cursorrules");
        for (from, name) in files(&project.join("rules"), "mdc") {
            if let Ok(text) = std::fs::read_to_string(&from) {
                let to = self
                    .project_claude()
                    .join("rules")
                    .join(format!("{name}.md"));
                items.push(file_item(source, "rule", from, to, cursor_rule(&text)));
            }
        }
        for (dir, scope) in [(&user, Scope::User), (&project, Scope::Project)] {
            let file = dir.join("mcp.json");
            for (name, server) in json_servers(&file, "mcpServers") {
                if let Some(entry) = claude_server(&server) {
                    items.push(server_item(source, &file, scope, name, entry));
                }
            }
        }
        for (dir, claude) in [
            (&user, &self.claude_dir),
            (&project, &self.project_claude()),
        ] {
            for (from, name) in files(&dir.join("commands"), "md") {
                if let Ok(content) = std::fs::read_to_string(&from) {
                    let to = claude.join("commands").join(format!("{name}.md"));
                    items.push(file_item(source, "command", from, to, content));
                }
            }
            self.skills(items, source, &dir.join("skills"), claude);
        }
    }

    /// `AGENTS.md`, the servers of `opencode.json`, the commands, the agents and the skills.
    fn opencode(&self, items: &mut Vec<Item>) {
        let source = Source::Opencode;
        let project = self.root.join(".opencode");
        self.user_instructions(items, source, &self.opencode.join("AGENTS.md"));
        self.project_instructions(items, source, "AGENTS.md");
        for (file, scope) in [
            (self.opencode.join("opencode.json"), Scope::User),
            (self.root.join("opencode.json"), Scope::Project),
        ] {
            for (name, server) in json_servers(&file, "mcp") {
                if let Some(entry) = opencode_server(&server) {
                    items.push(server_item(source, &file, scope, name, entry));
                }
            }
        }
        for (dir, claude) in [
            (&self.opencode, &self.claude_dir),
            (&project, &self.project_claude()),
        ] {
            for folder in ["command", "commands"] {
                for (from, name) in files(&dir.join(folder), "md") {
                    if let Ok(content) = std::fs::read_to_string(&from) {
                        let to = claude.join("commands").join(format!("{name}.md"));
                        items.push(file_item(source, "command", from, to, content));
                    }
                }
            }
            for folder in ["agent", "agents"] {
                self.agents(items, source, &dir.join(folder), claude);
            }
            for folder in ["skill", "skills"] {
                self.skills(items, source, &dir.join(folder), claude);
            }
        }
    }

    /// The user's instructions of a tool, imported by the user's `CLAUDE.md`.
    fn user_instructions(&self, items: &mut Vec<Item>, source: Source, file: &Path) {
        if file.is_file() {
            items.push(Item {
                source,
                kind: "instructions",
                from: file.to_path_buf(),
                change: Change::Instructions {
                    claude_md: self.claude_dir.join("CLAUDE.md"),
                    line: format!("@{}", file.display()),
                },
            });
        }
    }

    /// The project's instructions of a tool, imported by the project's `CLAUDE.md`. Nothing when
    /// the project's `CLAUDE.md` already names the file.
    fn project_instructions(&self, items: &mut Vec<Item>, source: Source, name: &str) {
        let file = self.root.join(name);
        let claude_md = self.root.join("CLAUDE.md");
        let named = std::fs::read_to_string(&claude_md).is_ok_and(|text| text.contains(name));
        if file.is_file() && !named {
            items.push(Item {
                source,
                kind: "instructions",
                from: file,
                change: Change::Instructions {
                    claude_md,
                    line: format!("@{name}"),
                },
            });
        }
    }

    /// The agents of `dir`, Markdown with a frontmatter, kept with their name and description.
    fn agents(&self, items: &mut Vec<Item>, source: Source, dir: &Path, claude: &Path) {
        for (from, name) in files(dir, "md") {
            if let Ok(text) = std::fs::read_to_string(&from) {
                let to = claude.join("agents").join(format!("{name}.md"));
                items.push(file_item(source, "agent", from, to, agent(&name, &text)));
            }
        }
    }

    /// The skills of `dir`, folders with a `SKILL.md`, copied as they are.
    fn skills(&self, items: &mut Vec<Item>, source: Source, dir: &Path, claude: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut found = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.join("SKILL.md").is_file())
            .filter(|path| {
                !path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'))
            })
            .collect::<Vec<_>>();
        found.sort();
        for from in found {
            let Some(name) = from.file_name() else {
                continue;
            };
            let to = claude.join("skills").join(name);
            items.push(Item {
                source,
                kind: "skill",
                from: from.clone(),
                change: Change::Folder { from, to },
            });
        }
    }
}

/// What the screen of the first launch offers: the tools found, what they bring, and the login
/// when no account is found.
pub struct FirstLaunch {
    importer: Importer,
    found: Vec<(Source, Vec<Item>)>,
    login: bool,
}

impl FirstLaunch {
    pub fn new(importer: Importer, login: bool) -> Self {
        let found = Source::ALL
            .into_iter()
            .map(|source| (source, importer.plan(&[source])))
            .filter(|(_, items)| !items.is_empty())
            .collect();
        Self {
            importer,
            found,
            login,
        }
    }
}

impl tmrw_tui::Onboarding for FirstLaunch {
    fn detected(&self) -> Vec<tmrw_tui::Detected> {
        self.found
            .iter()
            .map(|(source, items)| tmrw_tui::Detected {
                name: source.label().to_owned(),
                items: items.iter().map(Item::describe).collect(),
            })
            .collect()
    }

    fn needs_login(&self) -> bool {
        self.login
    }

    fn import(&self, chosen: &[usize]) -> String {
        let items = chosen
            .iter()
            .filter_map(|index| self.found.get(*index))
            .flat_map(|(_, items)| items.iter().cloned())
            .collect::<Vec<_>>();
        let (done, failed) = self.importer.apply(&items);
        let mut text = render("Imported:", &done);
        for (item, why) in failed {
            let _ = writeln!(text, "Failed: {}: {why}", item.describe());
        }
        text.trim_end().to_owned()
    }
}

fn render(title: &str, items: &[Item]) -> String {
    let mut text = String::new();
    let mut last = None;
    let _ = writeln!(text, "{title}");
    for item in items {
        if last != Some(item.source) {
            let _ = writeln!(text, "  {}", item.source.label());
            last = Some(item.source);
        }
        let _ = writeln!(text, "    {}", item.describe());
    }
    text
}

fn file_item(
    source: Source,
    kind: &'static str,
    from: PathBuf,
    to: PathBuf,
    content: String,
) -> Item {
    Item {
        source,
        kind,
        from,
        change: Change::File { to, content },
    }
}

fn server_item(source: Source, from: &Path, scope: Scope, name: String, entry: Value) -> Item {
    Item {
        source,
        kind: "MCP server",
        from: from.to_path_buf(),
        change: Change::Server { scope, name, entry },
    }
}

/// The files of `dir` with the extension `ext`, sorted, with their stem.
fn files(dir: &Path, ext: &str) -> Vec<(PathBuf, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|found| found == ext))
        .filter_map(|path| {
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            Some((path, stem))
        })
        .collect::<Vec<_>>();
    found.sort();
    found
}

/// The files of `dir` and its folders with the extension `ext`, with their path from `dir`
/// without the extension (`git/commit`), as namespaced commands are.
fn files_deep(dir: &Path, ext: &str) -> Vec<(PathBuf, String)> {
    let mut found = files(dir, ext);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for path in entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
        {
            let Some(folder) = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
            else {
                continue;
            };
            found.extend(
                files_deep(&path, ext)
                    .into_iter()
                    .map(|(file, name)| (file, format!("{folder}/{name}"))),
            );
        }
    }
    found
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

/// The servers under `key` of a JSON file.
fn json_servers(file: &Path, key: &str) -> Vec<(String, Value)> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&tmrw_config::jsonc_to_json(&text)).ok())
        .and_then(|root| root.get(key).and_then(Value::as_object).cloned())
        .map(|servers| servers.into_iter().collect())
        .unwrap_or_default()
}

/// A server in the shape of Claude Code already (Cursor's): a URL without a type is HTTP.
fn claude_server(server: &Value) -> Option<Value> {
    let mut entry = server.as_object()?.clone();
    if entry.contains_key("url") && !entry.contains_key("type") {
        entry.insert("type".into(), json!("http"));
    }
    (entry.contains_key("command") || entry.contains_key("url")).then_some(Value::Object(entry))
}

/// `[mcp_servers.<name>]` of Codex: `command`, `args`, `env`, or `url` with `http_headers`.
fn codex_server(server: &Value) -> Option<Value> {
    let mut entry = Map::new();
    if let Some(command) = server.get("command") {
        entry.insert("command".into(), command.clone());
        entry.insert(
            "args".into(),
            server.get("args").cloned().unwrap_or(json!([])),
        );
        if let Some(env) = server.get("env") {
            entry.insert("env".into(), env.clone());
        }
    } else {
        entry.insert("type".into(), json!("http"));
        entry.insert("url".into(), server.get("url")?.clone());
        if let Some(headers) = server.get("http_headers") {
            entry.insert("headers".into(), headers.clone());
        }
    }
    Some(Value::Object(entry))
}

/// `mcpServers` of Gemini CLI: `command`, `args`, `env`, or `url` (SSE) or `httpUrl`, with
/// `headers`.
fn gemini_server(server: &Value) -> Option<Value> {
    let mut entry = Map::new();
    if let Some(command) = server.get("command") {
        entry.insert("command".into(), command.clone());
        entry.insert(
            "args".into(),
            server.get("args").cloned().unwrap_or(json!([])),
        );
        if let Some(env) = server.get("env") {
            entry.insert("env".into(), env.clone());
        }
        return Some(Value::Object(entry));
    }
    let (kind, url) = match (server.get("httpUrl"), server.get("url")) {
        (Some(url), _) => ("http", url),
        (None, Some(url)) => ("sse", url),
        (None, None) => return None,
    };
    entry.insert("type".into(), json!(kind));
    entry.insert("url".into(), url.clone());
    if let Some(headers) = server.get("headers") {
        entry.insert("headers".into(), headers.clone());
    }
    Some(Value::Object(entry))
}

/// `mcp` of opencode: `{"type": "local", "command": [...], "environment"}` or `{"type":
/// "remote", "url", "headers"}`.
fn opencode_server(server: &Value) -> Option<Value> {
    let mut entry = Map::new();
    match server.get("type").and_then(Value::as_str) {
        Some("remote") => {
            entry.insert("type".into(), json!("http"));
            entry.insert("url".into(), server.get("url")?.clone());
            if let Some(headers) = server.get("headers") {
                entry.insert("headers".into(), headers.clone());
            }
        }
        _ => {
            let mut words = server.get("command")?.as_array()?.iter();
            entry.insert("command".into(), words.next()?.clone());
            entry.insert("args".into(), Value::Array(words.cloned().collect()));
            if let Some(env) = server.get("environment") {
                entry.insert("env".into(), env.clone());
            }
        }
    }
    Some(Value::Object(entry))
}

/// A command of Gemini CLI (`prompt`, `description`), as a Markdown command of Claude Code:
/// `{{args}}` becomes `$ARGUMENTS`.
fn gemini_command(text: &str) -> Option<String> {
    let table = text.parse::<toml::Table>().ok()?;
    let prompt = table
        .get("prompt")?
        .as_str()?
        .replace("{{args}}", "$ARGUMENTS");
    Some(
        match table.get("description").and_then(toml::Value::as_str) {
            Some(description) => format!(
                "---\ndescription: {}\n---\n\n{prompt}\n",
                yaml_string(description)
            ),
            None => format!("{prompt}\n"),
        },
    )
}

/// A rule of Cursor (`.mdc`), as a rule of Claude Code: `globs` become `paths`, a rule that
/// always applies has none.
fn cursor_rule(text: &str) -> String {
    let (fields, body) = frontmatter(text);
    let field = |key: &str| {
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    let mut head = Vec::new();
    if let Some(description) = field("description") {
        head.push(format!("description: {description}"));
    }
    let always = field("alwaysApply").is_some_and(|value| value == "true");
    if let Some(globs) = field("globs").filter(|_| !always) {
        head.push("paths:".to_owned());
        for glob in globs
            .trim_matches(|ch| ch == '[' || ch == ']')
            .split(',')
            .map(|glob| glob.trim().trim_matches('"').trim_matches('\''))
            .filter(|glob| !glob.is_empty())
        {
            head.push(format!("  - {}", yaml_string(glob)));
        }
    }
    match head.is_empty() {
        true => body.to_owned(),
        false => format!("---\n{}\n---\n{body}", head.join("\n")),
    }
}

/// An agent of another tool, with only the fields Claude Code shares with it: its name and
/// description, and its prompt.
fn agent(name: &str, text: &str) -> String {
    let (fields, body) = frontmatter(text);
    let description = fields
        .iter()
        .find(|(key, _)| key == "description")
        .map_or_else(
            || format!("The {name} agent"),
            |(_, value)| value.trim().to_owned(),
        );
    format!("---\nname: {name}\ndescription: {description}\n---\n{body}")
}

/// The `key: value` lines of a `---` frontmatter, and the text after it.
fn frontmatter(text: &str) -> (Vec<(String, String)>, &str) {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (Vec::new(), text);
    };
    let Some(end) = rest.find("\n---") else {
        return (Vec::new(), text);
    };
    let fields = rest[..end]
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(key, _)| !key.starts_with(' '))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect();
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    (fields, body)
}

/// A string YAML reads back as it is.
fn yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_rule_with_globs_becomes_a_rule_with_paths() {
        let rule = "---\ndescription: Rust style\nglobs: src/**/*.rs, tests/*.rs\nalwaysApply: false\n---\nUse anyhow.\n";

        assert_eq!(
            cursor_rule(rule),
            "---\ndescription: Rust style\npaths:\n  - \"src/**/*.rs\"\n  - \"tests/*.rs\"\n---\nUse anyhow.\n"
        );
    }

    #[test]
    fn a_gemini_command_takes_the_arguments_of_claude_code() {
        let command = "description = \"Review\"\nprompt = \"Review {{args}} now\"\n";

        assert_eq!(
            gemini_command(command).unwrap(),
            "---\ndescription: \"Review\"\n---\n\nReview $ARGUMENTS now\n"
        );
    }
}

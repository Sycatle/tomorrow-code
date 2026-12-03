//! `tmrw plugin details` and `tmrw plugin configure`, as `claude plugin` 2.1.330: what an
//! installed plugin holds and costs, and the `userConfig` options it asks for and their values.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::super::read_json;
use super::{Node, PluginHome, name_of, ordered};

/// A skill, command or agent of a plugin, with what it costs.
struct Component {
    name: String,
    always: u64,
    on_invoke: u64,
}

impl Component {
    /// Read from a markdown file: its listing line is always in the context, its body is paid
    /// when it fires.
    fn read(name: String, file: &Path) -> Self {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let (front, body) = match text
            .strip_prefix("---\n")
            .and_then(|t| t.split_once("\n---"))
        {
            Some((front, body)) => (front, body),
            None => ("", text.as_str()),
        };
        let description = front
            .lines()
            .find_map(|line| line.strip_prefix("description:"))
            .map_or("", str::trim);
        let listing = match description.is_empty() {
            true => name.len(),
            false => name.len() + 2 + description.len(),
        };
        Self {
            name,
            always: listing as u64 / 4 + 1,
            on_invoke: body.len() as u64 / 4 + 1,
        }
    }
}

/// What the install folder of a plugin holds.
struct Inventory {
    skills: Vec<Component>,
    agents: Vec<Component>,
    commands: Vec<Component>,
    hooks: Vec<String>,
    mcp: Vec<String>,
    lsp: Vec<String>,
}

impl Inventory {
    fn of(dir: &Path, manifest: &Value) -> Self {
        let sorted = |mut list: Vec<Component>| {
            list.sort_by(|a, b| a.name.cmp(&b.name));
            list
        };
        let files = |sub: &str| -> Vec<Component> {
            let mut found = Vec::new();
            for entry in std::fs::read_dir(dir.join(sub))
                .into_iter()
                .flatten()
                .flatten()
            {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "md") {
                    let name = path.file_stem().unwrap_or_default().to_string_lossy();
                    found.push(Component::read(name.into_owned(), &path));
                }
            }
            sorted(found)
        };
        let mut skills = Vec::new();
        for entry in std::fs::read_dir(dir.join("skills"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let file = entry.path().join("SKILL.md");
            if file.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                skills.push(Component::read(name, &file));
            }
        }
        let keys = |file: &str, key: Option<&str>| -> Vec<String> {
            let value = read_json(&dir.join(file))
                .ok()
                .flatten()
                .unwrap_or_default();
            let value = match key {
                Some(key) => value.get(key).cloned().unwrap_or(value),
                None => value,
            };
            value
                .as_object()
                .map(|map| map.keys().cloned().collect())
                .unwrap_or_default()
        };
        let mut mcp = keys(".mcp.json", Some("mcpServers"));
        mcp.extend(
            manifest["mcpServers"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys().cloned()),
        );
        let mut lsp = keys(".lsp.json", Some("lspServers"));
        lsp.extend(
            manifest["lspServers"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys().cloned()),
        );
        Self {
            skills: sorted(skills),
            agents: files("agents"),
            commands: files("commands"),
            hooks: keys("hooks/hooks.json", Some("hooks")),
            mcp,
            lsp,
        }
    }

    fn components(&self) -> impl Iterator<Item = &Component> {
        self.skills.iter().chain(&self.agents).chain(&self.commands)
    }
}

/// `n` tokens as the table says them: under 20, else rounded to ten.
fn rounded(tokens: u64) -> String {
    match tokens < 20 {
        true => "< 20".to_owned(),
        false => format!("~{}", (tokens + 5) / 10 * 10),
    }
}

impl PluginHome {
    /// The record of the plugin `arg` names, its id and its install folder.
    fn installed_plugin(&self, arg: &str) -> Option<(String, Node)> {
        let installed = ordered::read(&self.installed_file()).ok()?;
        let all = installed.get("plugins")?;
        let id = all
            .keys()
            .into_iter()
            .find(|id| *id == arg || (!arg.contains('@') && name_of(id) == arg))?;
        match all.get(id)? {
            Node::Array(records) => Some((id.to_owned(), records.first()?.clone())),
            _ => None,
        }
    }

    /// `details <name>`: the inventory of an installed plugin and its projected token cost.
    pub(super) fn details(
        &self,
        arg: &str,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<i32, String> {
        let Some((id, record)) = self.installed_plugin(arg) else {
            let _ = writeln!(
                err,
                "Plugin \"{arg}\" not found. Run `claude plugin list` to see installed plugins, or \
                 pass --plugin-dir <path> to load one from disk."
            );
            return Ok(1);
        };
        let dir = PathBuf::from(
            record
                .get("installPath")
                .and_then(Node::as_str)
                .unwrap_or_default(),
        );
        let manifest = read_json(&dir.join(".claude-plugin/plugin.json"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let inventory = Inventory::of(&dir, &manifest);
        let version = record
            .get("version")
            .and_then(Node::as_str)
            .unwrap_or("unknown");
        let mut text = format!("{} {version}\n", name_of(&id));
        if let Some(description) = manifest["description"].as_str() {
            text.push_str(&format!("  Description: {description}\n"));
        }
        text.push_str(&format!("  Source: {id}\n\nComponent inventory\n"));
        let mut listed = inventory
            .skills
            .iter()
            .chain(&inventory.commands)
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>();
        listed.sort_unstable();
        let line = |label: &str, names: &[&str]| match names.is_empty() {
            true => format!("  {label} (0)\n"),
            false => format!("  {label} ({})  {}\n", names.len(), names.join(", ")),
        };
        text.push_str(&line("Skills", &listed));
        let agents = inventory
            .agents
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>();
        text.push_str(&line("Agents", &agents));
        for (label, names) in [
            ("Hooks", &inventory.hooks),
            ("MCP servers", &inventory.mcp),
            ("LSP servers", &inventory.lsp),
        ] {
            text.push_str(&line(
                label,
                &names.iter().map(String::as_str).collect::<Vec<_>>(),
            ));
        }
        let always: u64 = inventory.components().map(|c| c.always).sum();
        text.push_str(&format!(
            "\nProjected token cost\n  Always-on:   ~{always} tok   added to every session\n"
        ));
        let rows = inventory.components().collect::<Vec<_>>();
        if !rows.is_empty() {
            let width = rows.iter().map(|c| c.name.len()).max().unwrap_or(0).max(9);
            text.push_str(&format!(
                "\nPer-component (rounded)\n  {:<width$}  always-on  on-invoke\n",
                "component"
            ));
            for row in rows {
                text.push_str(&format!(
                    "  {:<width$}  {:>9}  {:>9}\n",
                    row.name,
                    rounded(row.always),
                    rounded(row.on_invoke)
                ));
            }
            text.push_str(
                "\n  On-invoke cost is paid each time a skill or agent fires.\n  Token counts are \
                 estimates and may differ from actual usage.\n",
            );
        }
        let _ = write!(out, "{text}");
        Ok(0)
    }

    fn secrets_file(&self) -> PathBuf {
        self.config_dir.join(".credentials.json")
    }

    /// `configure <plugin> [--json] [--values-stdin]`: the `userConfig` options of an installed
    /// plugin and which are set; with `--values-stdin`, values saved first.
    pub(super) fn configure(
        &self,
        arg: &str,
        json: bool,
        values_stdin: bool,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<i32, String> {
        let installed = match self.installed_plugin(arg).filter(|(id, _)| id == arg) {
            Some(found) => found,
            None => {
                let _ = writeln!(
                    err,
                    "No installed plugin has the id \"{arg}\". Use its full id \
                     (name@marketplace), as `claude plugin list` shows it."
                );
                return Ok(1);
            }
        };
        let (id, record) = installed;
        let dir = record
            .get("installPath")
            .and_then(Node::as_str)
            .unwrap_or_default();
        let manifest = read_json(&Path::new(dir).join(".claude-plugin/plugin.json"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let schema = manifest["userConfig"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let schema_node = ordered::read(&Path::new(dir).join(".claude-plugin/plugin.json"))
            .ok()
            .and_then(|node| node.get("userConfig").cloned())
            .unwrap_or_else(Node::object);
        let order = schema_node
            .keys()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let scalar = |value: &str| Node::Scalar(value.into());
        let list = |keys: &[&str]| Node::Array(keys.iter().map(|key| scalar(key)).collect());
        let pretty = |entries: Vec<(&str, Node)>| {
            let node = Node::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
            );
            serde_json::to_string_pretty(&node).unwrap_or_default()
        };
        let name = name_of(&id);
        let mut saved = Vec::new();
        if values_stdin {
            let mut input = String::new();
            let _ = std::io::stdin().read_to_string(&mut input);
            let values = match serde_json::from_str::<Value>(&input) {
                Ok(Value::Object(map)) if map.values().all(Value::is_string) => map,
                _ => {
                    let _ = writeln!(
                        err,
                        "The input on stdin isn't a JSON object of strings. Example: claude plugin \
                         configure <plugin> --values-stdin < values.json"
                    );
                    return Ok(1);
                }
            };
            match self.save_options(&id, &schema, &values) {
                Ok(keys) => saved = keys,
                Err(message) => {
                    let _ = writeln!(err, "Failed to save configuration: {message}");
                    return Ok(1);
                }
            }
        }
        let settings = self.settings()?;
        let secrets = read_json(&self.secrets_file())?.unwrap_or_default();
        let value_of = |key: &str| -> Option<String> {
            let sensitive = schema[key]["sensitive"].as_bool() == Some(true);
            match sensitive {
                true => secrets["pluginSecrets"][id.as_str()][key]
                    .as_str()
                    .map(str::to_owned),
                false => settings
                    .files
                    .iter()
                    .rev()
                    .find_map(|file| {
                        file.node
                            .get("pluginConfigs")?
                            .get(&id)?
                            .get("options")?
                            .get(key)
                            .cloned()
                    })
                    .and_then(|node| match node {
                        Node::Scalar(Value::String(text)) => Some(text),
                        Node::Scalar(Value::Null) => None,
                        Node::Scalar(other) => Some(other.to_string()),
                        _ => None,
                    }),
            }
        };
        let mut configured = Vec::new();
        let mut unconfigured = Vec::new();
        for key in &order {
            match value_of(key) {
                Some(_) => configured.push(key.as_str()),
                None => unconfigured.push(key.as_str()),
            }
        }
        if values_stdin {
            let _ = match json {
                true => writeln!(
                    out,
                    "{}",
                    pretty(vec![
                        ("pluginId", scalar(&id)),
                        ("displayName", scalar(name)),
                        (
                            "saved",
                            list(&saved.iter().map(String::as_str).collect::<Vec<_>>())
                        ),
                        ("unconfigured", list(&unconfigured)),
                    ])
                ),
                false => writeln!(out, "Configuration saved. Restart Claude Code to apply it."),
            };
            return Ok(0);
        }
        if json {
            let mut inputs = Vec::new();
            for key in &order {
                let sensitive = schema[key]["sensitive"].as_bool() == Some(true);
                let shown = match sensitive {
                    true => String::new(),
                    false => value_of(key).unwrap_or_default(),
                };
                inputs.push((key.clone(), scalar(&shown)));
            }
            let _ = writeln!(
                out,
                "{}",
                pretty(vec![
                    ("pluginId", scalar(&id)),
                    ("displayName", scalar(name)),
                    ("schema", schema_node.clone()),
                    ("inputs", Node::Object(inputs)),
                    ("choices", Node::object()),
                    ("configured", list(&configured)),
                    ("unconfigured", list(&unconfigured)),
                ])
            );
            return Ok(0);
        }
        if schema.is_empty() {
            let _ = writeln!(out, "{name} ({id}) has no options to set.");
            return Ok(0);
        }
        let _ = writeln!(out, "Options for {name} ({id}):");
        for key in &order {
            let option = &schema[key.as_str()];
            let mut flags = Vec::new();
            if option["required"].as_bool() == Some(true) {
                flags.push("required");
            }
            if option["sensitive"].as_bool() == Some(true) {
                flags.push("sensitive");
            }
            if flags.is_empty() {
                flags.push("optional");
            }
            flags.push(match configured.contains(&key.as_str()) {
                true => "set",
                false => "not set",
            });
            let title = option["title"].as_str().unwrap_or(key);
            let _ = writeln!(out, "  ❯ {key} — {title} ({})", flags.join(", "));
        }
        let _ = writeln!(
            out,
            "\nSet values with /plugin configure <plugin> in Claude Code, or pipe a JSON object to \
             `claude plugin configure <plugin> --values-stdin`."
        );
        Ok(0)
    }

    /// Saves `values`: sensitive options to the credentials file, the others to the
    /// `pluginConfigs` of the user settings; an empty value keeps what is there. The keys saved.
    fn save_options(
        &self,
        id: &str,
        schema: &Map<String, Value>,
        values: &Map<String, Value>,
    ) -> Result<Vec<String>, String> {
        let mut saved = Vec::new();
        let mut plain = Vec::new();
        let mut secret = Vec::new();
        for (key, value) in values {
            let Some(option) = schema.get(key) else {
                let known = schema.keys().cloned().collect::<Vec<_>>().join(", ");
                return Err(format!(
                    "This plugin has no option \"{key}\". Known options: {known}."
                ));
            };
            let text = value.as_str().unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let title = option["title"].as_str().unwrap_or(key);
            let typed = match option["type"].as_str() {
                Some("number") => text
                    .parse::<i64>()
                    .map(Value::from)
                    .or_else(|_| text.parse::<f64>().map(Value::from))
                    .map_err(|_| format!("{title}: It takes a number."))?,
                Some("boolean") => match text {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    _ => return Err(format!("{title}: It takes true or false.")),
                },
                _ => value.clone(),
            };
            match option["sensitive"].as_bool() == Some(true) {
                true => secret.push((key.clone(), typed)),
                false => plain.push((key.clone(), typed)),
            }
            saved.push(key.clone());
        }
        if !plain.is_empty() {
            let mut settings = self.settings()?;
            for (key, value) in plain {
                settings.set_option(super::PluginScope::User, id, &key, Node::Scalar(value))?;
            }
            settings.save()?;
        }
        if !secret.is_empty() {
            let path = self.secrets_file();
            let mut file = ordered::read(&path)?;
            for (key, value) in secret {
                let options = file
                    .entry("pluginSecrets")
                    .and_then(|all| all.entry(id))
                    .ok_or_else(|| format!("{}: pluginSecrets is not an object", path.display()))?;
                options.set(&key, Node::Scalar(value));
            }
            ordered::write(&path, &file, super::Ending::Brace)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
        }
        Ok(saved)
    }
}

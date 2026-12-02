//! `tmrw mcp add | add-json | list | get | remove | reset-project-choices | debug`, reading and
//! writing the files and scopes of `claude mcp`.

use std::collections::BTreeMap;
use std::io::{self, Write};

use serde_json::{Value, json};

use crate::config::{self, Scope};
use crate::debug;
use crate::manager::{Manager, Settings, Status};
use crate::transport::{self, HttpServer, ServerTransport, SseServer, StdioServer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Stdio,
    Http,
    Sse,
}

impl Kind {
    /// The transport that `tmrw mcp add` declares from what it was given.
    fn build(
        self,
        command_or_url: String,
        args: Vec<String>,
        env: &[String],
        headers: &[String],
    ) -> Result<Box<dyn ServerTransport>, String> {
        match self {
            Self::Stdio => Ok(Box::new(StdioServer::new(
                command_or_url,
                args,
                env.iter()
                    .map(|pair| {
                        pair.split_once('=')
                            .map(|(key, value)| (key.to_string(), value.to_string()))
                            .ok_or_else(|| {
                                format!(
                                    "Invalid environment variable format: {pair}, environment \
                                     variables should be added as: -e KEY1=value1 -e KEY2=value2"
                                )
                            })
                    })
                    .collect::<Result<_, _>>()?,
            ))),
            Self::Http => {
                no_arguments("http", &args)?;
                Ok(Box::new(HttpServer::new(
                    command_or_url,
                    header_map(headers)?,
                )))
            }
            Self::Sse => {
                no_arguments("sse", &args)?;
                Ok(Box::new(SseServer::new(
                    command_or_url,
                    header_map(headers)?,
                )))
            }
        }
    }
}

fn no_arguments(kind: &str, args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Unexpected arguments for a {kind} server: {}",
        args.join(" ")
    ))
}

fn header_map(headers: &[String]) -> Result<BTreeMap<String, String>, String> {
    headers
        .iter()
        .map(|header| {
            header
                .split_once(':')
                .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
                .ok_or_else(|| format!("Invalid header format: {header}. Use \"Name: value\"."))
        })
        .collect()
}

#[derive(Debug)]
pub enum Command {
    Add {
        name: String,
        /// The command of a stdio server, the URL of an HTTP or SSE one.
        command_or_url: String,
        args: Vec<String>,
        scope: Scope,
        kind: Kind,
        /// `KEY=value`.
        env: Vec<String>,
        /// `Name: value`.
        headers: Vec<String>,
    },
    AddJson {
        name: String,
        json: String,
        scope: Scope,
    },
    List,
    Get {
        name: String,
    },
    Remove {
        name: String,
        scope: Option<Scope>,
    },
    /// Forgets the approvals and rejections of the `.mcp.json` servers of this project.
    ResetProjectChoices,
    /// Connects to one server and says what it answered.
    Debug {
        name: String,
    },
}

/// Runs a command and returns the exit code: 0, or 1 with the reason on `err`.
pub async fn run(
    command: Command,
    settings: Settings,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let result = match command {
        Command::Add {
            name,
            command_or_url,
            args,
            scope,
            kind,
            env,
            headers,
        } => kind
            .build(command_or_url, args, &env, &headers)
            .and_then(|transport| add(&settings, &name, scope, transport.to_json())),
        Command::AddJson { name, json, scope } => {
            parse_json(&json).and_then(|entry| add(&settings, &name, scope, entry))
        }
        Command::List => return list(settings, out).await,
        Command::Get { name } => return get(settings, &name, out, err).await,
        Command::Remove { name, scope } => remove(&settings, &name, scope),
        Command::ResetProjectChoices => reset_project_choices(&settings),
        Command::Debug { name } => return debug::run(&settings, &name, out, err).await,
    };
    match result {
        Ok(message) => {
            writeln!(out, "{message}")?;
            Ok(0)
        }
        Err(message) => {
            writeln!(err, "{message}")?;
            Ok(1)
        }
    }
}

fn parse_json(text: &str) -> Result<Value, String> {
    let entry =
        serde_json::from_str::<Value>(text).map_err(|error| format!("Invalid JSON: {error}"))?;
    transport::parse(&entry)
        .map_err(|error| format!("Invalid MCP server configuration: {error}"))?;
    Ok(entry)
}

fn add(settings: &Settings, name: &str, scope: Scope, entry: Value) -> Result<String, String> {
    if name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(format!(
            "Invalid name {name}. Names can only contain letters, numbers, hyphens, and underscores."
        ));
    }
    let paths = &settings.paths;
    if config::read_scope(paths, scope)?.contains_key(name) {
        return Err(format!(
            "MCP server {name} already exists in {} config",
            scope.name()
        ));
    }
    let transport = transport::parse(&entry)?;
    config::write_server(paths, scope, name, Some(entry))?;
    Ok(format!(
        "Added {} to {} config\n{}",
        transport.announce(name),
        scope.name(),
        modified(settings, scope)
    ))
}

fn remove(settings: &Settings, name: &str, scope: Option<Scope>) -> Result<String, String> {
    let paths = &settings.paths;
    let found = [Scope::Local, Scope::Project, Scope::User]
        .into_iter()
        .filter(|scope| {
            config::read_scope(paths, *scope).is_ok_and(|servers| servers.contains_key(name))
        })
        .collect::<Vec<_>>();
    let scope = match (scope, found.as_slice()) {
        (Some(scope), _) if found.contains(&scope) => scope,
        (Some(scope), _) => {
            return Err(format!(
                "No {} config MCP server found with name: {name}",
                scope.name()
            ));
        }
        (None, []) => return Err(format!("No MCP server found with name: {name}")),
        (None, [only]) => *only,
        (None, several) => {
            let listing = several
                .iter()
                .map(|scope| format!("  - {}", scope.describe()))
                .collect::<Vec<_>>()
                .join("\n");
            let hints = several
                .iter()
                .map(|scope| format!("  tmrw mcp remove \"{name}\" -s {}", scope.name()))
                .collect::<Vec<_>>()
                .join("\n");
            return Err(format!(
                "MCP server \"{name}\" exists in multiple scopes:\n{listing}\n\nTo remove it from a specific scope, run:\n{hints}"
            ));
        }
    };
    config::write_server(paths, scope, name, None)?;
    Ok(format!(
        "Removed MCP server {name} from {} config\n{}",
        scope.name(),
        modified(settings, scope)
    ))
}

fn reset_project_choices(settings: &Settings) -> Result<String, String> {
    let rejected = config::reset_project_choices(&settings.paths)
        .map_err(|error| format!("Failed to reset project choices: {error}"))?;
    let mut message = "Project-scoped (.mcp.json) server approvals and rejections stored for this \
                       project have been reset."
        .to_string();
    match rejected.as_slice() {
        [] => {}
        [one] => message.push_str(&format!(
            "\n1 server ({one}) remains rejected by other settings and will not prompt."
        )),
        several => message.push_str(&format!(
            "\n{} servers ({}) remain rejected by other settings and will not prompt.",
            several.len(),
            several.join(", ")
        )),
    }
    Ok(message)
}

fn modified(settings: &Settings, scope: Scope) -> String {
    let file = settings
        .paths
        .file(scope)
        .map(|file| file.display().to_string())
        .unwrap_or_default();
    match scope {
        Scope::Local => format!(
            "File modified: {file} [project: {}]",
            settings.paths.cwd.display()
        ),
        _ => format!("File modified: {file}"),
    }
}

/// Connects every declared server to report its state, as `claude mcp list`.
async fn list(settings: Settings, out: &mut impl Write) -> io::Result<i32> {
    let (declared, _) = match config::merged(&settings.paths, &[], false) {
        Ok(merged) => merged,
        Err(message) => {
            writeln!(out, "{message}")?;
            return Ok(1);
        }
    };
    if declared.is_empty() {
        writeln!(
            out,
            "No MCP servers configured. Use `tmrw mcp add` to add a server."
        )?;
        return Ok(0);
    }
    writeln!(out, "Checking MCP server health...\n")?;
    let statuses = statuses(settings).await;
    for (name, (_, raw)) in &declared {
        let shown = match transport::parse(raw) {
            Ok(transport) => transport.summary(),
            Err(error) => format!("(invalid: {error})"),
        };
        writeln!(out, "{name}: {shown} - {}", describe(statuses.get(name)))?;
    }
    Ok(0)
}

async fn get(
    settings: Settings,
    name: &str,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let found = config::merged(&settings.paths, &[], false)
        .map(|(declared, _)| declared)
        .map(|mut declared| declared.remove(name));
    let (scope, raw) = match found {
        Ok(Some(found)) => found,
        Ok(None) => {
            writeln!(err, "No MCP server found with name: {name}")?;
            return Ok(1);
        }
        Err(message) => {
            writeln!(err, "{message}")?;
            return Ok(1);
        }
    };
    // Only this server is connected, through `--mcp-config` in place of the scopes.
    let mut single = settings;
    single.config = vec![json!({ "mcpServers": { name: raw } }).to_string()];
    single.strict = true;
    let status = statuses(single).await;

    writeln!(out, "{name}:")?;
    writeln!(out, "  Scope: {}", scope.describe())?;
    writeln!(out, "  Status: {}", describe(status.get(name)))?;
    match transport::parse(&raw) {
        Ok(transport) => write!(out, "{}", transport.details())?,
        Err(error) => writeln!(out, "  Invalid configuration: {error}")?,
    }
    writeln!(
        out,
        "\nTo remove this server, run: tmrw mcp remove \"{name}\" -s {}",
        scope.name()
    )?;
    Ok(0)
}

async fn statuses(settings: Settings) -> BTreeMap<String, Status> {
    match Manager::start(settings).await {
        Ok(manager) => {
            let statuses = manager
                .servers()
                .into_iter()
                .map(|server| (server.name, server.status))
                .collect();
            manager.shutdown().await;
            statuses
        }
        Err(_) => BTreeMap::new(),
    }
}

fn describe(status: Option<&Status>) -> String {
    match status {
        Some(Status::Connected) => "✓ Connected".into(),
        Some(Status::Failed(why)) => format!("✗ Failed to connect: {why}"),
        Some(Status::Connecting | Status::Reconnecting | Status::Disabled) | None => {
            "✗ Failed to connect".into()
        }
    }
}

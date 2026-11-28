//! `tmrw mcp add | add-json | list | get | remove`, reading and writing the files and scopes of
//! `claude mcp`.

use std::collections::BTreeMap;
use std::io::{self, Write};

use serde_json::{Value, json};

use crate::config::{self, Remote, Scope, Transport};
use crate::manager::{Manager, Settings, Status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Stdio,
    Http,
    Sse,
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
        } => build(kind, command_or_url, args, &env, &headers)
            .and_then(|transport| add(&settings, &name, scope, transport.to_json())),
        Command::AddJson { name, json, scope } => {
            parse_json(&json).and_then(|entry| add(&settings, &name, scope, entry))
        }
        Command::List => return list(settings, out).await,
        Command::Get { name } => return get(settings, &name, out, err).await,
        Command::Remove { name, scope } => remove(&settings, &name, scope),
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

fn build(
    kind: Kind,
    command_or_url: String,
    args: Vec<String>,
    env: &[String],
    headers: &[String],
) -> Result<Transport, String> {
    if kind != Kind::Stdio {
        if !args.is_empty() {
            return Err(format!(
                "Unexpected arguments for a {} server: {}",
                if kind == Kind::Http { "http" } else { "sse" },
                args.join(" ")
            ));
        }
        let remote = Remote {
            url: command_or_url,
            headers: headers
                .iter()
                .map(|header| {
                    header
                        .split_once(':')
                        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
                        .ok_or_else(|| {
                            format!("Invalid header format: {header}. Use \"Name: value\".")
                        })
                })
                .collect::<Result<_, _>>()?,
            headers_helper: None,
        };
        return Ok(if kind == Kind::Http {
            Transport::Http(remote)
        } else {
            Transport::Sse(remote)
        });
    }
    Ok(Transport::Stdio {
        command: command_or_url,
        args,
        env: env
            .iter()
            .map(|pair| {
                pair.split_once('=')
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .ok_or_else(|| {
                        format!(
                            "Invalid environment variable format: {pair}, environment variables \
                             should be added as: -e KEY1=value1 -e KEY2=value2"
                        )
                    })
            })
            .collect::<Result<_, _>>()?,
    })
}

fn parse_json(text: &str) -> Result<Value, String> {
    let entry =
        serde_json::from_str::<Value>(text).map_err(|error| format!("Invalid JSON: {error}"))?;
    config::parse(&entry).map_err(|error| format!("Invalid MCP server configuration: {error}"))?;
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
    let transport = config::parse(&entry)?;
    config::write_server(paths, scope, name, Some(entry))?;
    let what = match &transport {
        Transport::Stdio { command, args, .. } => {
            format!(
                "stdio MCP server {name} with command: {}",
                join(command, args)
            )
        }
        Transport::Http(remote) => format!("HTTP MCP server {name} with URL: {}", remote.url),
        Transport::Sse(remote) => format!("SSE MCP server {name} with URL: {}", remote.url),
    };
    Ok(format!(
        "Added {what} to {} config\n{}",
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
        let shown = match config::parse(raw) {
            Ok(Transport::Stdio { command, args, .. }) => join(&command, &args),
            Ok(Transport::Http(remote)) => format!("{} (HTTP)", remote.url),
            Ok(Transport::Sse(remote)) => format!("{} (SSE)", remote.url),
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
    match config::parse(&raw) {
        Ok(Transport::Stdio { command, args, env }) => {
            writeln!(out, "  Type: stdio\n  Command: {command}")?;
            writeln!(out, "  Args: {}", args.join(" "))?;
            if !env.is_empty() {
                writeln!(out, "  Environment:")?;
                env.iter()
                    .try_for_each(|(key, value)| writeln!(out, "    {key}={value}"))?;
            }
        }
        Ok(Transport::Http(remote)) => remote_lines(out, "http", &remote)?,
        Ok(Transport::Sse(remote)) => remote_lines(out, "sse", &remote)?,
        Err(error) => writeln!(out, "  Invalid configuration: {error}")?,
    }
    writeln!(
        out,
        "\nTo remove this server, run: tmrw mcp remove \"{name}\" -s {}",
        scope.name()
    )?;
    Ok(0)
}

fn remote_lines(out: &mut impl Write, kind: &str, remote: &Remote) -> io::Result<()> {
    writeln!(out, "  Type: {kind}\n  URL: {}", remote.url)?;
    if !remote.headers.is_empty() {
        writeln!(out, "  Headers:")?;
        remote
            .headers
            .iter()
            .try_for_each(|(key, value)| writeln!(out, "    {key}: {value}"))?;
    }
    Ok(())
}

async fn statuses(settings: Settings) -> BTreeMap<String, Status> {
    match Manager::start(settings).await {
        Ok(manager) => {
            let statuses = manager
                .servers()
                .into_iter()
                .map(|(name, _, status)| (name, status))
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
        _ => "✗ Failed to connect".into(),
    }
}

fn join(command: &str, args: &[String]) -> String {
    std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

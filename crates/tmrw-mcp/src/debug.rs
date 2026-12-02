//! `tmrw mcp debug <name>`: connects to one server and says what it answered, or why it did not.

use std::io::{self, Write};
use std::time::Instant;

use rmcp::model::ServerCapabilities;

use crate::config::{self, Scope};
use crate::connect::{Connected, Failure, connect};
use crate::handler::Handler;
use crate::manager::{Limits, Settings};
use crate::oauth;
use crate::transport;

/// How many names of tools, resources or prompts a line shows.
const SHOWN: usize = 20;

/// Returns the exit code: 0 when the server connected.
pub(crate) async fn run(
    settings: &Settings,
    name: &str,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<i32> {
    let found = config::merged(
        &settings.paths,
        &settings.config,
        settings.strict,
        &settings.plugins,
    )
    .map(|(mut declared, _)| declared.remove(name));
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
    writeln!(out, "MCP server {name}")?;
    writeln!(out, "  Scope: {}", scope.describe())?;
    // What is shown stays as written: an expanded `${TOKEN}` would print a secret.
    let parsed = match transport::parse(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            writeln!(out, "  Invalid configuration: {error}")?;
            return Ok(1);
        }
    };
    write!(out, "{}", parsed.details())?;
    let transport = match transport::expand(parsed, &settings.env) {
        Ok(transport) => transport,
        Err(error) => {
            writeln!(out, "  Invalid configuration: {error}")?;
            return Ok(1);
        }
    };
    if config::Choices::load(&settings.paths).keeps_off(name, scope) {
        let how = match scope {
            Scope::Project => "rejected (disabledMcpjsonServers) or disabled with /mcp disable",
            _ => "disabled with /mcp disable",
        };
        writeln!(out, "  Note: the server is {how}; a session leaves it off")?;
    }
    if let Some(remote) = transport.remote() {
        let signed = remote
            .credentials
            .as_ref()
            .is_some_and(|file| file.holds(&oauth::key(name, &remote.url)));
        let state = if signed {
            "credentials kept (tmrw mcp logout forgets them)"
        } else {
            "no credentials kept (tmrw mcp login signs in)"
        };
        writeln!(out, "  OAuth: {state}")?;
    }
    let limits = Limits::from_env(&settings.env);
    writeln!(
        out,
        "\nConnecting (MCP_TIMEOUT: {} ms)...",
        limits.startup_timeout.as_millis()
    )?;
    let started = Instant::now();
    let Connected { client, tools, .. } = match connect(
        name,
        &*transport,
        Handler::probe(settings.roots.clone()),
        limits.startup_timeout,
    )
    .await
    {
        Ok(connected) => connected,
        Err(Failure::NeedsAuth) => {
            writeln!(out, "! Needs authentication: run `tmrw mcp login {name}`")?;
            return Ok(1);
        }
        Err(Failure::Failed(error)) => {
            writeln!(out, "✗ Failed to connect: {error}")?;
            return Ok(1);
        }
    };
    writeln!(out, "✓ Connected in {} ms", started.elapsed().as_millis())?;
    let peer = client.peer().clone();
    if let Some(info) = peer.peer_info() {
        let server = info.server_info.as_ref().map_or_else(
            || "(unnamed)".to_string(),
            |server| format!("{} {}", server.name, server.version),
        );
        writeln!(
            out,
            "  Server: {server} (protocol {})",
            info.protocol_version
        )?;
        writeln!(out, "  Capabilities: {}", capabilities(&info.capabilities))?;
        if let Some(instructions) = info.instructions.as_deref().filter(|text| !text.is_empty()) {
            writeln!(out, "  Instructions: {}", instructions.trim())?;
        }
    }
    let names = tools.iter().map(|tool| tool.name.to_string());
    writeln!(out, "  Tools ({}): {}", tools.len(), listing(names))?;
    let capabilities = peer.peer_info().map(|info| info.capabilities.clone());
    if capabilities
        .as_ref()
        .is_some_and(|caps| caps.resources.is_some())
    {
        let line = match peer.list_all_resources().await {
            Ok(resources) => format!(
                "({}): {}",
                resources.len(),
                listing(resources.iter().map(|resource| resource.uri.clone()))
            ),
            Err(error) => format!(": cannot list them: {error}"),
        };
        writeln!(out, "  Resources {line}")?;
    }
    if capabilities
        .as_ref()
        .is_some_and(|caps| caps.prompts.is_some())
    {
        let line = match peer.list_all_prompts().await {
            Ok(prompts) => format!(
                "({}): {}",
                prompts.len(),
                listing(prompts.iter().map(|prompt| prompt.name.clone()))
            ),
            Err(error) => format!(": cannot list them: {error}"),
        };
        writeln!(out, "  Prompts {line}")?;
    }
    let _ = client.cancel().await;
    Ok(0)
}

fn capabilities(capabilities: &ServerCapabilities) -> String {
    let declared = [
        ("tools", capabilities.tools.is_some()),
        ("resources", capabilities.resources.is_some()),
        ("prompts", capabilities.prompts.is_some()),
        ("logging", capabilities.logging.is_some()),
        ("completions", capabilities.completions.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, declared)| declared.then_some(name))
    .collect::<Vec<_>>();
    if declared.is_empty() {
        "none".into()
    } else {
        declared.join(", ")
    }
}

/// The first names, then how many more.
fn listing(names: impl Iterator<Item = String>) -> String {
    let names = names.collect::<Vec<_>>();
    if names.is_empty() {
        return "none".into();
    }
    let mut shown = names.iter().take(SHOWN).cloned().collect::<Vec<_>>();
    if names.len() > SHOWN {
        shown.push(format!("and {} more", names.len() - SHOWN));
    }
    shown.join(", ")
}

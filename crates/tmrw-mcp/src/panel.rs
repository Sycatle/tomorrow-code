//! `/mcp` typed in a session: with nothing after it, the servers and their state; with
//! `reconnect`, `enable` or `disable` and a server or `all`, the action, answered with the texts of
//! Claude Code 2.1.330.

use crate::manager::{Control, ServerInfo, Status};

const USAGE: &str = "Usage: /mcp [reconnect|enable|disable [<server>|all]]. With no server name, \
                     applies to all. /mcp login <server> signs in to a server that needs it.";
/// The width of the name and state columns of the list.
const COLUMN: usize = 28;

impl Control {
    /// What `/mcp <args>` answers. `show` gets the lines to see before the answer: the address
    /// to authorize at, for `/mcp login`.
    pub async fn command(&self, args: &str, show: &mut (dyn FnMut(String) + Send)) -> String {
        let args = args.trim();
        let servers = self.servers();
        if args.is_empty() {
            return self.listing(&servers);
        }
        let (action, target) = match args.split_once(char::is_whitespace) {
            Some((action, target)) => (action.to_lowercase(), target.trim()),
            None => (args.to_lowercase(), "all"),
        };
        if action == "ide" {
            if target != "all" {
                return self.connect_ide(target).await;
            }
            let joined = servers
                .iter()
                .find(|server| server.name == crate::ide::SERVER)
                .map(|server| format!("{:?}", server.status).to_lowercase());
            return self.paths().ide_listing(joined.as_deref());
        }
        if action == "login" {
            return self.sign_in(target, show).await;
        }
        if !matches!(action.as_str(), "reconnect" | "enable" | "disable") {
            return format!(
                "\"{action}\" isn't a recognized /mcp action. Try reconnect, enable, or disable."
            );
        }
        let all = target == "all";
        let chosen = servers
            .into_iter()
            .filter(|server| all || server.name == target)
            .collect::<Vec<_>>();
        if chosen.is_empty() {
            return if all {
                "No MCP servers are configured. Add one with `tmrw mcp add`.".into()
            } else {
                format!(
                    "There's no MCP server named \"{target}\". Run `/mcp` to see configured \
                     servers."
                )
            };
        }
        match action.as_str() {
            "reconnect" => self.reconnect_some(&chosen, all).await,
            "enable" => self.enable_some(&chosen, all).await,
            _ => self.disable_some(&chosen, all),
        }
    }

    /// `/ide <port|name>`: joins that IDE.
    async fn connect_ide(&self, target: &str) -> String {
        let ides = self.paths().ides();
        let Some(ide) = ides
            .iter()
            .find(|ide| ide.port.to_string() == target || ide.name.eq_ignore_ascii_case(target))
        else {
            return format!("No IDE \"{target}\" detected. Run `/ide` to see them.");
        };
        match self.join_ide(ide).await {
            Ok(Status::Connected) => format!("Connected to {} on port {}.", ide.name, ide.port),
            Ok(status) => format!(
                "Could not connect to {} on port {} ({}).{}",
                ide.name,
                ide.port,
                label(&status),
                reason(Some(&status)),
            ),
            Err(error) => error,
        }
    }

    async fn sign_in(&self, name: &str, show: &mut (dyn FnMut(String) + Send)) -> String {
        if name == "all" {
            return "Name the server to sign in to: /mcp login <server>.".into();
        }
        if self.status(name).is_none() {
            return format!(
                "There's no MCP server named \"{name}\". Run `/mcp` to see configured servers."
            );
        }
        match self.login(name, show).await {
            Err(error) => error,
            Ok(Status::Connected) => {
                format!("Authenticated with \"{name}\". Its tools are now available in tmrw.")
            }
            Ok(Status::Disabled) => format!(
                "Authenticated with \"{name}\", but it's currently disabled. Enable it in /mcp \
                 for its tools to load."
            ),
            Ok(status) => format!(
                "Authenticated with \"{name}\", but it isn't connected ({}).{} Check it with \
                 `tmrw mcp debug {name}`.",
                label(&status),
                reason(Some(&status)),
            ),
        }
    }

    fn listing(&self, servers: &[ServerInfo]) -> String {
        if servers.is_empty() {
            return format!("No MCP servers are configured. Add one with `tmrw mcp add`.\n{USAGE}");
        }
        let count = |wanted: fn(&Status) -> bool| {
            servers
                .iter()
                .filter(|server| wanted(&server.status))
                .count()
        };
        let connected = count(|status| matches!(status, Status::Connected | Status::Cached));
        let connecting = count(pending);
        let disabled = count(|status| *status == Status::Disabled);
        let other = servers.len() - connected - connecting - disabled;
        let mut text = format!(
            "{} MCP {}: {connected} connected, {}{other} not connected, {disabled} disabled.",
            servers.len(),
            plural(servers.len(), "server", "servers"),
            if connecting > 0 {
                format!("{connecting} connecting, ")
            } else {
                String::new()
            },
        );
        if servers.iter().any(|server| retried(&server.status)) {
            text.push_str(" Reply `/mcp reconnect all` here to retry.");
        }
        for server in servers {
            let tools = match self.tool_count(&server.name) {
                0 => String::new(),
                1 => " · 1 tool".into(),
                n => format!(" · {n} tools"),
            };
            text.push_str(&format!(
                "\n  {:<COLUMN$}  {:<COLUMN$}  {}{tools}",
                server.name,
                label(&server.status),
                self.kind(&server.name).unwrap_or("invalid"),
            ));
            match &server.status {
                Status::Failed(why) => text.push_str(&format!("\n    {why}")),
                Status::NeedsAuth => text.push_str(&format!(
                    "\n    Run `/mcp login {}` to authenticate.",
                    server.name
                )),
                Status::Reconnecting { attempt, next_in } => {
                    text.push_str(&format!("\n    attempt {attempt}"));
                    if let Some(next_in) = next_in {
                        text.push_str(&format!(", next in {} s", next_in.as_secs().max(1)));
                    }
                    text.push_str(&format!(
                        " \u{b7} `/mcp reconnect {}` to restart it now",
                        server.name
                    ));
                }
                _ => {}
            }
        }
        text.push('\n');
        text.push_str(USAGE);
        text
    }

    async fn reconnect_some(&self, chosen: &[ServerInfo], all: bool) -> String {
        if !all {
            let name = &chosen[0].name;
            match &chosen[0].status {
                Status::Disabled => {
                    return format!(
                        "\"{name}\" is disabled. Run `/mcp enable {name}` to bring it back."
                    );
                }
                Status::Connecting => {
                    return format!(
                        "\"{name}\" is already reconnecting \u{2014} retries can take a few \
                         minutes when a server keeps failing."
                    );
                }
                _ => {}
            }
            return match self.reconnect(name).await {
                Some(Status::Connected) => format!("Reconnected \"{name}\"."),
                Some(Status::NeedsAuth) => format!(
                    "Couldn't reconnect \"{name}\" (needs authentication). Authenticate with \
                     `/mcp login {name}`."
                ),
                status => format!(
                    "Couldn't reconnect \"{name}\" ({}).{} Check it with `tmrw mcp debug {name}`.",
                    status.as_ref().map_or("not connected", label),
                    reason(status.as_ref()),
                ),
            };
        }
        let failed = chosen
            .iter()
            .filter(|server| retried(&server.status))
            .collect::<Vec<_>>();
        if failed.is_empty() {
            let disabled = chosen
                .iter()
                .filter(|server| server.status == Status::Disabled)
                .count();
            return if disabled > 0 {
                format!(
                    "{disabled} MCP {} disabled. Run `/mcp enable all` to bring {} back.",
                    plural(disabled, "server is", "servers are"),
                    plural(disabled, "it", "them"),
                )
            } else {
                "All enabled MCP servers are already connected or connecting.".into()
            };
        }
        let results =
            futures::future::join_all(failed.iter().map(|server| self.reconnect(&server.name)))
                .await;
        let connected = results
            .iter()
            .filter(|status| **status == Some(Status::Connected))
            .count();
        format!(
            "Reconnected {connected} of {} MCP {}. Run `/mcp` to see status.",
            failed.len(),
            plural(failed.len(), "server", "servers")
        )
    }

    async fn enable_some(&self, chosen: &[ServerInfo], all: bool) -> String {
        let targets = chosen
            .iter()
            .filter(|server| server.status == Status::Disabled)
            .collect::<Vec<_>>();
        if targets.is_empty() {
            if all {
                return "All MCP servers are already enabled.".into();
            }
            let name = &chosen[0].name;
            return match chosen[0].status {
                Status::Failed(_) => format!(
                    "\"{name}\" is already enabled but not connected. Run `/mcp reconnect \
                     {name}` to retry."
                ),
                _ => format!("\"{name}\" is already enabled."),
            };
        }
        let results =
            futures::future::join_all(targets.iter().map(|server| self.enable(&server.name))).await;
        if !all {
            let name = &targets[0].name;
            return match &results[0] {
                Err(error) => format!("Couldn't enable \"{name}\": {error}"),
                Ok(Some(Status::Connected)) => format!("Enabled \"{name}\"."),
                Ok(Some(Status::NeedsAuth)) => format!(
                    "Enabled \"{name}\", but it isn't connected yet (needs authentication). \
                     Authenticate with `/mcp login {name}`."
                ),
                Ok(status) => format!(
                    "Enabled \"{name}\", but it isn't connected yet{}.{} Check it with `tmrw \
                     mcp debug {name}`.",
                    match status {
                        Some(status) if !matches!(status, Status::Failed(_)) => {
                            format!(" ({})", label(status))
                        }
                        _ => String::new(),
                    },
                    reason(status.as_ref()),
                ),
            };
        }
        let enabled = results.iter().filter(|result| result.is_ok()).count();
        let connected = results
            .iter()
            .filter(|result| matches!(result, Ok(Some(Status::Connected))))
            .count();
        let mut text = format!(
            "Enabled {enabled} MCP {}",
            plural(enabled, "server", "servers")
        );
        if connected < enabled {
            text.push_str(&format!(
                " ({} enabled but not yet connected)",
                enabled - connected
            ));
        }
        if enabled < targets.len() {
            text.push_str(&format!(
                " ({} couldn't be changed)",
                targets.len() - enabled
            ));
        }
        text.push_str(". Run `/mcp` to see status.");
        text
    }

    fn disable_some(&self, chosen: &[ServerInfo], all: bool) -> String {
        let targets = chosen
            .iter()
            .filter(|server| server.status != Status::Disabled)
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return if all {
                "All MCP servers are already disabled.".into()
            } else {
                format!("\"{}\" is already disabled.", chosen[0].name)
            };
        }
        let results = targets
            .iter()
            .map(|server| self.disable(&server.name))
            .collect::<Vec<_>>();
        if !all {
            let name = &targets[0].name;
            return match &results[0] {
                Ok(true) => format!("Disabled \"{name}\"."),
                Ok(false) => format!(
                    "Couldn't disable \"{name}\" \u{2014} it may have been removed, or its \
                     configuration couldn't be read. Run `/mcp` to check."
                ),
                Err(error) => format!("Couldn't disable \"{name}\": {error}"),
            };
        }
        let disabled = results
            .iter()
            .filter(|result| matches!(result, Ok(true)))
            .count();
        let mut text = format!(
            "Disabled {disabled} MCP {}",
            plural(disabled, "server", "servers")
        );
        if disabled < targets.len() {
            text.push_str(&format!(
                " ({} couldn't be changed)",
                targets.len() - disabled
            ));
        }
        text.push_str(". Run `/mcp` to see status.");
        text
    }
}

/// The servers `/mcp reconnect all` tries again: those that failed, want a sign-in or wait for
/// their next attempt.
fn retried(status: &Status) -> bool {
    matches!(
        status,
        Status::Failed(_) | Status::NeedsAuth | Status::Reconnecting { .. }
    )
}

fn pending(status: &Status) -> bool {
    matches!(status, Status::Connecting | Status::Reconnecting { .. })
}

/// The state of a server, in the words of Claude Code.
fn label(status: &Status) -> &'static str {
    match status {
        Status::Connected => "connected",
        Status::Cached => "cached (connects on first use)",
        Status::Connecting => "connecting",
        Status::Reconnecting { .. } => "restarting",
        Status::Failed(_) => "not connected",
        Status::NeedsAuth => "needs authentication",
        Status::Disabled => "disabled",
    }
}

/// Why a server failed, as a sentence to append.
fn reason(status: Option<&Status>) -> String {
    match status {
        Some(Status::Failed(why)) => format!(" {why}."),
        _ => String::new(),
    }
}

fn plural<'a>(count: usize, one: &'a str, several: &'a str) -> &'a str {
    if count == 1 { one } else { several }
}

//! `WaitForMcpServers` of Claude Code 2.1.330: waits a few seconds for servers that are still
//! connecting, then says how each one is doing.

use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;
use tmrw_provider::ToolSpec;
use tmrw_tools::Tool;

use crate::manager::{Roster, ServerInfo, Status};
use crate::resources::{parse, spec};
use crate::tool::normalize;

/// How long a call waits, as in Claude Code.
const PATIENCE: Duration = Duration::from_secs(5);

/// Offered while a server is connecting ([`Self::is_needed`]).
#[derive(Clone)]
pub struct WaitForMcpServers {
    roster: Roster,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    servers: Option<Vec<String>>,
}

impl WaitForMcpServers {
    pub const NAME: &'static str = "WaitForMcpServers";

    pub fn new(roster: Roster) -> Self {
        Self { roster }
    }

    /// Whether the tool has something to wait for: a server is connecting.
    pub fn is_needed(&self) -> bool {
        self.roster.connecting()
    }

    /// The servers among `wanted`: by name, or by the name their tools carry.
    fn matching(&self, wanted: &[String]) -> Vec<ServerInfo> {
        let normalized = wanted
            .iter()
            .map(|name| normalize(name))
            .collect::<Vec<_>>();
        self.roster
            .servers()
            .into_iter()
            .filter(|server| {
                wanted.contains(&server.name) || normalized.contains(&normalize(&server.name))
            })
            .collect()
    }

    async fn wait(&self, input: Input) -> Result<String, String> {
        let all = self.roster.servers();
        let named = |keep: fn(&Status) -> bool| {
            all.iter()
                .filter(|server| keep(&server.status))
                .map(|server| server.name.clone())
                .collect::<Vec<_>>()
        };
        let pending = named(is_pending);
        let wanted = match input.servers {
            Some(servers) if !servers.is_empty() => servers,
            _ if !pending.is_empty() => pending,
            _ => named(|status| matches!(status, Status::Failed(_))),
        };
        let mut changes = self.roster.changes();
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while self
            .matching(&wanted)
            .iter()
            .any(|server| is_pending(&server.status))
        {
            match tokio::time::timeout_at(deadline, changes.changed()).await {
                Ok(Ok(())) => {}
                _ => break,
            }
        }
        let found = self.matching(&wanted);
        let report = Report::of(&wanted, &found);
        match report.ready() {
            true => Ok(report.render()),
            false => Err(report.render()),
        }
    }
}

fn is_pending(status: &Status) -> bool {
    matches!(status, Status::Connecting | Status::Reconnecting { .. })
}

/// Where the servers waited for stand.
#[derive(Default)]
struct Report {
    connected: Vec<String>,
    failed: Vec<String>,
    pending: Vec<String>,
    disabled: Vec<String>,
    /// The names asked for that no server has.
    unknown: Vec<String>,
}

impl Report {
    fn of(wanted: &[String], found: &[ServerInfo]) -> Self {
        let mut report = Self::default();
        for server in found {
            let name = server.name.clone();
            match server.status {
                Status::Connected | Status::Cached => report.connected.push(name),
                Status::Failed(_) | Status::NeedsAuth => report.failed.push(name),
                Status::Connecting | Status::Reconnecting { .. } => report.pending.push(name),
                Status::Disabled => report.disabled.push(name),
            }
        }
        let known = found
            .iter()
            .map(|server| normalize(&server.name))
            .collect::<Vec<_>>();
        report.unknown = wanted
            .iter()
            .filter(|name| !known.contains(&normalize(name)))
            .cloned()
            .collect();
        report
    }

    fn ready(&self) -> bool {
        self.pending.is_empty()
            && self.failed.is_empty()
            && self.disabled.is_empty()
            && self.unknown.is_empty()
    }

    /// Claude Code's lines, those with no server left out.
    fn render(&self) -> String {
        let line = |label: &str, names: &[String]| match names.is_empty() {
            true => None,
            false => Some(format!("{label}: {}", names.join(", "))),
        };
        let lines = [
            Some(format!("ready: {}", self.ready())),
            line(
                "Connected (their tools are now available \u{2014} call them directly)",
                &self.connected,
            ),
            line("Failed to connect", &self.failed),
            line(
                "Still connecting (try again or proceed without)",
                &self.pending,
            ),
            line("Disabled (ask the user to enable via /mcp)", &self.disabled),
            line(
                "Unknown (no MCP server with this name is configured)",
                &self.unknown,
            ),
        ];
        lines.into_iter().flatten().collect::<Vec<_>>().join("\n")
    }
}

impl Tool for WaitForMcpServers {
    fn spec(&self) -> ToolSpec {
        spec(Self::NAME)
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move { self.wait(parse(Self::NAME, input)?).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Scope;

    fn info(name: &str, status: Status) -> ServerInfo {
        ServerInfo {
            name: name.into(),
            scope: Scope::Project,
            status,
        }
    }

    #[test]
    fn a_report_lists_each_state_and_is_ready_only_when_all_are_connected() {
        let found = [
            info("docs", Status::Connected),
            info("wiki", Status::Failed("boom".into())),
            info("slow", Status::Connecting),
            info("off", Status::Disabled),
        ];
        let wanted = ["docs", "wiki", "slow", "off", "ghost"].map(String::from);
        let report = Report::of(&wanted, &found);
        assert!(!report.ready());
        assert_eq!(
            report.render(),
            "ready: false\n\
             Connected (their tools are now available \u{2014} call them directly): docs\n\
             Failed to connect: wiki\n\
             Still connecting (try again or proceed without): slow\n\
             Disabled (ask the user to enable via /mcp): off\n\
             Unknown (no MCP server with this name is configured): ghost"
        );

        let report = Report::of(&["my.docs".into()], &[info("my_docs", Status::Connected)]);
        assert!(report.ready());
        assert_eq!(
            report.render(),
            "ready: true\nConnected (their tools are now available \u{2014} call them directly): \
             my_docs"
        );
    }
}

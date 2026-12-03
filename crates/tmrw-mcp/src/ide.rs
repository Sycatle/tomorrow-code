//! The IDEs that tmrw can join: the extension of an open IDE writes `<port>.lock` in the `ide`
//! folder of the configuration directory (`~/.claude/ide`), and serves MCP on that port, over
//! WebSocket or SSE, to those who present the token of the file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::config::Paths;

/// The name the IDE's server goes by: its tools are `mcp__ide__<tool>`.
pub const SERVER: &str = "ide";

/// One `<port>.lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ide {
    pub port: u16,
    pub name: String,
    pub workspaces: Vec<PathBuf>,
    /// `ws` or `sse`.
    pub transport: String,
    auth_token: Option<String>,
}

impl Ide {
    fn read(file: &Path) -> Option<Self> {
        let port = file.file_stem()?.to_str()?.parse().ok()?;
        let lock: Value = serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
        let alive = match lock["pid"].as_u64() {
            Some(pid) if Path::new("/proc/self").exists() => {
                Path::new(&format!("/proc/{pid}")).exists()
            }
            _ => true,
        };
        alive.then(|| Self {
            port,
            name: lock["ideName"].as_str().unwrap_or("IDE").to_string(),
            workspaces: lock["workspaceFolders"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|folder| folder.as_str().map(PathBuf::from))
                .collect(),
            transport: lock["transport"].as_str().unwrap_or("ws").to_string(),
            auth_token: lock["authToken"].as_str().map(String::from),
        })
    }

    /// Whether `cwd` is inside one of the folders the IDE has open.
    pub fn holds(&self, cwd: &Path) -> bool {
        self.workspaces.iter().any(|folder| cwd.starts_with(folder))
    }

    /// The `mcpServers` entry that joins it.
    pub(crate) fn entry(&self) -> Value {
        let (kind, url) = match self.transport.as_str() {
            "sse" => ("sse-ide", format!("http://127.0.0.1:{}/sse", self.port)),
            _ => ("ws-ide", format!("ws://127.0.0.1:{}", self.port)),
        };
        let mut entry = json!({ "type": kind, "url": url, "ideName": self.name });
        if let Some(token) = &self.auth_token {
            entry["authToken"] = json!(token);
        }
        entry
    }

    /// `--mcp-config` text that declares the IDE as the server [`SERVER`].
    pub fn config(&self) -> String {
        json!({ "mcpServers": { SERVER: self.entry() } }).to_string()
    }
}

impl Paths {
    /// The open IDEs, by port.
    pub fn ides(&self) -> Vec<Ide> {
        let Some(dir) = self.ide_dir() else {
            return Vec::new();
        };
        let mut found = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|file| file.path().extension().is_some_and(|ext| ext == "lock"))
            .filter_map(|file| Ide::read(&file.path()))
            .collect::<Vec<_>>();
        found.sort_by_key(|ide| ide.port);
        found
    }

    /// The IDE a session joins by itself: the one `CLAUDE_CODE_SSE_PORT` names, else the only one
    /// that has the working directory open.
    pub fn ide_to_join(&self, env: &HashMap<String, String>) -> Option<Ide> {
        let mut ides = self.ides();
        if let Some(port) = env
            .get("CLAUDE_CODE_SSE_PORT")
            .and_then(|port| port.parse::<u16>().ok())
        {
            return ides.into_iter().find(|ide| ide.port == port);
        }
        ides.retain(|ide| ide.holds(&self.cwd));
        match ides.len() {
            1 => ides.pop(),
            _ => None,
        }
    }

    /// What `/ide` shows: each IDE with its folders, and which one the session is joined to.
    pub fn ide_listing(&self, joined: Option<&str>) -> String {
        let ides = self.ides();
        if ides.is_empty() {
            return "No IDE detected. Open the Claude Code extension in your IDE, in this folder, \
                    then restart tmrw with --ide."
                .into();
        }
        let mut text = format!("{} IDE detected:", ides.len());
        for ide in &ides {
            let folders = ide
                .workspaces
                .iter()
                .map(|folder| folder.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let here = if ide.holds(&self.cwd) {
                " (this folder)"
            } else {
                ""
            };
            text.push_str(&format!(
                "\n  {} on port {}{here}: {folders}",
                ide.name, ide.port
            ));
        }
        match joined {
            Some(status) => text.push_str(&format!("\nServer `{SERVER}`: {status}.")),
            None => text.push_str("\nNot connected: restart tmrw with --ide."),
        }
        text
    }
}

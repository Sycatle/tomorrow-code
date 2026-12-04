//! `tmrw mcp serve`: the core tools of tmrw offered to an MCP client under the policy of the
//! folder. The commands run in the sandbox; nothing can be approved.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tmrw_mcp::{Gate, ResultFormat, ToolServer};
use tmrw_tools::{Edit, FileState, Glob, Grep, NotebookEdit, Read, Shells, TaskStop, Tool, Write};

use crate::cli::{ServeResultFormat, ServeTransport};
use crate::session::{Audience, Permissions};

pub struct Serve {
    pub transport: ServeTransport,
    pub port: u16,
    pub result_format: ServeResultFormat,
    pub verbose: bool,
}

struct Policy(Permissions);

impl Gate for Policy {
    fn check(&self, tool: &str, input: &Value) -> Result<(), String> {
        self.0.check(tool, input)
    }
}

impl Serve {
    pub async fn run(self, cwd: PathBuf, vars: HashMap<String, String>) -> Result<(), String> {
        let env = crate::session::Env {
            cwd: cwd.clone(),
            journal: cwd.join(".tmrw-serve"),
            stdin: None,
            vars,
            account: None,
            local: false,
            trust: Default::default(),
            host: None,
            sdk_mcp: None,
        };
        let permissions = Permissions::new(
            None,
            &[],
            &[],
            &[],
            &env,
            &Default::default(),
            Audience::Headless,
        );
        let mut warnings = Vec::new();
        let shells = Shells::new(tmrw_tools::scratch_dir());
        let bash = permissions
            .bash(cwd.clone(), &mut warnings)?
            .with_shells(shells.clone());
        for warning in permissions.warnings().iter().chain(&warnings) {
            eprintln!("[serve-mode] {warning}");
        }
        let files = FileState::default();
        let tools: Vec<Arc<dyn Tool>> = vec![
            Arc::new(Read::new(files.clone())),
            Arc::new(Write::new(files.clone())),
            Arc::new(Edit::new(files.clone())),
            Arc::new(NotebookEdit::new(files)),
            Arc::new(Glob::new(cwd.clone()).with_read_denials(permissions.read_denials())),
            Arc::new(Grep::new(cwd)),
            Arc::new(bash),
            Arc::new(TaskStop::new(shells)),
        ];
        let format = match self.result_format {
            ServeResultFormat::Raw => ResultFormat::Raw,
            ServeResultFormat::Rendered => ResultFormat::Rendered,
        };
        let server = ToolServer::new(tools, Arc::new(Policy(permissions)), format, self.verbose);
        match self.transport {
            ServeTransport::Stdio => server.serve_stdio().await.map_err(|e| e.to_string()),
            ServeTransport::Http => {
                let token = token()?;
                server
                    .serve_http(self.port, token.clone(), |port| {
                        eprintln!("MCP server listening on http://127.0.0.1:{port}/mcp");
                        eprintln!("Authorization: Bearer {token}");
                    })
                    .await
                    .map_err(|e| e.to_string())
            }
        }
    }
}

/// 32 random bytes in hex: 64 characters.
fn token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

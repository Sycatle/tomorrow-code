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
                let set = |name: &str| {
                    env.vars
                        .get(name)
                        .filter(|value| !value.is_empty())
                        .map(PathBuf::from)
                };
                let home = set("HOME");
                let config_dir = set("CLAUDE_CONFIG_DIR")
                    .or_else(|| home.as_ref().map(|home| home.join(".claude")));
                let root = tmrw_config::project_root(&env.cwd, home.as_deref());
                let settings: Vec<Value> = config_dir
                    .map(|config_dir| {
                        tmrw_policy::SettingsFiles::read(&root, &config_dir)
                            .files()
                            .iter()
                            .filter_map(|file| serde_json::from_str(file.json()).ok())
                            .collect()
                    })
                    .unwrap_or_default();
                for line in hooks_not_run(&settings) {
                    eprintln!("{line}");
                }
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

/// What `tmrw mcp serve --transport http` says when the transport is not right after
/// `mcp serve`, as Claude Code.
pub const MISPLACED_TRANSPORT: &str = "Error: --transport http must come right after \"tmrw mcp serve\", followed only by --port, --result-format, --session-tunnel, --debug or --verbose";

/// Whether `--transport http` comes right after `mcp serve` in `args` (the arguments after the
/// program), followed only by the options Claude Code allows there.
pub fn transport_placed(args: &[String]) -> bool {
    let [mcp, serve, rest @ ..] = args else {
        return false;
    };
    if mcp != "mcp" || serve != "serve" {
        return false;
    }
    let rest = match rest {
        [first, rest @ ..] if first == "--transport=http" => rest,
        [first, http, rest @ ..] if first == "--transport" && http == "http" => rest,
        _ => return false,
    };
    rest.iter().all(|arg| {
        let value = |prefix: &str, ok: &dyn Fn(&str) -> bool| {
            arg.strip_prefix(prefix).is_some_and(|value| ok(value))
        };
        let number = |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
        let format = |value: &str| value == "raw" || value == "rendered";
        matches!(
            arg.as_str(),
            "--port"
                | "--result-format"
                | "raw"
                | "rendered"
                | "--session-tunnel"
                | "--debug"
                | "-d"
                | "--verbose"
        ) || number(arg)
            || value("--port=", &number)
            || value("--result-format=", &format)
    })
}

/// The lines that say which hooks of the settings `tmrw mcp serve --transport http` does not run,
/// by event, as Claude Code warns of them.
pub fn hooks_not_run(settings: &[Value]) -> Vec<String> {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for file in settings {
        let Some(events) = file["hooks"].as_object() else {
            continue;
        };
        for (event, groups) in events {
            let hooks: usize = groups
                .as_array()
                .into_iter()
                .flatten()
                .map(|group| group["hooks"].as_array().map_or(0, Vec::len))
                .sum();
            *counts.entry(event.clone()).or_default() += hooks;
        }
    }
    counts
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(event, count)| {
            let noun = if count == 1 { "hook" } else { "hooks" };
            format!(
                "Hooks: {count} {event} {noun} from settings or plugins not run: tmrw mcp serve --transport http never runs them (intended)"
            )
        })
        .collect()
}

/// 32 random bytes in hex: 64 characters.
fn token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn the_http_transport_comes_right_after_mcp_serve_with_only_its_options() {
        assert!(transport_placed(&args(
            "mcp serve --transport http --port 8080 --verbose"
        )));
        assert!(transport_placed(&args(
            "mcp serve --transport=http --result-format=raw -d"
        )));
        assert!(!transport_placed(&args(
            "mcp serve --port 8080 --transport http"
        )));
        assert!(!transport_placed(&args(
            "mcp serve --transport http --model x"
        )));
    }

    #[test]
    fn the_hooks_of_the_settings_are_said_not_run_by_event() {
        let settings = [
            json!({"hooks": {"FileChanged": [{"hooks": [{"type": "command", "command": "a"}]}]}}),
            json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
                {"type": "http", "url": "http://x"}, {"type": "command", "command": "b"}]}]}}),
        ];
        assert_eq!(
            hooks_not_run(&settings),
            [
                "Hooks: 1 FileChanged hook from settings or plugins not run: tmrw mcp serve --transport http never runs them (intended)",
                "Hooks: 2 PreToolUse hooks from settings or plugins not run: tmrw mcp serve --transport http never runs them (intended)",
            ]
        );
    }
}

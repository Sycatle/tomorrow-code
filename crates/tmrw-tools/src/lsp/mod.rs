//! `LSP`: the code intelligence of the language servers that plugins declare, as Claude Code
//! 2.1.330 offers it. A server starts at the first call on a file of its extensions, sees the
//! file as it is on disk at each call, and answers in the compact form of Claude Code
//! (`path:line:col`, paths relative to the session's directory). A file the session edits is
//! shown to its server too, and what the servers publish is told to the model
//! ([`LspDiagnostics`]).

mod config;
mod diagnostics;
mod operation;
mod rpc;
mod server;
mod uri;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

pub use config::LspServerConfig;

use crate::{Failure, ReportedCall, Tool, ToolContent, parse_input};
use diagnostics::Diagnostics;
use operation::{NO_CALL_ITEM, Operation, location_uri};
use server::LspServer;

/// A file larger than this is not sent to a server.
const MAX_FILE_BYTES: u64 = 10_000_000;
/// The paths `git check-ignore` is asked about at once, and how long it may take.
const IGNORE_BATCH: usize = 50;
const IGNORE_TIMEOUT: Duration = Duration::from_secs(5);

const DESCRIPTION: &str = "Interact with Language Server Protocol (LSP) servers to get code intelligence features.

Supported operations:
- goToDefinition: Find where a symbol is defined
- findReferences: Find all references to a symbol
- hover: Get hover information (documentation, type info) for a symbol
- documentSymbol: Get all symbols (functions, classes, variables) in a document
- workspaceSymbol: Search for symbols matching a query across the entire workspace
- goToImplementation: Find implementations of an interface or abstract method
- prepareCallHierarchy: Get call hierarchy item at a position (functions/methods)
- incomingCalls: Find all functions/methods that call the function at a position
- outgoingCalls: Find all functions/methods called by the function at a position

All operations require:
- filePath: The file to operate on
- line: The line number (1-based, as shown in editors)
- character: The character offset (1-based, as shown in editors)

The workspaceSymbol operation also takes:
- query: The symbol name or partial name to search for. Always provide it \u{2014} most language servers return no results for an empty query.

Note: LSP servers must be configured for the file type. If no server is available, an error will be returned.";

/// The tool, over the servers of the session's plugins.
pub struct Lsp {
    servers: Arc<Servers>,
}

/// The servers of the session's plugins, shared by the tool and the diagnostics.
struct Servers {
    cwd: PathBuf,
    servers: Vec<LspServer>,
    /// Each extension, lower case with its dot, and the first server declared for it.
    by_extension: HashMap<String, usize>,
    diagnostics: Arc<Diagnostics>,
}

impl Servers {
    fn server_for(&self, extension: &str) -> Option<&LspServer> {
        self.by_extension
            .get(extension)
            .and_then(|&index| self.servers.get(index))
    }

    /// Shows the file at the absolute `path`, just written, to its server, started now if it
    /// is not, then tells it the file was saved, as Claude Code does after an edit.
    async fn show_saved(&self, path: &Path) -> Result<(), String> {
        let extension = extension_of(path);
        let Some(server) = self.server_for(&extension) else {
            return Ok(());
        };
        let live = server.live().await?;
        let text = tokio::fs::read(path)
            .await
            .map_err(|error| error.to_string())?;
        let uri = uri::from_path(path);
        live.sync(
            &uri,
            server.config().language(&extension),
            &String::from_utf8_lossy(&text),
        );
        live.saved(&uri);
        Ok(())
    }
}

/// The diagnostics the servers publish, told to the model as Claude Code 2.1.330 tells them:
/// after each step of a conversation, those it was not told yet, in a `<new-diagnostics>` block.
/// Clones share the same servers and the same diagnostics.
#[derive(Clone)]
pub struct LspDiagnostics {
    servers: Arc<Servers>,
}

impl LspDiagnostics {
    /// The file at the absolute `path` was written by the session: what was told of it may be
    /// told again, and its server, if one handles it, is shown its new text in the background.
    pub fn edited(&self, path: &Path) {
        self.servers.diagnostics.edited(&path.to_string_lossy());
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (servers, path) = (self.servers.clone(), path.to_path_buf());
        // As in Claude Code, a server that fails here fails again at the next LSP call, which
        // says why.
        runtime.spawn(async move {
            let _ = servers.show_saved(&path).await;
        });
    }

    /// What the model was not told yet, `None` when nothing is new.
    pub fn take(&self) -> Option<String> {
        self.servers.diagnostics.take()
    }

    /// Stops the servers that run, as Claude Code does when the session ends: `shutdown`, then
    /// `exit`, within the `shutdownTimeout` of each, after which the process is killed.
    pub async fn shutdown(&self) {
        futures::future::join_all(self.servers.servers.iter().map(LspServer::stop)).await;
    }
}

/// An edit tool (Edit, Write, NotebookEdit) whose successful calls show the file to its language
/// server: those of the subagents too, as in Claude Code, which tells only the main conversation.
pub struct LspShown<T> {
    inner: T,
    diagnostics: Option<LspDiagnostics>,
}

impl<T: Tool> LspShown<T> {
    pub fn new(inner: T, diagnostics: Option<LspDiagnostics>) -> Self {
        Self { inner, diagnostics }
    }

    fn shown(&self, input: &Value, succeeded: bool) {
        let Some(diagnostics) = self.diagnostics.as_ref().filter(|_| succeeded) else {
            return;
        };
        let path = ["file_path", "notebook_path"]
            .iter()
            .find_map(|key| input.get(*key).and_then(Value::as_str));
        if let Some(path) = path {
            diagnostics.edited(&diagnostics.servers.cwd.join(path));
        }
    }
}

impl<T: Tool> Tool for LspShown<T> {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn concurrent(&self) -> bool {
        self.inner.concurrent()
    }

    fn output_limit(&self, input: &Value) -> crate::OutputLimit {
        self.inner.output_limit(input)
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let result = self.inner.call(input.clone()).await;
            self.shown(&input, result.is_ok());
            result
        })
    }

    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move {
            let result = self.inner.call_content(input.clone()).await;
            self.shown(&input, result.is_ok());
            result
        })
    }

    fn call_reported(&self, input: Value) -> ReportedCall<'_> {
        ReportedCall::reported(Box::pin(async move {
            let reported = self.inner.call_reported(input.clone()).await;
            self.shown(&input, reported.result().is_ok());
            reported
        }))
    }
}

/// The extension of `path`, lower case with its dot; empty without one.
fn extension_of(path: &Path) -> String {
    path.extension()
        .map(|extension| format!(".{}", extension.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

impl Lsp {
    /// The tool over the servers `declared`, by name, in the order they were declared; `None`
    /// when there is none, as Claude Code then does not offer it. A server runs in `cwd` with
    /// the variables `env` and its own. An extension two servers claim goes to the first, with a
    /// warning.
    pub fn new(
        cwd: PathBuf,
        env: HashMap<String, String>,
        declared: Vec<(String, LspServerConfig)>,
        warnings: &mut Vec<String>,
    ) -> Option<Self> {
        if declared.is_empty() {
            return None;
        }
        let env = Arc::new(env);
        let diagnostics = Arc::new(Diagnostics::default());
        let mut by_extension = HashMap::new();
        let mut servers = Vec::new();
        for (index, (name, config)) in declared.into_iter().enumerate() {
            for extension in config.extensions() {
                match by_extension.get(extension) {
                    None => {
                        by_extension.insert(extension.to_owned(), index);
                    }
                    Some(&first) => warnings.push(format!(
                        "LSP: extension {extension} already handled by \"{}\"; \"{name}\" will not be used for {extension} files",
                        servers.get(first).map_or("", |server: &LspServer| server.name())
                    )),
                }
            }
            servers.push(LspServer::new(
                name,
                config,
                cwd.clone(),
                env.clone(),
                &diagnostics,
            ));
        }
        Some(Self {
            servers: Arc::new(Servers {
                cwd,
                servers,
                by_extension,
                diagnostics,
            }),
        })
    }

    /// The diagnostics of these servers, for the session to tell.
    pub fn diagnostics(&self) -> LspDiagnostics {
        LspDiagnostics {
            servers: self.servers.clone(),
        }
    }

    async fn run(&self, input: Input) -> Result<String, String> {
        let path = self.servers.cwd.join(&input.file_path);
        let metadata = match tokio::fs::metadata(&path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!("File does not exist: {}", input.file_path));
            }
            Err(error) => {
                return Err(format!("Cannot access file: {}. {error}", input.file_path));
            }
        };
        if !metadata.is_file() {
            return Err(format!("Path is not a file: {}", input.file_path));
        }
        let operation = input.operation;
        let extension = extension_of(&path);
        if metadata.len() > MAX_FILE_BYTES {
            return Ok(format!(
                "File too large for LSP analysis ({}MB exceeds 10MB limit)",
                metadata.len().div_ceil(1_000_000)
            ));
        }
        let Some(server) = self.servers.server_for(&extension) else {
            return Ok(format!(
                "No LSP server available for file type: {extension}"
            ));
        };
        match self.ask(server, &path, &extension, &input).await {
            Ok(text) => Ok(text),
            Err(error) => Ok(format!("Error performing {}: {error}", operation.name())),
        }
    }

    /// The answer of `server` to the call `input` on the file at `path`, written for the model.
    async fn ask(
        &self,
        server: &LspServer,
        path: &Path,
        extension: &str,
        input: &Input,
    ) -> Result<String, String> {
        let live = server.live().await?;
        let text = tokio::fs::read(path)
            .await
            .map_err(|error| error.to_string())?;
        let uri = uri::from_path(path);
        live.sync(
            &uri,
            server.config().language(extension),
            &String::from_utf8_lossy(&text),
        );
        let operation = input.operation;
        let (method, params) = operation.request(
            &uri,
            input.line - 1,
            input.character - 1,
            input.query.as_deref(),
        );
        let mut result = live.request(method, params).await?;
        if let Some(method) = operation.calls_method() {
            let Some(item) = result.as_array().and_then(|items| items.first()).cloned() else {
                return Ok(NO_CALL_ITEM.to_owned());
            };
            result = live.request(method, json!({ "item": item })).await?;
        }
        if operation.drops_ignored() {
            result = self.drop_ignored(result).await;
        }
        Ok(operation.format(&result, &self.servers.cwd))
    }

    /// `result` without the locations in files git ignores, as Claude Code leaves out what is
    /// built or vendored. Outside a repository, or when git fails, nothing is left out.
    async fn drop_ignored(&self, result: Value) -> Value {
        let Value::Array(items) = result else {
            return result;
        };
        let mut paths = items
            .iter()
            .filter_map(location_uri)
            .map(uri::to_path)
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        let mut ignored = HashSet::new();
        for batch in paths.chunks(IGNORE_BATCH) {
            ignored.extend(self.check_ignore(batch).await);
        }
        if ignored.is_empty() {
            return Value::Array(items);
        }
        Value::Array(
            items
                .into_iter()
                .filter(|item| {
                    location_uri(item).is_none_or(|uri| !ignored.contains(&uri::to_path(uri)))
                })
                .collect(),
        )
    }

    async fn check_ignore(&self, paths: &[String]) -> Vec<String> {
        let run = tokio::process::Command::new("git")
            .arg("check-ignore")
            .args(paths)
            .current_dir(&self.servers.cwd)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        match tokio::time::timeout(IGNORE_TIMEOUT, run).await {
            Ok(Ok(output)) if output.status.success() => String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Input {
    operation: Operation,
    file_path: String,
    line: u64,
    character: u64,
    #[serde(default)]
    query: Option<String>,
}

impl Tool for Lsp {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "LSP".into(),
            description: DESCRIPTION.into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "operation": {
                        "description": "The LSP operation to perform",
                        "type": "string",
                        "enum": [
                            "goToDefinition", "findReferences", "hover", "documentSymbol",
                            "workspaceSymbol", "goToImplementation", "prepareCallHierarchy",
                            "incomingCalls", "outgoingCalls"
                        ]
                    },
                    "filePath": {
                        "description": "The absolute or relative path to the file",
                        "type": "string"
                    },
                    "line": {
                        "description": "The line number (1-based, as shown in editors)",
                        "type": "integer",
                        "exclusiveMinimum": 0,
                        "maximum": 9_007_199_254_740_991_u64
                    },
                    "character": {
                        "description": "The character offset (1-based, as shown in editors)",
                        "type": "integer",
                        "exclusiveMinimum": 0,
                        "maximum": 9_007_199_254_740_991_u64
                    },
                    "query": {
                        "description": "The symbol name or partial name to search for (workspaceSymbol only). Most language servers return no results for an empty query, so always provide it when using workspaceSymbol.",
                        "type": "string"
                    }
                },
                "required": ["operation", "filePath", "line", "character"],
                "additionalProperties": false
            }),
        }
    }

    /// Calls only read: they may run together, as in Claude Code.
    fn concurrent(&self) -> bool {
        true
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input: Input = parse_input("LSP", input)?;
            if input.line == 0 || input.character == 0 {
                return Err(
                    "Invalid input for LSP: line and character are 1-based, so at least 1".into(),
                );
            }
            self.run(input).await
        })
    }
}

#[cfg(test)]
mod tests;

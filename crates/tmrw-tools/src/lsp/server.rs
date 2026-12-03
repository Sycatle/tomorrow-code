//! One language server: started at the first call on a file it handles, restarted after a crash
//! as its configuration allows, and kept in step with the files it was shown.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use super::config::LspServerConfig;
use super::diagnostics::Diagnostics;
use super::rpc::{CONTENT_MODIFIED, Connection, Inbound, Launch, OnDiagnostics};

/// The documents a server keeps open; the least recently used one is closed past this.
const OPEN_DOCUMENTS: usize = 50;
/// A request whose document changed meanwhile is sent again this many times, after 500 ms, then
/// twice as long each time.
const CONTENT_MODIFIED_RETRIES: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(500);

/// A server as a plugin declared it, and its process once started.
pub(super) struct LspServer {
    name: String,
    config: LspServerConfig,
    /// The session's directory: the server runs there, and it is the workspace unless the
    /// configuration names another.
    cwd: PathBuf,
    /// The session's variables, which the server's own complete.
    env: Arc<HashMap<String, String>>,
    /// Where its diagnostics go; `None` when its configuration turns them off.
    diagnostics: Option<Arc<Diagnostics>>,
    state: tokio::sync::Mutex<State>,
}

#[derive(Default)]
struct State {
    live: Option<Arc<Live>>,
    /// Why the last start failed, or why the process ended.
    failure: Option<String>,
    /// The crashes since the last start that succeeded.
    crashes: u32,
}

impl LspServer {
    pub(super) fn new(
        name: String,
        config: LspServerConfig,
        cwd: PathBuf,
        env: Arc<HashMap<String, String>>,
        diagnostics: &Arc<Diagnostics>,
    ) -> Self {
        let diagnostics = config.diagnostics().then(|| diagnostics.clone());
        Self {
            name,
            config,
            cwd,
            env,
            diagnostics,
            state: tokio::sync::Mutex::default(),
        }
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn config(&self) -> &LspServerConfig {
        &self.config
    }

    /// Stops the server if it runs; the next call starts it again.
    pub(super) async fn stop(&self) {
        let live = self.state.lock().await.live.take();
        if let Some(live) = live {
            live.connection.stop(self.config.shutdown_timeout()).await;
        }
    }

    /// The running server, started now if it is not: a crash is followed by a start unless the
    /// configuration forbids it or the crashes since the last good start passed its limit.
    pub(super) async fn live(&self) -> Result<Arc<Live>, String> {
        let mut state = self.state.lock().await;
        if let Some(live) = &state.live {
            match live.connection.ended() {
                None => return Ok(live.clone()),
                Some(reason) => {
                    state.live = None;
                    state.failure = Some(reason);
                    state.crashes += 1;
                }
            }
        }
        if let Some(failure) = state.failure.as_ref().filter(|_| state.crashes > 0) {
            match self.config.restarts() {
                None => return Err(failure.clone()),
                Some(max) if state.crashes > max => {
                    return Err(format!(
                        "LSP server '{}' exceeded max crash recovery attempts ({max}); last crash: {failure}",
                        self.name
                    ));
                }
                Some(_) => {}
            }
        }
        match self.start().await {
            Ok(live) => {
                let live = Arc::new(live);
                *state = State {
                    live: Some(live.clone()),
                    ..State::default()
                };
                Ok(live)
            }
            Err(error) => {
                state.failure = Some(error.clone());
                Err(error)
            }
        }
    }

    async fn start(&self) -> Result<Live, String> {
        let launch = Launch {
            command: self.config.command(),
            args: self.config.args(),
            base_env: &self.env,
            env: self.config.env(),
            cwd: &self.cwd,
        };
        let documents = Arc::new(Mutex::new(Documents::default()));
        let on_diagnostics = self.diagnostics.clone().map(|diagnostics| {
            let documents = documents.clone();
            Box::new(move |params: &Value| {
                diagnostics.publish(params, |uri| {
                    documents
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .version(uri)
                        .map(i64::from)
                });
            }) as OnDiagnostics
        });
        let connection = Connection::spawn(
            &self.name,
            &launch,
            Inbound::new(self.config.settings().cloned(), on_diagnostics),
        )
        .map_err(|error| error.to_string())?;
        let root = self
            .config
            .workspace_folder()
            .map_or_else(|| self.cwd.clone(), PathBuf::from);
        let params = self.initialize_params(&root);
        let timeout = self.config.startup_timeout();
        if let Err(error) = connection.request("initialize", params, timeout).await {
            return Err(match connection.ended() {
                Some(crash) => crash,
                None if error.timed_out() => format!(
                    "LSP server '{}' timed out after {}ms during initialization",
                    self.name,
                    timeout.unwrap_or_default().as_millis()
                ),
                None => error.message().to_owned(),
            });
        }
        connection.notify("initialized", json!({}));
        if let Some(settings) = self.config.settings() {
            connection.notify(
                "workspace/didChangeConfiguration",
                json!({ "settings": settings }),
            );
        }
        Ok(Live {
            name: self.name.clone(),
            connection,
            documents,
            request_timeout: self.config.request_timeout(),
        })
    }

    /// What Claude Code 2.1.330 tells a server of itself and of the workspace `root`.
    fn initialize_params(&self, root: &Path) -> Value {
        let uri = super::uri::from_path(root);
        let name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "tmrw", "version": env!("CARGO_PKG_VERSION") },
            "initializationOptions": self.config.initialization_options(),
            "workspaceFolders": [{ "uri": uri, "name": name }],
            "rootPath": root.display().to_string(),
            "rootUri": uri,
            "capabilities": {
                "workspace": {
                    "configuration": self.config.settings().is_some(),
                    "workspaceFolders": false,
                    "didChangeWatchedFiles": { "dynamicRegistration": false },
                },
                "textDocument": {
                    "synchronization": {
                        "dynamicRegistration": false,
                        "willSave": false,
                        "willSaveWaitUntil": false,
                        "didSave": true,
                    },
                    "publishDiagnostics": {
                        "relatedInformation": true,
                        "tagSupport": { "valueSet": [1, 2] },
                        "versionSupport": false,
                        "codeDescriptionSupport": true,
                        "dataSupport": false,
                    },
                    "hover": {
                        "dynamicRegistration": false,
                        "contentFormat": ["markdown", "plaintext"],
                    },
                    "definition": { "dynamicRegistration": false, "linkSupport": true },
                    "references": { "dynamicRegistration": false },
                    "documentSymbol": {
                        "dynamicRegistration": false,
                        "hierarchicalDocumentSymbolSupport": true,
                    },
                    "callHierarchy": { "dynamicRegistration": false },
                },
                "general": { "positionEncodings": ["utf-16"] },
            },
        })
    }
}

/// A started server and the documents it was shown.
pub(super) struct Live {
    name: String,
    connection: Connection,
    /// Shared with what takes the server's diagnostics, which drops those of an older version.
    documents: Arc<Mutex<Documents>>,
    request_timeout: Duration,
}

impl Live {
    /// Shows the server the file at `uri` as it is now: opened the first time, its whole text
    /// sent again when it changed since. The least recently used document past 50 is closed.
    pub(super) fn sync(&self, uri: &str, language: &str, text: &str) {
        let mut documents = self
            .documents
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match documents.touch(uri, fingerprint(text)) {
            Shown::Unchanged => {}
            Shown::Opened(version) => self.connection.notify(
                "textDocument/didOpen",
                json!({ "textDocument": {
                    "uri": uri, "languageId": language, "version": version, "text": text,
                } }),
            ),
            Shown::Changed(version) => self.connection.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": version },
                    "contentChanges": [{ "text": text }],
                }),
            ),
        }
        for evicted in documents.evict() {
            self.connection.notify(
                "textDocument/didClose",
                json!({ "textDocument": { "uri": evicted } }),
            );
        }
    }

    /// The file at `uri`, shown with [`Self::sync`], was saved: the server is told so.
    pub(super) fn saved(&self, uri: &str) {
        let open = self
            .documents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .version(uri)
            .is_some();
        if open {
            self.connection.notify(
                "textDocument/didSave",
                json!({ "textDocument": { "uri": uri } }),
            );
        }
    }

    /// The result of `method`: a document that changed meanwhile has it asked again.
    pub(super) async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut attempt = 0;
        loop {
            let answer = self
                .connection
                .request(method, params.clone(), Some(self.request_timeout))
                .await;
            match answer {
                Ok(result) => return Ok(result),
                Err(error)
                    if error.code() == Some(CONTENT_MODIFIED)
                        && attempt < CONTENT_MODIFIED_RETRIES =>
                {
                    tokio::time::sleep(RETRY_DELAY * 2u32.pow(attempt)).await;
                    attempt += 1;
                }
                Err(error) => {
                    return Err(format!(
                        "LSP request '{method}' failed for server '{}': {}",
                        self.name,
                        error.message()
                    ));
                }
            }
        }
    }
}

/// What showing a document did.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    Unchanged,
    Opened(i32),
    Changed(i32),
}

/// The open documents, the most recently used last, with the version and the fingerprint of the
/// text the server has.
#[derive(Default)]
struct Documents {
    order: VecDeque<String>,
    known: HashMap<String, (i32, u64)>,
}

impl Documents {
    fn touch(&mut self, uri: &str, fingerprint: u64) -> Shown {
        if let Some(at) = self.order.iter().position(|open| open == uri) {
            self.order.remove(at);
        }
        self.order.push_back(uri.to_owned());
        match self.known.get_mut(uri) {
            None => {
                self.known.insert(uri.to_owned(), (1, fingerprint));
                Shown::Opened(1)
            }
            Some((_, known)) if *known == fingerprint => Shown::Unchanged,
            Some((version, known)) => {
                *version += 1;
                *known = fingerprint;
                Shown::Changed(*version)
            }
        }
    }

    /// The version the server has of the open document `uri`.
    fn version(&self, uri: &str) -> Option<i32> {
        self.known.get(uri).map(|(version, _)| *version)
    }

    /// The documents closed to keep 50 open, the oldest first.
    fn evict(&mut self) -> Vec<String> {
        let mut evicted = Vec::new();
        while self.order.len() > OPEN_DOCUMENTS {
            if let Some(uri) = self.order.pop_front() {
                self.known.remove(&uri);
                evicted.push(uri);
            }
        }
        evicted
    }
}

fn fingerprint(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_is_opened_once_changed_when_its_text_does_and_the_oldest_closed_past_fifty() {
        let mut documents = Documents::default();
        assert_eq!(documents.touch("file:///a", 1), Shown::Opened(1));
        assert_eq!(documents.touch("file:///a", 1), Shown::Unchanged);
        assert_eq!(documents.touch("file:///a", 2), Shown::Changed(2));
        assert_eq!(documents.version("file:///a"), Some(2));
        for n in 0..50 {
            documents.touch(&format!("file:///{n}"), 0);
        }
        assert_eq!(documents.evict(), ["file:///a"]);
        assert_eq!(documents.touch("file:///a", 2), Shown::Opened(1));
    }
}

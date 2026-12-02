//! OAuth of the HTTP and SSE servers (MCP authorization): the credentials kept on disk, readable by
//! the user alone, the sign-in with its callback on this machine, and the sign-out.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationRequest, AuthorizationSession, CredentialStore,
    StoredCredentials,
};
use serde_json::Value;

use crate::transport::Remote;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// How long the sign-in waits for the browser to come back.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(300);
const PAGE_DONE: &str = "<html><body><h1>Authentication successful</h1><p>You can close this \
                         window and return to tmrw.</p></body></html>";
const PAGE_FAILED: &str = "<html><body><h1>Authentication failed</h1><p>Return to tmrw for \
                           details.</p></body></html>";

/// The file that holds the OAuth credentials of every server, `{"<server>|<url>": {...}}`: a
/// changed URL needs a new sign-in. Created 0600 in a 0700 directory, and kept 0600.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CredentialFile {
    path: PathBuf,
}

impl CredentialFile {
    /// `$XDG_DATA_HOME/tmrw/mcp-credentials.json`, else `~/.local/share/tmrw/mcp-credentials.json`.
    pub(crate) fn from_env(env: &HashMap<String, String>) -> Option<Self> {
        let set = |key: &str| {
            env.get(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let data =
            set("XDG_DATA_HOME").or_else(|| set("HOME").map(|home| home.join(".local/share")))?;
        Some(Self {
            path: data.join("tmrw").join("mcp-credentials.json"),
        })
    }

    /// Whether credentials are kept for this server.
    pub(crate) fn holds(&self, key: &str) -> bool {
        self.read().is_ok_and(|all| all.contains_key(key))
    }

    /// Forgets the credentials of a server; whether there were some.
    pub(crate) fn forget(&self, key: &str) -> Result<bool, String> {
        let _lock = self.lock()?;
        let mut all = self.read()?;
        let held = all.remove(key).is_some();
        if held {
            self.write(&all)?;
        }
        Ok(held)
    }

    /// What rmcp loads and saves the credentials of one server through.
    pub(crate) fn of(&self, key: String) -> ServerCredentials {
        ServerCredentials {
            file: self.clone(),
            key,
        }
    }

    /// Takes `mcp-credentials.json.lock`, held until the returned file is closed: two processes
    /// (two sessions, a session and `tmrw mcp login`) that write at once do not lose each other's
    /// tokens. The writes are short; the wait blocks.
    fn lock(&self) -> Result<std::fs::File, String> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let mut name = self.path.file_name().unwrap_or_default().to_owned();
        name.push(".lock");
        let path = self.path.with_file_name(name);
        let fail = |error: std::io::Error| format!("cannot lock {}: {error}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(fail)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(fail)?;
        fs4::FileExt::lock(&file).map_err(fail)?;
        Ok(file)
    }

    fn read(&self) -> Result<BTreeMap<String, Value>, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) if text.trim().is_empty() => Ok(BTreeMap::new()),
            Ok(text) => serde_json::from_str(&text)
                .map_err(|error| format!("{}: invalid JSON: {error}", self.path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(format!("{}: {error}", self.path.display())),
        }
    }

    /// Replaces the file atomically. The temporary file is created 0600, so the credentials are
    /// never readable by others, even for a moment.
    fn write(&self, all: &BTreeMap<String, Value>) -> Result<(), String> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let fail = |error: std::io::Error| format!("{}: {error}", self.path.display());
        if let Some(dir) = self.path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(fail)?;
        }
        let text = serde_json::to_string_pretty(all).map_err(|error| error.to_string())?;
        let temp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(fail)?;
        std::fs::rename(&temp, &self.path).map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            fail(error)
        })
    }
}

/// The key of a server in the file.
pub(crate) fn key(name: &str, url: &str) -> String {
    format!("{name}|{url}")
}

/// The credentials of one server in the [`CredentialFile`].
pub(crate) struct ServerCredentials {
    file: CredentialFile,
    key: String,
}

#[async_trait::async_trait]
impl CredentialStore for ServerCredentials {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let all = self.file.read().map_err(AuthError::InternalError)?;
        all.get(&self.key)
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()
            .map_err(|error| AuthError::InternalError(error.to_string()))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let value = serde_json::to_value(&credentials)
            .map_err(|error| AuthError::InternalError(error.to_string()))?;
        let _lock = self.file.lock().map_err(AuthError::CredentialStoreError)?;
        let mut all = self.file.read().map_err(AuthError::InternalError)?;
        all.insert(self.key.clone(), value);
        self.file.write(&all).map_err(AuthError::InternalError)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        self.file
            .forget(&self.key)
            .map(|_| ())
            .map_err(AuthError::InternalError)
    }
}

/// How the sign-in shows the user where to authorize.
pub trait Browser: Send + Sync {
    /// Opens `url`; `false` when it could not, and the user opens it by hand.
    fn open(&self, url: &str) -> bool;
}

/// The browser of the desktop, through `xdg-open`.
pub struct SystemBrowser;

impl Browser for SystemBrowser {
    fn open(&self, url: &str) -> bool {
        std::process::Command::new("xdg-open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    }
}

/// What a server declares about its OAuth client: `"oauth": {"clientId", "callbackPort"}`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OAuthClient {
    pub(crate) client_id: Option<String>,
    pub(crate) callback_port: Option<u16>,
}

/// One sign-in to a server: the callback listens on this machine while the user authorizes.
pub(crate) struct SignIn<'a> {
    name: &'a str,
    url: &'a str,
    client: &'a OAuthClient,
    file: &'a CredentialFile,
}

impl<'a> SignIn<'a> {
    /// The sign-in to a remote server; `Err` when its credentials have nowhere to be kept.
    pub(crate) fn of(name: &'a str, remote: &'a Remote) -> Result<Self, String> {
        let file = remote.credentials.as_ref().ok_or_else(|| {
            incomplete(
                name,
                "HOME is not set: the credentials have nowhere to be kept",
            )
        })?;
        Ok(Self {
            name,
            url: &remote.url,
            client: &remote.oauth,
            file,
        })
    }

    /// Discovers the authorization server, registers tmrw unless a client is declared, sends the
    /// user to authorize, and keeps the tokens the callback brings. `show` gets the lines for the
    /// user as they come.
    pub(crate) async fn run(
        self,
        browser: Option<&dyn Browser>,
        show: &mut (dyn FnMut(String) + Send),
    ) -> Result<(), String> {
        let name = self.name;
        let port = self.client.callback_port.unwrap_or(0);
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|error| format!("cannot listen for the callback on port {port}: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let redirect = format!("http://localhost:{port}/callback");
        let mut manager = AuthorizationManager::new_allowing_private_addresses(self.url)
            .await
            .map_err(|error| error.to_string())?;
        manager.set_credential_store(self.file.of(key(name, self.url)));
        let metadata = manager
            .resolve_metadata()
            .await
            .map_err(|error| format!("cannot discover its authorization server: {error}"))?;
        manager.set_metadata(metadata.metadata);
        let mut request = AuthorizationRequest::new(redirect).with_client_name("tmrw");
        if let Some(id) = &self.client.client_id {
            request = request.with_preregistered_client(id.clone());
        }
        let session = AuthorizationSession::new(manager, request)
            .await
            .map_err(|(_, error)| error.to_string())?;
        let url = session.get_authorization_url().to_owned();
        match browser {
            Some(browser) if browser.open(&url) => show(format!(
                "Opening browser to authorize \"{name}\"\u{2026}\nIf it didn't open, visit:\n{url}"
            )),
            _ => show(format!("Open this URL to authorize \"{name}\":\n{url}")),
        }
        let callback = tokio::time::timeout(SIGN_IN_TIMEOUT, callback(&listener, port))
            .await
            .map_err(|_| "the browser did not come back within 5 minutes".to_string())??;
        session
            .handle_callback_url(&callback)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}

/// What a sign-in to a server that is not remote says, as Claude Code says it.
pub(crate) fn unsupported(name: &str) -> String {
    format!(
        "\"{name}\" doesn't support OAuth login \u{2014} it's only available for HTTP and SSE \
         servers."
    )
}

/// What a sign-in that failed says.
pub(crate) fn incomplete(name: &str, why: &str) -> String {
    format!("Couldn't complete authentication for \"{name}\": {why}")
}

/// Waits for the browser on the callback and answers it with a page. Returns the URL it called.
async fn callback(listener: &TcpListener, port: u16) -> Result<String, String> {
    loop {
        let (mut socket, _) = listener.accept().await.map_err(|error| error.to_string())?;
        let mut head = Vec::new();
        let mut chunk = [0u8; 2048];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") && head.len() < 16 * 1024 {
            match socket.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => head.extend_from_slice(&chunk[..read]),
            }
        }
        let head = String::from_utf8_lossy(&head);
        let target = head
            .lines()
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .unwrap_or_default()
            .to_owned();
        if !target.starts_with("/callback") {
            let _ = answer(&mut socket, 404, "").await;
            continue;
        }
        let refused = target.contains("error=");
        let _ = answer(
            &mut socket,
            200,
            if refused { PAGE_FAILED } else { PAGE_DONE },
        )
        .await;
        if refused {
            let reason = query(&target, "error_description")
                .or_else(|| query(&target, "error"))
                .unwrap_or_default();
            return Err(format!("the authorization was refused: {reason}"));
        }
        return Ok(format!("http://localhost:{port}{target}"));
    }
}

fn query(target: &str, key: &str) -> Option<String> {
    let (_, query) = target.split_once('?')?;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value.replace('+', " "))
}

async fn answer(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    page: &str,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n",
        page.len()
    );
    socket.write_all(head.as_bytes()).await?;
    socket.write_all(page.as_bytes()).await?;
    socket.shutdown().await
}

/// The manager of a server for which credentials are kept, ready to sign its requests and to
/// refresh its tokens; `None` when there are none.
pub(crate) async fn signed_in(
    file: Option<&CredentialFile>,
    name: &str,
    url: &str,
) -> Result<Option<AuthorizationManager>, String> {
    let Some(file) = file else {
        return Ok(None);
    };
    let key = key(name, url);
    if !file.holds(&key) {
        return Ok(None);
    }
    let mut manager = AuthorizationManager::new_allowing_private_addresses(url)
        .await
        .map_err(|error| error.to_string())?;
    manager.set_credential_store(file.of(key));
    match manager.initialize_from_store().await {
        Ok(true) => Ok(Some(manager)),
        Ok(false) => Ok(None),
        Err(error) => Err(format!("cannot use the stored credentials: {error}")),
    }
}

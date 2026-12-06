//! How a server is joined: the transports a configuration can declare, each one a
//! [`ServerTransport`], and the checking and `${VAR}` expansion of a declared entry.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Debug;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::connect::{self, Client, Failure};
use crate::handler::Handler;
use crate::oauth::{CredentialFile, OAuthClient};

/// A way to join a server: stdio, streamable HTTP or legacy SSE. [`parse`] is the only place that
/// names them; everything else goes through this trait.
pub(crate) trait ServerTransport: Debug + Send + Sync {
    fn kind(&self) -> &'static str;

    /// The JSON `claude mcp add` stores.
    fn to_json(&self) -> Value;

    /// The same transport with every `${VAR}` expanded; the unset ones are recorded in `vars`.
    fn expand(self: Box<Self>, vars: &mut Expansion<'_>) -> Box<dyn ServerTransport>;

    /// What `mcp list` shows for it.
    fn summary(&self) -> String;

    /// What `mcp add` says it added.
    fn announce(&self, name: &str) -> String;

    /// The lines `mcp get` shows for it, each ending with a newline.
    fn details(&self) -> String;

    /// Whether a server that went down is brought back: a process of ours is started again, a
    /// remote one joined again.
    fn reconnectable(&self) -> bool;

    /// For a server that may start on first use, a stable hash of what starts it: what it listed
    /// is kept under it, and another command, other arguments or another environment make that
    /// stale. `None` for a server that connects at launch.
    fn fingerprint(&self) -> Option<String> {
        None
    }

    /// What a remote server is joined at, for its sign-in; `None` for a process of ours.
    fn remote(&self) -> Option<&Remote>;

    /// Starts the connection and runs the MCP handshake; `handler` answers the server. `name` is
    /// the server's, for its helpers and its credentials.
    fn open<'a>(
        &'a self,
        name: &'a str,
        handler: Handler,
    ) -> BoxFuture<'a, Result<Client, Failure>>;
}

#[derive(Debug)]
pub(crate) struct StdioServer {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

impl StdioServer {
    pub(crate) fn new(command: String, args: Vec<String>, env: BTreeMap<String, String>) -> Self {
        Self { command, args, env }
    }

    fn command_line(&self) -> String {
        std::iter::once(self.command.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl ServerTransport for StdioServer {
    fn kind(&self) -> &'static str {
        "stdio"
    }

    fn to_json(&self) -> Value {
        let mut entry = json!({ "type": self.kind() });
        entry["command"] = json!(self.command);
        entry["args"] = json!(self.args);
        entry["env"] = json!(self.env);
        entry
    }

    fn expand(self: Box<Self>, vars: &mut Expansion<'_>) -> Box<dyn ServerTransport> {
        let Self { command, args, env } = *self;
        Box::new(Self {
            command: vars.text(command),
            args: args.into_iter().map(|arg| vars.text(arg)).collect(),
            env: env
                .into_iter()
                .map(|(key, value)| (key, vars.text(value)))
                .collect(),
        })
    }

    fn summary(&self) -> String {
        self.command_line()
    }

    fn announce(&self, name: &str) -> String {
        format!(
            "stdio MCP server {name} with command: {}",
            self.command_line()
        )
    }

    fn details(&self) -> String {
        let mut text = format!(
            "  Type: stdio\n  Command: {}\n  Args: {}\n",
            self.command,
            self.args.join(" ")
        );
        if !self.env.is_empty() {
            text.push_str("  Environment:\n");
            for (key, value) in &self.env {
                text.push_str(&format!("    {key}={value}\n"));
            }
        }
        text
    }

    fn reconnectable(&self) -> bool {
        true
    }

    fn fingerprint(&self) -> Option<String> {
        let mut hash = Fnv::default();
        hash.write(&self.command);
        self.args.iter().for_each(|arg| hash.write(arg));
        for (key, value) in &self.env {
            hash.write(key);
            hash.write(value);
        }
        Some(format!("{:016x}", hash.0))
    }

    fn remote(&self) -> Option<&Remote> {
        None
    }

    fn open<'a>(
        &'a self,
        _name: &'a str,
        handler: Handler,
    ) -> BoxFuture<'a, Result<Client, Failure>> {
        Box::pin(async { Ok(connect::stdio(&self.command, &self.args, &self.env, handler).await?) })
    }
}

/// What the two remote transports share.
#[derive(Debug)]
pub(crate) struct Remote {
    pub(crate) url: String,
    pub(crate) headers: BTreeMap<String, String>,
    /// A command that prints a JSON object of extra headers, run at each connection.
    pub(crate) headers_helper: Option<String>,
    /// `oauth` of the entry: the client to sign in as, and the port of the callback.
    pub(crate) oauth: OAuthClient,
    /// Where the tokens of a sign-in are kept, once the entry is bound to its environment.
    pub(crate) credentials: Option<CredentialFile>,
}

impl Remote {
    fn to_json(&self, kind: &str) -> Value {
        let mut entry = json!({ "type": kind });
        entry["url"] = json!(self.url);
        if !self.headers.is_empty() {
            entry["headers"] = json!(self.headers);
        }
        if let Some(helper) = &self.headers_helper {
            entry["headersHelper"] = json!(helper);
        }
        let mut oauth = serde_json::Map::new();
        if let Some(id) = &self.oauth.client_id {
            oauth.insert("clientId".into(), json!(id));
        }
        if let Some(port) = self.oauth.callback_port {
            oauth.insert("callbackPort".into(), json!(port));
        }
        if !oauth.is_empty() {
            entry["oauth"] = Value::Object(oauth);
        }
        entry
    }

    fn expand(self, vars: &mut Expansion<'_>) -> Self {
        Self {
            url: vars.text(self.url),
            headers: self
                .headers
                .into_iter()
                .map(|(name, value)| (name, vars.text(value)))
                .collect(),
            headers_helper: self.headers_helper,
            oauth: self.oauth,
            credentials: vars.credentials.clone(),
        }
    }

    fn details(&self, kind: &str) -> String {
        let mut text = format!("  Type: {kind}\n  URL: {}\n", self.url);
        if !self.headers.is_empty() {
            text.push_str("  Headers:\n");
            for (key, value) in &self.headers {
                text.push_str(&format!("    {key}: {value}\n"));
            }
        }
        text
    }
}

#[derive(Debug)]
pub(crate) struct HttpServer(Remote);

impl HttpServer {
    pub(crate) fn new(url: String, headers: BTreeMap<String, String>) -> Self {
        Self(Remote {
            url,
            headers,
            headers_helper: None,
            oauth: OAuthClient::default(),
            credentials: None,
        })
    }
}

impl ServerTransport for HttpServer {
    fn kind(&self) -> &'static str {
        "http"
    }

    fn to_json(&self) -> Value {
        self.0.to_json(self.kind())
    }

    fn expand(self: Box<Self>, vars: &mut Expansion<'_>) -> Box<dyn ServerTransport> {
        Box::new(Self(self.0.expand(vars)))
    }

    fn summary(&self) -> String {
        format!("{} (HTTP)", self.0.url)
    }

    fn announce(&self, name: &str) -> String {
        format!("HTTP MCP server {name} with URL: {}", self.0.url)
    }

    fn details(&self) -> String {
        self.0.details(self.kind())
    }

    fn reconnectable(&self) -> bool {
        true
    }

    fn remote(&self) -> Option<&Remote> {
        Some(&self.0)
    }

    fn open<'a>(
        &'a self,
        name: &'a str,
        handler: Handler,
    ) -> BoxFuture<'a, Result<Client, Failure>> {
        Box::pin(connect::http(name, &self.0, handler))
    }
}

#[derive(Debug)]
pub(crate) struct SseServer(Remote);

impl SseServer {
    pub(crate) fn new(url: String, headers: BTreeMap<String, String>) -> Self {
        Self(Remote {
            url,
            headers,
            headers_helper: None,
            oauth: OAuthClient::default(),
            credentials: None,
        })
    }
}

impl ServerTransport for SseServer {
    fn kind(&self) -> &'static str {
        "sse"
    }

    fn to_json(&self) -> Value {
        self.0.to_json(self.kind())
    }

    fn expand(self: Box<Self>, vars: &mut Expansion<'_>) -> Box<dyn ServerTransport> {
        Box::new(Self(self.0.expand(vars)))
    }

    fn summary(&self) -> String {
        format!("{} (SSE)", self.0.url)
    }

    fn announce(&self, name: &str) -> String {
        format!("SSE MCP server {name} with URL: {}", self.0.url)
    }

    fn details(&self) -> String {
        self.0.details(self.kind())
    }

    fn reconnectable(&self) -> bool {
        true
    }

    fn remote(&self) -> Option<&Remote> {
        Some(&self.0)
    }

    fn open<'a>(
        &'a self,
        name: &'a str,
        handler: Handler,
    ) -> BoxFuture<'a, Result<Client, Failure>> {
        Box::pin(connect::sse(name, &self.0, handler))
    }
}

/// The header with which an IDE's extension recognizes who may join it.
const IDE_TOKEN_HEADER: &str = "X-Claude-Code-Ide-Authorization";

/// An IDE, over WebSocket (`ws-ide`) or SSE (`sse-ide`), with the token of its lock file.
#[derive(Debug)]
pub(crate) struct IdeServer {
    kind: &'static str,
    remote: Remote,
    name: Option<String>,
}

impl ServerTransport for IdeServer {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn to_json(&self) -> Value {
        let mut entry = self.remote.to_json(self.kind);
        if let Some(name) = &self.name {
            entry["ideName"] = json!(name);
        }
        entry
    }

    fn expand(self: Box<Self>, vars: &mut Expansion<'_>) -> Box<dyn ServerTransport> {
        let Self { kind, remote, name } = *self;
        Box::new(Self {
            kind,
            remote: remote.expand(vars),
            name,
        })
    }

    fn summary(&self) -> String {
        format!("{} ({})", self.remote.url, self.kind)
    }

    fn announce(&self, name: &str) -> String {
        format!(
            "{} MCP server {name} with URL: {}",
            self.kind, self.remote.url
        )
    }

    fn details(&self) -> String {
        let mut text = format!("  Type: {}\n  URL: {}\n", self.kind, self.remote.url);
        if let Some(name) = &self.name {
            text.push_str(&format!("  IDE: {name}\n"));
        }
        text
    }

    fn reconnectable(&self) -> bool {
        true
    }

    fn remote(&self) -> Option<&Remote> {
        None
    }

    fn open<'a>(
        &'a self,
        name: &'a str,
        handler: Handler,
    ) -> BoxFuture<'a, Result<Client, Failure>> {
        match self.kind {
            "ws-ide" => Box::pin(connect::ws(name, &self.remote, handler)),
            _ => Box::pin(connect::sse(name, &self.remote, handler)),
        }
    }
}

/// Checks one entry of `mcpServers`. An entry without `type` is a stdio server, as in Claude Code.
pub(crate) fn parse(raw: &Value) -> Result<Box<dyn ServerTransport>, String> {
    let text = |key: &str| match &raw[key] {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text.clone())),
        _ => Err(format!("\"{key}\" must be a string")),
    };
    let strings = |key: &str| match &raw[key] {
        Value::Null => Ok(BTreeMap::new()),
        Value::Object(map) => map
            .iter()
            .map(|(name, value)| match value {
                Value::String(value) => Ok((name.clone(), value.clone())),
                _ => Err(format!("\"{key}.{name}\" must be a string")),
            })
            .collect(),
        _ => Err(format!("\"{key}\" must be an object")),
    };
    let kind = text("type")?.unwrap_or_else(|| {
        let remote = raw.get("url").is_some() && raw.get("command").is_none();
        if remote { "http" } else { "stdio" }.into()
    });
    let remote = || -> Result<Remote, String> {
        Ok(Remote {
            url: text("url")?.ok_or("missing \"url\"")?,
            headers: strings("headers")?,
            headers_helper: text("headersHelper")?,
            oauth: oauth(&raw["oauth"])?,
            credentials: None,
        })
    };
    match kind.as_str() {
        "stdio" => Ok(Box::new(StdioServer {
            command: text("command")?.ok_or("missing \"command\"")?,
            args: match &raw["args"] {
                Value::Null => Vec::new(),
                Value::Array(args) => args
                    .iter()
                    .map(|arg| arg.as_str().map(String::from))
                    .collect::<Option<_>>()
                    .ok_or("\"args\" must be an array of strings")?,
                _ => return Err("\"args\" must be an array of strings".into()),
            },
            env: strings("env")?,
        })),
        "http" => remote().map(|remote| Box::new(HttpServer(remote)) as Box<dyn ServerTransport>),
        "sse" => remote().map(|remote| Box::new(SseServer(remote)) as Box<dyn ServerTransport>),
        "ws-ide" | "sse-ide" => {
            let mut remote = remote()?;
            if let Some(token) = text("authToken")? {
                remote.headers.insert(IDE_TOKEN_HEADER.into(), token);
            }
            let kind = if kind == "ws-ide" {
                "ws-ide"
            } else {
                "sse-ide"
            };
            Ok(Box::new(IdeServer {
                kind,
                remote,
                name: text("ideName")?,
            }))
        }
        // The SDK client gives the server its host when the session starts.
        "sdk" => Ok(Box::new(crate::sdk::SdkServer::new(
            text("name")?.unwrap_or_default(),
            None,
        ))),
        other => Err(format!(
            "unsupported type \"{other}\" (use stdio, http or sse)"
        )),
    }
}

/// `"oauth": {"clientId": "...", "callbackPort": 8080}` of a remote entry.
fn oauth(raw: &Value) -> Result<OAuthClient, String> {
    match raw {
        Value::Null => Ok(OAuthClient::default()),
        Value::Object(_) => Ok(OAuthClient {
            client_id: match &raw["clientId"] {
                Value::Null => None,
                Value::String(id) => Some(id.clone()),
                _ => return Err("\"oauth.clientId\" must be a string".into()),
            },
            callback_port: match &raw["callbackPort"] {
                Value::Null => None,
                port => Some(
                    port.as_u64()
                        .and_then(|port| u16::try_from(port).ok())
                        .ok_or("\"oauth.callbackPort\" must be a port number")?,
                ),
            },
        }),
        _ => Err("\"oauth\" must be an object".into()),
    }
}

/// One transport being bound to its environment: its `${VAR}` and `${VAR:-default}` expanded,
/// the variables it lacked, and the file of the credentials of its sign-in.
pub(crate) struct Expansion<'a> {
    env: &'a HashMap<String, String>,
    missing: Vec<String>,
    credentials: Option<CredentialFile>,
}

impl Expansion<'_> {
    fn text(&mut self, text: String) -> String {
        expand_text(&text, self.env, &mut self.missing)
    }
}

/// `${VAR}` and `${VAR:-default}` in the command, arguments, environment, URL and headers; a
/// remote server also learns where its credentials are kept.
pub(crate) fn expand(
    transport: Box<dyn ServerTransport>,
    env: &HashMap<String, String>,
) -> Result<Box<dyn ServerTransport>, String> {
    let mut vars = Expansion {
        env,
        missing: Vec::new(),
        credentials: CredentialFile::from_env(env),
    };
    let expanded = transport.expand(&mut vars);
    let mut missing = vars.missing;
    if missing.is_empty() {
        return Ok(expanded);
    }
    missing.sort();
    missing.dedup();
    Err(format!(
        "Missing environment variables: {}",
        missing.join(", ")
    ))
}

/// `text` with its `${VAR}` and `${VAR:-default}` read from `env`, as a server's command is: a
/// variable that is unset and has no default stays as written.
pub fn expand_vars(text: &str, env: &HashMap<String, String>) -> String {
    expand_text(text, env, &mut Vec::new())
}

/// A variable that is unset and has no default stays as written and is recorded in `missing`.
/// One that is set but empty expands to nothing, as in Claude Code: only `unset` takes the default.
fn expand_text(text: &str, env: &HashMap<String, String>, missing: &mut Vec<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        out.push_str(&rest[..start]);
        let body = &rest[start + 2..start + end];
        let (name, default) = match body.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (body, None),
        };
        match (env.get(name), default) {
            (Some(value), _) => out.push_str(value),
            (None, Some(default)) => out.push_str(default),
            (None, None) => {
                missing.push(name.to_string());
                out.push_str(&rest[start..=start + end]);
            }
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

/// FNV-1a over 64 bits: the same hash from one build to the next, unlike the standard library's.
/// Each written part ends with a zero byte, so that `ab` + `c` and `a` + `bc` differ.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn write(&mut self, part: &str) {
        for byte in part.bytes().chain([0]) {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn expansion_takes_the_value_then_the_default_and_reports_what_is_missing() {
        let vars = env(&[("TOKEN", "abc"), ("EMPTY", "")]);
        let mut missing = Vec::new();
        let mut run = |text: &str| expand_text(text, &vars, &mut missing);
        assert_eq!(run("Bearer ${TOKEN}"), "Bearer abc");
        assert_eq!(run("${HOST:-localhost}:${PORT:-80}"), "localhost:80");
        assert_eq!(run("${TOKEN:-x}-${EMPTY:-y}-"), "abc--");
        assert_eq!(
            run("${NOPE}/${NOPE2} ${unclosed"),
            "${NOPE}/${NOPE2} ${unclosed"
        );
        assert_eq!(missing, ["NOPE", "NOPE2"]);
    }

    #[test]
    fn a_server_with_a_missing_variable_is_declared_but_unusable() {
        let transport = parse(&json!({ "type": "http", "url": "${BASE}/mcp" })).unwrap();
        let error = expand(transport, &env(&[])).unwrap_err();
        assert_eq!(error, "Missing environment variables: BASE");
    }

    #[test]
    fn entries_without_a_type_are_stdio_and_bad_ones_say_why() {
        let stdio = parse(&json!({ "command": "node", "args": ["a.js"], "env": { "K": "v" } }));
        assert_eq!(
            stdio.unwrap().to_json(),
            json!({
                "type": "stdio",
                "command": "node",
                "args": ["a.js"],
                "env": { "K": "v" },
            })
        );
        assert_eq!(parse(&json!({ "url": "http://x" })).unwrap().kind(), "http");
        assert!(parse(&json!({ "type": "ws", "url": "x" })).is_err());
        assert!(parse(&json!({ "type": "ws-ide", "url": "ws://127.0.0.1:1" })).is_ok());
        assert_eq!(
            parse(&json!({ "type": "stdio" })).unwrap_err(),
            "missing \"command\""
        );
        assert!(parse(&json!({ "command": "x", "args": [1] })).is_err());
    }

    #[test]
    fn stdio_and_remote_servers_are_brought_back() {
        let reconnectable = |raw: Value| parse(&raw).unwrap().reconnectable();
        assert!(reconnectable(json!({ "command": "x" })));
        assert!(reconnectable(json!({ "type": "http", "url": "u" })));
        assert!(reconnectable(json!({ "type": "sse", "url": "u" })));
    }
}

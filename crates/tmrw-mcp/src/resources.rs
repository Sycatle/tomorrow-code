//! The resources of the servers, as Claude Code 2.1.330 offers them: `ListMcpResourcesTool`,
//! `ReadMcpResourceTool` and `ReadMcpResourceDirTool`. Names, schemas, descriptions and result texts are Claude Code's
//! (`specs/resources.json` holds the specs as it sends them).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine;
use futures::future::BoxFuture;
use rmcp::ServiceError;
use rmcp::model::{
    ClientRequest, CustomRequest, ErrorCode, ReadResourceRequestParams, Resource, ResourceContents,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_provider::ToolSpec;
use tmrw_tools::Tool;

use crate::manager::Roster;
use crate::server::Server;

const SPECS: &str = include_str!("specs/resources.json");

const NO_RESOURCES: &str =
    "No resources found. MCP servers may still provide tools even if they have no resources.";

/// The spec of `name`, as Claude Code sends it.
pub(crate) fn spec(name: &str) -> ToolSpec {
    static PARSED: OnceLock<Value> = OnceLock::new();
    let specs =
        PARSED.get_or_init(|| serde_json::from_str(SPECS).expect("specs/resources.json is JSON"));
    ToolSpec {
        defer_loading: false,
        name: name.to_owned(),
        description: specs[name]["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        input_schema: specs[name]["input_schema"].clone(),
    }
}

pub(crate) fn parse<T: DeserializeOwned>(tool: &str, input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|err| format!("Invalid input for {tool}: {err}"))
}

/// The server named `name`, or Claude Code's message naming those there are.
fn find(roster: &Roster, name: &str) -> Result<std::sync::Arc<Server>, String> {
    roster.server(name).ok_or_else(|| {
        // The `ide` slot stays out of the list until an IDE is joined.
        let names = roster
            .each()
            .filter(|server| {
                server.name() != crate::ide::SERVER || server.status() != crate::Status::Disabled
            })
            .map(|server| server.name().to_owned())
            .collect::<Vec<_>>();
        format!(
            "Server \"{name}\" not found. Available servers: {}",
            names.join(", ")
        )
    })
}

/// `ListMcpResourcesTool`: the resources of every connected server, or of one.
#[derive(Clone)]
pub struct ListMcpResources {
    roster: Roster,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListInput {
    server: Option<String>,
}

/// A resource as the model reads it: the fields of the server, then the server's name.
#[derive(Serialize)]
struct Listed<'a> {
    #[serde(flatten)]
    resource: &'a Resource,
    server: &'a str,
}

impl ListMcpResources {
    pub const NAME: &'static str = "ListMcpResourcesTool";

    pub fn new(roster: Roster) -> Self {
        Self { roster }
    }

    /// The resources of `server`; none when it is not connected, has no resources or fails to
    /// list them, as in Claude Code. The interfaces of MCP Apps are left out: they are for a
    /// host to show, not for the model.
    async fn resources(server: &Server) -> Vec<Resource> {
        if !server.offers_resources() {
            return Vec::new();
        }
        let Ok(peer) = server.peer_on_use().await else {
            return Vec::new();
        };
        let mut listed = peer.list_all_resources().await.unwrap_or_default();
        listed.retain(|resource| !is_app_interface(resource));
        listed
    }
}

/// The resources a prompt may mention, as `server:uri` with the name of each, of the servers
/// connected now: a server that starts on first use is not started for the list.
pub(crate) async fn mentionable(roster: &Roster) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for server in roster.each() {
        if !server.offers_resources() {
            continue;
        }
        let Ok(peer) = server.peer() else {
            continue;
        };
        let listed = peer.list_all_resources().await.unwrap_or_default();
        found.extend(
            listed
                .iter()
                .filter(|resource| !is_app_interface(resource))
                .map(|resource| {
                    let mention = format!("{}:{}", server.name(), resource.uri);
                    (mention, resource.name.clone())
                }),
        );
    }
    found
}

/// The resource templates of the connected servers (`resources/templates/list`), as
/// `server:uriTemplate` with the name of each, for the `@` menu to complete.
pub(crate) async fn mentionable_templates(roster: &Roster) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for server in roster.each() {
        if !server.offers_resources() {
            continue;
        }
        let Ok(peer) = server.peer() else {
            continue;
        };
        let listed = peer.list_all_resource_templates().await.unwrap_or_default();
        found.extend(listed.iter().map(|template| {
            (
                format!("{}:{}", server.name(), template.uri_template),
                template.name.clone(),
            )
        }));
    }
    found
}

/// An MCP Apps interface: a `ui://` resource, or HTML with the `mcp-app` profile.
fn is_app_interface(resource: &Resource) -> bool {
    let uri = &resource.uri;
    if uri.len() >= 5 && uri[..5].eq_ignore_ascii_case("ui://") {
        return true;
    }
    let Some(mime) = resource.mime_type.as_deref() else {
        return false;
    };
    let mut parts = mime.split(';').map(str::trim);
    let html = parts
        .next()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("text/html"));
    html && parts.any(|parameter| {
        parameter.split_once('=').is_some_and(|(key, value)| {
            key.trim().eq_ignore_ascii_case("profile")
                && value
                    .trim()
                    .trim_matches('"')
                    .eq_ignore_ascii_case("mcp-app")
        })
    })
}

impl Tool for ListMcpResources {
    fn spec(&self) -> ToolSpec {
        spec(Self::NAME)
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input: ListInput = parse(Self::NAME, input)?;
            let servers = match &input.server {
                Some(name) => vec![find(&self.roster, name)?],
                None => self.roster.each().collect(),
            };
            let lists =
                futures::future::join_all(servers.iter().map(|server| Self::resources(server)))
                    .await;
            let listed = servers
                .iter()
                .zip(&lists)
                .flat_map(|(server, list)| {
                    list.iter().map(|resource| Listed {
                        resource,
                        server: server.name(),
                    })
                })
                .collect::<Vec<_>>();
            if listed.is_empty() {
                return Ok(NO_RESOURCES.to_owned());
            }
            serde_json::to_string(&listed).map_err(|error| error.to_string())
        })
    }
}

/// `ReadMcpResourceTool`: the contents of one resource of a server. Binary contents are saved to
/// a file, which the model is given the path of.
#[derive(Clone)]
pub struct ReadMcpResource {
    roster: Roster,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadInput {
    server: String,
    uri: String,
}

#[derive(Serialize)]
struct Read {
    contents: Vec<Content>,
}

/// One content of a resource, its fields in Claude Code's order.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Content {
    uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mime_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blob_saved_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

impl ReadMcpResource {
    pub const NAME: &'static str = "ReadMcpResourceTool";

    pub fn new(roster: Roster) -> Self {
        Self { roster }
    }

    pub(crate) async fn read_uri(&self, server: &str, uri: &str) -> Result<String, String> {
        self.read(ReadInput {
            server: server.to_owned(),
            uri: uri.to_owned(),
        })
        .await
    }

    async fn read(&self, input: ReadInput) -> Result<String, String> {
        let server = find(&self.roster, &input.server)?;
        let name = server.name();
        let peer = server
            .peer_on_use()
            .await
            .map_err(|_| format!("Server \"{name}\" is not connected"))?;
        if !server.offers_resources() {
            return Err(format!("Server \"{name}\" does not support resources"));
        }
        let uri = input.uri;
        let read = match peer
            .read_resource(ReadResourceRequestParams::new(uri.clone()))
            .await
        {
            Ok(read) => read,
            Err(ServiceError::McpError(error)) if error.code == ErrorCode::METHOD_NOT_FOUND => {
                return Ok(format!(
                    "Server \"{name}\" advertises resource support but does not implement \
                     resource reads."
                ));
            }
            Err(ServiceError::McpError(error)) if error.code == ErrorCode::RESOURCE_NOT_FOUND => {
                return Ok(format!(
                    "Resource not found: {uri} \u{2014} it may have been deleted or the URI is \
                     stale. Re-run {} to refresh.",
                    ListMcpResources::NAME
                ));
            }
            Err(ServiceError::McpError(error)) => {
                return Err(format!("MCP error {}: {}", error.code.0, error.message));
            }
            Err(error) => return Err(error.to_string()),
        };
        let mut contents = Vec::with_capacity(read.contents.len());
        for (index, content) in read.contents.into_iter().enumerate() {
            contents.extend(Content::of(content, name, index).await);
        }
        serde_json::to_string(&Read { contents }).map_err(|error| error.to_string())
    }
}

impl Content {
    /// `None` for a kind of content this version of rmcp does not read.
    async fn of(content: ResourceContents, server: &str, index: usize) -> Option<Self> {
        let content = match content {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => Self {
                uri,
                mime_type,
                blob_saved_to: None,
                text: Some(text),
            },
            ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                ..
            } => {
                let saved = match base64::engine::general_purpose::STANDARD.decode(blob.trim()) {
                    Ok(bytes) => save(&bytes, mime_type.as_deref(), index)
                        .await
                        .map(|path| (path, bytes.len()))
                        .map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                match saved {
                    Ok((path, size)) => {
                        let text = format!(
                            "[Resource from {server} at {uri}] Binary content ({}, {}) saved to \
                             {}",
                            mime_type.as_deref().unwrap_or("unknown type"),
                            size_text(size),
                            path.display()
                        );
                        Self {
                            uri,
                            mime_type,
                            blob_saved_to: Some(path.display().to_string()),
                            text: Some(text),
                        }
                    }
                    Err(error) => Self {
                        uri,
                        mime_type,
                        blob_saved_to: None,
                        text: Some(format!(
                            "Binary content could not be saved to disk: {error}"
                        )),
                    },
                }
            }
            _ => return None,
        };
        Some(content)
    }
}

impl Tool for ReadMcpResource {
    fn spec(&self) -> ToolSpec {
        spec(Self::NAME)
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move { self.read(parse(Self::NAME, input)?).await })
    }
}

/// `ReadMcpResourceDirTool`: the direct children of a directory resource, read with
/// `resources/directory/read` from a server that declares directory listing.
#[derive(Clone)]
pub struct ReadMcpResourceDir {
    roster: Roster,
}

/// Claude Code's MIME type of a subdirectory.
const DIRECTORY: &str = "inode/directory";

/// The pages Claude Code reads at most.
const PAGES: usize = 20;

/// One child of a directory, as the model reads it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    uri: String,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mime_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    #[serde(default)]
    resources: Vec<Entry>,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
struct Listing<'a> {
    resources: &'a [Entry],
}

impl ReadMcpResourceDir {
    pub const NAME: &'static str = "ReadMcpResourceDirTool";

    pub fn new(roster: Roster) -> Self {
        Self { roster }
    }

    async fn list(&self, input: ReadInput) -> Result<String, String> {
        let server = find(&self.roster, &input.server)?;
        let name = server.name();
        if server.not_connected_yet() {
            return Ok(format!(
                "Server \"{name}\" is not connected yet, so this tool cannot tell if it supports \
                 directory listing. First call {} with \"server\" set to \"{name}\". Then call \
                 this tool again.",
                ListMcpResources::NAME
            ));
        }
        let peer = server.peer()?;
        if !server.offers_directory_read() {
            return Ok(format!(
                "Server \"{name}\" does not support directory listing."
            ));
        }
        let uri = input.uri;
        let mut entries = Vec::new();
        let mut cursor: Option<String> = None;
        for page in 0..PAGES {
            let mut params = serde_json::json!({ "uri": uri });
            if let Some(cursor) = &cursor {
                params["cursor"] = Value::String(cursor.clone());
            }
            let request = ClientRequest::CustomRequest(CustomRequest::new(
                "resources/directory/read",
                Some(params),
            ));
            let answer = match peer.send_request(request).await {
                Ok(answer) => answer,
                Err(ServiceError::McpError(error)) if error.code == ErrorCode::INVALID_PARAMS => {
                    if page == 0 {
                        return Ok(format!(
                            "Not a directory resource: {uri}. If it is a file resource, use {} \
                             instead.",
                            ReadMcpResource::NAME
                        ));
                    }
                    break;
                }
                Err(ServiceError::McpError(error)) => {
                    return Err(format!("MCP error {}: {}", error.code.0, error.message));
                }
                Err(error) => return Err(error.to_string()),
            };
            let page: Page = serde_json::to_value(answer)
                .and_then(serde_json::from_value)
                .map_err(|error| format!("Invalid resources/directory/read result: {error}"))?;
            entries.extend(page.resources);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        let json = serde_json::to_string(&Listing {
            resources: &entries,
        })
        .map_err(|error| error.to_string())?;
        if entries.is_empty() {
            return Ok(format!("Directory is empty.\n{json}"));
        }
        let names = entries
            .iter()
            .map(|entry| {
                let slash = if entry.mime_type.as_deref() == Some(DIRECTORY) {
                    "/"
                } else {
                    ""
                };
                format!("{}{slash}", entry.name)
            })
            .collect::<Vec<_>>()
            .join("\n");
        let count = entries.len();
        let noun = if count == 1 { "entry" } else { "entries" };
        Ok(format!(
            "Directory listing ({count} {noun}):\n{names}\n{json}"
        ))
    }
}

impl Tool for ReadMcpResourceDir {
    fn spec(&self) -> ToolSpec {
        spec(Self::NAME)
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move { self.list(parse(Self::NAME, input)?).await })
    }
}

/// Writes a binary content where the session keeps the files it hands to the model, named as
/// Claude Code names them, with the extension of its MIME type.
async fn save(bytes: &[u8], mime_type: Option<&str>, index: usize) -> std::io::Result<PathBuf> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let path = tmrw_tools::scratch_dir().join(format!(
        "mcp-resource-{millis}-{index}-{}.{}",
        COUNTER.fetch_add(1, Ordering::Relaxed) + 1,
        extension(mime_type)
    ));
    tokio::fs::write(&path, bytes).await?;
    Ok(path)
}

/// Claude Code's extension for a MIME type, `bin` for the others.
fn extension(mime_type: Option<&str>) -> &'static str {
    let Some(mime) = mime_type else {
        return "bin";
    };
    let essence = mime.split(';').next().unwrap_or_default().trim();
    match essence.to_ascii_lowercase().as_str() {
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/csv" => "csv",
        "text/plain" => "txt",
        "text/html" => "html",
        "text/markdown" => "md",
        "application/zip" => "zip",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "audio/ogg" => "ogg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "text/css" => "css",
        "text/javascript" | "application/javascript" => "js",
        "application/xml" | "text/xml" => "xml",
        "application/manifest+json" => "webmanifest",
        "font/woff2" | "application/font-woff2" => "woff2",
        "font/woff" | "application/font-woff" => "woff",
        "font/ttf" => "ttf",
        "font/otf" => "otf",
        "application/wasm" => "wasm",
        _ => "bin",
    }
}

/// A size as Claude Code writes it: `512 bytes`, `1.5KB`, `2MB`.
fn size_text(bytes: usize) -> String {
    let kb = bytes as f64 / 1024.0;
    if kb < 1.0 {
        return format!("{bytes} bytes");
    }
    let short = |value: f64, unit: &str| {
        let text = format!("{value:.1}");
        format!("{}{unit}", text.strip_suffix(".0").unwrap_or(&text))
    };
    let mb = kb / 1024.0;
    if kb < 1024.0 {
        short(kb, "KB")
    } else if mb < 1024.0 {
        short(mb, "MB")
    } else {
        short(mb / 1024.0, "GB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_extensions_are_claude_codes() {
        assert_eq!(size_text(512), "512 bytes");
        assert_eq!(size_text(1024), "1KB");
        assert_eq!(size_text(1536), "1.5KB");
        assert_eq!(size_text(3 * 1024 * 1024), "3MB");
        assert_eq!(extension(Some("image/PNG; charset=x")), "png");
        assert_eq!(extension(Some("application/x-unknown")), "bin");
        assert_eq!(extension(None), "bin");
    }

    #[test]
    fn the_interfaces_of_mcp_apps_are_recognized() {
        let resource = |uri: &str, mime: Option<&str>| {
            let mut resource = Resource::new(uri, "x");
            resource.mime_type = mime.map(str::to_owned);
            resource
        };
        assert!(is_app_interface(&resource("UI://widget", None)));
        assert!(is_app_interface(&resource(
            "https://a/b",
            Some("text/html; profile=\"mcp-app\"")
        )));
        assert!(!is_app_interface(&resource(
            "https://a/b",
            Some("text/html")
        )));
        assert!(!is_app_interface(&resource("file:///a", None)));
    }
}

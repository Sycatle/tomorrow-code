//! `Artifact`, as in Claude Code 2.1.330 within the retained scope (decision « artifact-perimetre »):
//! publish a page of the project (HTML or Markdown), read it back, list, delete, open, list its
//! versions. The shelf ([`ArtifactShelf`]) keeps the versions; tmrw-web serves the latest at
//! `/a/<id>` behind the token of the client. Comments, the shared database and the capabilities
//! belong to the hosted service and are not offered.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::{Tool, parse_input};

/// The size past which a page is refused, as the hosted service does.
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// One version of a published page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub id: String,
    pub version: u64,
    pub title: String,
    /// `html` or `md`.
    pub kind: String,
    pub body: String,
    pub at_ms: i64,
}

/// Where the versions of the pages are kept, which the host knows and the tool does not.
pub trait ArtifactShelf: Send + Sync {
    /// Publishes a new version of `id`, a new artifact when `None`; its id and version.
    fn publish(
        &self,
        id: Option<&str>,
        title: &str,
        kind: &str,
        body: &str,
    ) -> Result<(String, u64), String>;
    /// A version of a page, the latest when `None`; `None` when there is none.
    fn page(&self, id: &str, version: Option<u64>) -> Result<Option<Page>, String>;
    /// The latest version of each published page, the newest first.
    fn pages(&self) -> Result<Vec<Page>, String>;
    /// Every version of a page, the oldest first.
    fn versions(&self, id: &str) -> Result<Vec<Page>, String>;
    /// Withdraws a page; `false` when it was not there.
    fn delete(&self, id: &str) -> Result<bool, String>;
    /// Where the page opens, a path of the web client.
    fn link(&self, id: &str) -> String {
        format!("/a/{id}")
    }
}

const DESCRIPTION: &str = "Publishes an HTML or Markdown file of the project as a page served \
by the web client of this machine, private to the paired devices. Actions: `publish` (the \
default; give `file_path`, and `url` of an artifact to add a version to it), `read` (the \
content of `url`, a given `version` or the latest), `list` (the published artifacts), \
`versions` (every version of `url`), `open` (shows the page at `url` to the person), `delete` \
(withdraws `url` for good). Publish a page when it is clearer than terminal text or when the \
person will use it rather than only read it.";

pub struct Artifact {
    shelf: Arc<dyn ArtifactShelf>,
    cwd: PathBuf,
}

impl Artifact {
    pub fn new(shelf: Arc<dyn ArtifactShelf>, cwd: PathBuf) -> Self {
        Self { shelf, cwd }
    }
}

#[derive(Deserialize)]
struct Input {
    #[serde(default)]
    action: Action,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    version: Option<u64>,
    /// Accepted for the schema of Claude Code; a page here has no card.
    #[serde(default)]
    #[allow(dead_code)]
    description: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    icon: Option<String>,
}

#[derive(Deserialize, Default, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Action {
    #[default]
    Publish,
    Read,
    List,
    Versions,
    Open,
    Delete,
}

impl Tool for Artifact {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: true,
            name: "Artifact".into(),
            description: DESCRIPTION.into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "action": {
                        "description": "One of 'publish', 'list', 'read', 'versions', 'open', \
                            'delete'. Omitting it means 'publish'.",
                        "type": "string",
                        "enum": ["publish", "list", "read", "versions", "open", "delete"]
                    },
                    "file_path": {
                        "description": "publish: the local page, .html or .md.",
                        "type": "string"
                    },
                    "url": {
                        "description": "The artifact's link (/a/{id}) or its id. On a publish, \
                            the artifact to update in place.",
                        "type": "string"
                    },
                    "title": {
                        "description": "publish: the title, else the <title> of the page or the \
                            name of the file.",
                        "type": "string"
                    },
                    "version": {
                        "description": "read: the version, the latest when omitted.",
                        "type": "integer",
                        "minimum": 1
                    },
                    "description": {"description": "publish: one sentence.", "type": "string"},
                    "icon": {"description": "publish: one short word.", "type": "string"}
                },
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Artifact", input)?;
            match input.action {
                Action::Publish => self.publish(&input).await,
                Action::List => self.list(),
                Action::Read => {
                    let page = self.page(&input)?;
                    Ok(page.body)
                }
                Action::Versions => {
                    let id = Self::id(&input)?;
                    let versions = self.shelf.versions(&id)?;
                    if versions.is_empty() {
                        return Err(format!("No artifact {id}."));
                    }
                    Ok(versions
                        .iter()
                        .map(Self::row)
                        .collect::<Vec<_>>()
                        .join("\n"))
                }
                Action::Open => {
                    let page = self.page(&input)?;
                    Ok(format!(
                        "{} is open in the web client at {}.",
                        page.title,
                        self.shelf.link(&page.id)
                    ))
                }
                Action::Delete => {
                    let id = Self::id(&input)?;
                    if self.shelf.delete(&id)? {
                        Ok(format!("Artifact {id} deleted."))
                    } else {
                        Err(format!("No artifact {id}."))
                    }
                }
            }
        })
    }
}

impl Artifact {
    async fn publish(&self, input: &Input) -> Result<String, String> {
        let path = input
            .file_path
            .as_deref()
            .ok_or("publish needs a file_path.")?;
        let full = self.cwd.join(path);
        let kind = match full.extension().and_then(|ext| ext.to_str()) {
            Some("html" | "htm") => "html",
            Some("md" | "markdown") => "md",
            _ => return Err(format!("{path} is neither .html nor .md.")),
        };
        let size = tokio::fs::metadata(&full)
            .await
            .map_err(|error| format!("{path}: {error}"))?
            .len();
        if size > MAX_BYTES {
            return Err(format!("{path} is over 16 MB."));
        }
        let body = tokio::fs::read_to_string(&full)
            .await
            .map_err(|error| format!("{path}: {error}"))?;
        let title = input
            .title
            .clone()
            .or_else(|| (kind == "html").then(|| html_title(&body)).flatten())
            .unwrap_or_else(|| stem(&full));
        let known = input.url.as_deref().map(Self::id_of);
        if let Some(id) = &known
            && self.shelf.page(id, None)?.is_none()
        {
            return Err(format!("No artifact {id} to update."));
        }
        let (id, version) = self.shelf.publish(known.as_deref(), &title, kind, &body)?;
        Ok(format!(
            "Published {title} (version {version}) at {}.",
            self.shelf.link(&id)
        ))
    }

    fn list(&self) -> Result<String, String> {
        let pages = self.shelf.pages()?;
        if pages.is_empty() {
            return Ok("No artifact published.".into());
        }
        Ok(pages.iter().map(Self::row).collect::<Vec<_>>().join("\n"))
    }

    fn page(&self, input: &Input) -> Result<Page, String> {
        let id = Self::id(input)?;
        self.shelf
            .page(&id, input.version)?
            .ok_or_else(|| format!("No artifact {id}."))
    }

    fn row(page: &Page) -> String {
        format!(
            "{} v{} {} ({}, {})",
            page.id, page.version, page.title, page.kind, page.at_ms
        )
    }

    fn id(input: &Input) -> Result<String, String> {
        input
            .url
            .as_deref()
            .map(Self::id_of)
            .ok_or_else(|| "This action needs the url of an artifact.".into())
    }

    /// The id of a link or of an id: what follows the last `/`, without query or fragment.
    fn id_of(url: &str) -> String {
        let url = url.split(['?', '#']).next().unwrap_or(url);
        url.trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(url)
            .to_owned()
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map_or_else(
        || "Untitled".into(),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

/// The text of the first `<title>` of a page.
fn html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open = start + lower[start..].find('>')? + 1;
    let end = open + lower[open..].find("</title>")?;
    let title = html[open..end].trim();
    (!title.is_empty()).then(|| title.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_comes_from_a_link_or_an_id() {
        assert_eq!(Artifact::id_of("/a/abc123"), "abc123");
        assert_eq!(Artifact::id_of("https://box.ts.net/a/abc123?t=1"), "abc123");
        assert_eq!(Artifact::id_of("abc123"), "abc123");
    }

    #[test]
    fn the_title_is_the_one_of_the_page() {
        assert_eq!(
            html_title("<html><TITLE> Plan </title>").as_deref(),
            Some("Plan")
        );
        assert_eq!(html_title("<p>no title</p>"), None);
    }
}

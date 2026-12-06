//! The files a prompt mentions with `@`: `@src/main.rs`, or `@"a file.rs"` for a name with spaces.
//! A mentioned file travels with the prompt, its content when it is text of a reasonable size and
//! a reference otherwise, so that the model need not spend a turn to read it. `@server:uri` names
//! a resource of an MCP server, which travels the same way.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::mcp::McpServers;
use crate::permission::PermissionControl;

/// The largest file whose content is attached.
const MAX_INLINE: u64 = 100 * 1024;
/// How many files one prompt attaches.
const MAX_FILES: usize = 20;

/// What `@` followed by `path` looks like in the input.
pub(crate) fn token(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// The paths `text` mentions, each once, in order. An `@` counts at the start of a word only, so
/// an address (`me@host`) is not a mention. What follows is up to the next space, or between
/// quotes.
pub(crate) fn mentioned(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut previous_is_space = true;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch == '@' && previous_is_space {
            let rest = &text[at + 1..];
            let (path, length) = match rest.strip_prefix('"') {
                Some(quoted) => match quoted.split_once('"') {
                    Some((path, _)) if !path.contains('\n') => (path, path.len() + 2),
                    _ => ("", 0),
                },
                None => {
                    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                    (&rest[..end], end)
                }
            };
            if !path.is_empty() && !found.iter().any(|known| known == path) {
                found.push(path.to_owned());
            }
            // Skip what was read, so that an `@` inside a path is not a second mention.
            for _ in 0..rest[..length].chars().count() {
                chars.next();
            }
        }
        previous_is_space = ch.is_whitespace();
    }
    found
}

/// A prompt whose mentioned files are still to be read. Reading goes through the disk, so it
/// leaves the thread of the screen: the loop hands the job to a blocking thread.
#[derive(Debug)]
pub(crate) struct Job {
    root: PathBuf,
    text: String,
    control: Option<Arc<dyn PermissionControl>>,
    mcp: Option<Arc<dyn McpServers>>,
}

impl Job {
    /// `text` as typed, whose mentions name files under `root`; `control` tells which of them the
    /// permissions let travel with the prompt.
    pub(crate) fn new(
        root: PathBuf,
        text: String,
        control: Option<Arc<dyn PermissionControl>>,
    ) -> Self {
        Self {
            root,
            text,
            control,
            mcp: None,
        }
    }

    /// Reads the `@server:uri` mentions from `mcp`. Then [`Self::run`] needs a Tokio runtime.
    pub(crate) fn with_mcp(mut self, mcp: Option<Arc<dyn McpServers>>) -> Self {
        self.mcp = mcp;
        self
    }

    /// The prompt as typed, for when the reading fails.
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    /// The prompt, followed by the files it mentions.
    pub(crate) fn run(self) -> String {
        let allowed = |path: &Path| {
            self.control
                .as_ref()
                .is_none_or(|control| control.may_attach(path))
        };
        let resource = |mention: &str| {
            let (server, uri) = mention.split_once(':')?;
            let read = self.mcp.as_ref()?.read_resource(server.into(), uri.into());
            tokio::runtime::Handle::current().block_on(read)
        };
        match attachments(&self.root, &self.text, &allowed, &resource) {
            Some(files) => format!("{}\n\n{files}", self.text),
            None => self.text,
        }
    }
}

/// The block that goes after the prompt: the files it mentions that exist under `root` and that
/// `allowed` lets travel, and the MCP resources that `resource` reads. `None` when it mentions
/// none. A mention that is neither (`@alice`), or that leads out of `root` through a symbolic link,
/// or that the permissions refuse, is left alone.
pub(crate) fn attachments(
    root: &Path,
    text: &str,
    allowed: &dyn Fn(&Path) -> bool,
    resource: &dyn Fn(&str) -> Option<Result<String, String>>,
) -> Option<String> {
    let mut parts = Vec::new();
    for mention in mentioned(text) {
        let found = find(root, &mention, allowed).or_else(|| {
            let read = resource(&mention)?;
            let (server, uri) = mention.split_once(':')?;
            Some(Found::resource(server, uri, read))
        });
        let Some(found) = found else {
            continue;
        };
        if parts.len() == MAX_FILES {
            parts.push(format!(
                "(more than {MAX_FILES} files are mentioned: the others are not attached)"
            ));
            break;
        }
        parts.push(found.render());
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "[tmrw] The user mentioned files with @:\n{}",
        parts.join("\n")
    ))
}

/// A mentioned file or MCP resource, read.
struct Found {
    path: String,
    body: Body,
    /// The server of a resource; `path` is then its URI.
    server: Option<String>,
}

enum Body {
    Text(String),
    /// Not attached, and why.
    Reference(String),
}

impl Found {
    fn file(path: String, body: Body) -> Self {
        Self {
            path,
            body,
            server: None,
        }
    }

    fn resource(server: &str, uri: &str, read: Result<String, String>) -> Self {
        Self {
            path: uri.to_owned(),
            body: match read {
                Ok(text) => Body::Text(text),
                Err(why) => Body::Reference(why),
            },
            server: Some(server.to_owned()),
        }
    }

    fn render(&self) -> String {
        if let Some(server) = &self.server {
            let open = format!("<mcp-resource server=\"{server}\" uri=\"{}\"", self.path);
            return match &self.body {
                Body::Text(text) => format!("{open}>\n{text}\n</mcp-resource>"),
                Body::Reference(why) => format!("{open} attached=\"no\">{why}</mcp-resource>"),
            };
        }
        match &self.body {
            Body::Text(text) => format!(
                "<file path=\"{}\">\n{}{}</file>",
                self.path,
                text,
                if text.ends_with('\n') { "" } else { "\n" }
            ),
            Body::Reference(why) => {
                format!("<file path=\"{}\" attached=\"no\">{why}</file>", self.path)
            }
        }
    }
}

/// `mention` as a file or a directory under `root`. A trailing punctuation mark of the sentence is
/// not part of the name when the name with it does not exist.
fn find(root: &Path, mention: &str, allowed: &dyn Fn(&Path) -> bool) -> Option<Found> {
    let trimmed = mention.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
    [mention, trimmed]
        .into_iter()
        .filter(|candidate| !candidate.is_empty())
        .find_map(|candidate| read(root, candidate, allowed))
}

fn read(root: &Path, path: &str, allowed: &dyn Fn(&Path) -> bool) -> Option<Found> {
    let relative = Path::new(path);
    // A mention names a file of the project: never above it, never absolute.
    let inside = relative
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !inside {
        return None;
    }
    let named = root.join(relative);
    // Where the name really leads: a link out of the project is no file of the project. The
    // permissions see the path as named and as resolved, so that neither a deny rule on the name
    // nor a protected file behind a link (`.env`) is bypassed.
    let full = named.canonicalize().ok()?;
    if !full.starts_with(root.canonicalize().ok()?) || !allowed(&named) || !allowed(&full) {
        return None;
    }
    let metadata = fs::metadata(&full).ok()?;
    let path = path.to_owned();
    if metadata.is_dir() {
        return Some(Found::file(
            path,
            Body::Reference("a directory: list it with a tool if needed".into()),
        ));
    }
    if !metadata.is_file() {
        return None;
    }
    if metadata.len() > MAX_INLINE {
        return Some(Found::file(
            path,
            Body::Reference(format!(
                "{} KiB, too large to attach: read what you need with the Read tool",
                metadata.len() / 1024
            )),
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(&full)
        .and_then(|file| file.take(MAX_INLINE).read_to_end(&mut bytes))
        .ok()?;
    let body = match String::from_utf8(bytes) {
        Ok(text) => Body::Text(text),
        Err(_) => Body::Reference("binary, not attached".into()),
    };
    Some(Found::file(path, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn everything(_: &Path) -> bool {
        true
    }

    fn no_resource(_: &str) -> Option<Result<String, String>> {
        None
    }

    #[test]
    fn a_mention_starts_a_word_and_runs_to_the_next_space_or_the_closing_quote() {
        assert_eq!(
            mentioned("look at @src/main.rs and @\"my file.md\", then @src/main.rs"),
            ["src/main.rs", "my file.md"]
        );
        assert_eq!(mentioned("mail me@host.com or @a/b.rs"), ["a/b.rs"]);
        assert_eq!(mentioned("@one\n@two"), ["one", "two"]);
        assert_eq!(mentioned("a lone @ and @\"unclosed"), Vec::<String>::new());
        assert_eq!(mentioned("é @ü.rs"), ["ü.rs"]);
    }

    #[test]
    fn the_token_quotes_a_name_with_spaces() {
        assert_eq!(token("a/b.rs"), "@a/b.rs");
        assert_eq!(token("my file.md"), "@\"my file.md\"");
        assert_eq!(mentioned(&token("my file.md")), ["my file.md"]);
    }

    #[test]
    fn a_text_file_is_attached_whole() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.rs"), "fn a() {}\n").unwrap();

        let block =
            attachments(dir.path(), "explain @src/a.rs.", &everything, &no_resource).unwrap();

        assert!(
            block.contains("<file path=\"src/a.rs\">\nfn a() {}\n</file>"),
            "{block}"
        );
    }

    #[test]
    fn big_binary_and_foreign_files_are_referenced_or_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big.txt"), vec![b'x'; 200 * 1024]).unwrap();
        fs::write(dir.path().join("blob.bin"), [0xff, 0xfe, 0x00]).unwrap();
        fs::create_dir(dir.path().join("dir")).unwrap();

        let block = attachments(
            dir.path(),
            "@big.txt @blob.bin @dir @alice @../x @/etc/passwd",
            &everything,
            &no_resource,
        )
        .unwrap();

        assert!(
            block.contains("big.txt\" attached=\"no\">200 KiB"),
            "{block}"
        );
        assert!(
            block.contains("blob.bin\" attached=\"no\">binary"),
            "{block}"
        );
        assert!(
            block.contains("dir\" attached=\"no\">a directory"),
            "{block}"
        );
        assert!(!block.contains("alice") && !block.contains("passwd") && !block.contains("../x"));
        assert_eq!(
            attachments(dir.path(), "no mention, @alice", &everything, &no_resource),
            None
        );
    }

    #[test]
    fn a_link_out_of_the_project_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(dir.path().join("secret.txt"), "private").unwrap();
        fs::write(project.join("src/a.rs"), "inside").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret.txt"), project.join("link.txt"))
            .unwrap();
        std::os::unix::fs::symlink(dir.path(), project.join("up")).unwrap();
        std::os::unix::fs::symlink("src/a.rs", project.join("alias.rs")).unwrap();

        let block = attachments(
            &project,
            "@link.txt @up/secret.txt @alias.rs",
            &everything,
            &no_resource,
        );
        let block = block.unwrap();

        assert!(!block.contains("private"), "{block}");
        assert!(
            block.contains("inside"),
            "a link inside the project is fine: {block}"
        );
        assert_eq!(
            attachments(
                &project,
                "@link.txt @up/secret.txt",
                &everything,
                &no_resource
            ),
            None
        );
    }

    #[test]
    fn what_the_permissions_refuse_is_not_attached_whatever_the_name_or_the_link() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "TOKEN=1").unwrap();
        fs::write(dir.path().join("notes.md"), "notes").unwrap();
        std::os::unix::fs::symlink(".env", dir.path().join("innocent.txt")).unwrap();
        let not_env = |path: &Path| !path.ends_with(".env");

        let block = attachments(
            dir.path(),
            "@.env @innocent.txt @notes.md",
            &not_env,
            &no_resource,
        )
        .unwrap();

        assert!(!block.contains("TOKEN"), "{block}");
        assert!(block.contains("notes"), "{block}");
    }

    #[test]
    fn a_job_reads_with_what_the_host_lets_through() {
        struct Refuses;
        impl PermissionControl for Refuses {
            fn remember(&self, _: &str, _: tmrw_core::RuleScope) -> Result<(), String> {
                Ok(())
            }
            fn cycle_mode(&self) -> crate::Cycle {
                crate::Cycle::To(String::new())
            }
            fn mode(&self) -> String {
                String::new()
            }
            fn may_attach(&self, path: &Path) -> bool {
                !path.ends_with("private.txt")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("private.txt"), "hidden").unwrap();
        fs::write(dir.path().join("open.txt"), "visible").unwrap();
        let job = |control: Option<Arc<dyn PermissionControl>>| {
            Job::new(
                dir.path().to_path_buf(),
                "see @private.txt @open.txt".into(),
                control,
            )
        };

        let guarded = job(Some(Arc::new(Refuses))).run();
        assert!(
            guarded.starts_with("see @private.txt @open.txt\n\n"),
            "{guarded}"
        );
        assert!(
            guarded.contains("visible") && !guarded.contains("hidden"),
            "{guarded}"
        );
        assert!(job(None).run().contains("hidden"));
        assert_eq!(job(None).text(), "see @private.txt @open.txt");
    }

    #[test]
    fn a_server_and_uri_mention_attaches_the_resource_or_why_it_is_not() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.rs"), "fn a() {}").unwrap();
        let resource = |mention: &str| match mention.split_once(':')? {
            ("docs", "fake://notes") => Some(Ok("the notes".to_string())),
            ("docs", uri) => Some(Err(format!("Resource not found: {uri}"))),
            _ => None,
        };
        let block = attachments(
            dir.path(),
            "@docs:fake://notes @docs:fake://gone @a.rs @other:x",
            &everything,
            &resource,
        )
        .unwrap();
        assert!(
            block.contains(
                "<mcp-resource server=\"docs\" uri=\"fake://notes\">\nthe notes\n</mcp-resource>"
            ),
            "{block}"
        );
        assert!(
            block.contains(
                "<mcp-resource server=\"docs\" uri=\"fake://gone\" attached=\"no\">Resource \
                 not found: fake://gone</mcp-resource>"
            ),
            "{block}"
        );
        assert!(block.contains("<file path=\"a.rs\">"), "{block}");
        assert!(!block.contains("other"), "{block}");
    }

    #[test]
    fn a_prompt_attaches_a_bounded_number_of_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut prompt = String::new();
        for n in 0..(MAX_FILES + 5) {
            fs::write(dir.path().join(format!("f{n}")), "x").unwrap();
            prompt.push_str(&format!("@f{n} "));
        }

        let block = attachments(dir.path(), &prompt, &everything, &no_resource).unwrap();

        assert_eq!(block.matches("<file path").count(), MAX_FILES);
        assert!(block.contains("more than 20 files"));
    }
}

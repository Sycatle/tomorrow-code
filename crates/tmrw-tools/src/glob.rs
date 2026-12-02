use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use futures::future::BoxFuture;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::file_tree::FileTree;
use crate::walk::resolve;
use crate::{Tool, parse_input};

const MAX_RESULTS: usize = 100;

const DESCRIPTION: &str = "- Fast file pattern matching tool that works with any codebase size
- Supports glob patterns like \"**/*.js\" or \"src/**/*.ts\"
- Returns matching file paths sorted by modification time
- Use this tool when you need to find files by name patterns
- When you are doing an open ended search that may require multiple rounds of globbing and \
grepping, use the Task tool instead (if available)";

/// Claude Code's `Glob`: every file whose path under the search folder matches the pattern,
/// oldest first, the first 100 shown. Clones share the folders the session's globs went through,
/// so that a glob after the first reads again only the folders that changed.
#[derive(Clone)]
pub struct Glob {
    cwd: PathBuf,
    options: Options,
    index: Arc<Mutex<Index>>,
}

/// Claude Code's switches of the tool, both on unless set to a false value.
#[derive(Clone, Copy)]
struct Options {
    /// `CLAUDE_CODE_GLOB_HIDDEN`: dotfiles and dot-folders are searched.
    hidden: bool,
    /// `CLAUDE_CODE_GLOB_NO_IGNORE`: `.gitignore` and the other ignore files are not read.
    no_ignore: bool,
}

/// The folders the globs went through, and the buffers a glob fills, kept for the next one.
#[derive(Default)]
struct Index {
    tree: FileTree,
    found: Found,
}

/// The files a glob found: their paths as shown, end to end, and for each its modification time
/// and its place among them.
#[derive(Default)]
struct Found {
    paths: String,
    files: Vec<(Option<SystemTime>, u32, u32)>,
}

impl Found {
    fn clear(&mut self) {
        self.paths.clear();
        self.files.clear();
    }

    fn push(&mut self, shown: &str, modified: Option<SystemTime>) {
        let from = self.paths.len() as u32;
        self.paths.push_str(shown);
        self.files.push((modified, from, self.paths.len() as u32));
    }

    fn path(&self, index: usize) -> &str {
        let (_, from, to) = self.files[index];
        &self.paths[from as usize..to as usize]
    }

    /// Oldest first, as ripgrep's `--sort=modified`; the path settles a tie.
    fn sort(&mut self) {
        let Self { paths, files } = self;
        let text =
            |&(_, from, to): &(Option<SystemTime>, u32, u32)| &paths[from as usize..to as usize];
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| text(a).cmp(text(b))));
    }

    /// Claude Code's result: the first 100 paths, and a note when there are more.
    fn render(&self) -> String {
        if self.files.is_empty() {
            return "No files found".into();
        }
        let shown = self.files.len().min(MAX_RESULTS);
        let mut out = String::with_capacity(
            (0..shown)
                .map(|index| self.path(index).len() + 1)
                .sum::<usize>()
                + 120,
        );
        for index in 0..shown {
            if index > 0 {
                out.push('\n');
            }
            out.push_str(self.path(index));
        }
        if self.files.len() > MAX_RESULTS {
            out.push_str(
                "\n(Showing the first 100 files; there are more than 100 matches. Narrow the \
                 pattern or path to see the rest.)",
            );
        }
        out
    }
}

impl Glob {
    /// Searches from `cwd`, dotfiles included and ignore files not read, as Claude Code does by
    /// default.
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            options: Options {
                hidden: true,
                no_ignore: true,
            },
            index: Arc::default(),
        }
    }

    /// [`Self::new`], with `CLAUDE_CODE_GLOB_HIDDEN` and `CLAUDE_CODE_GLOB_NO_IGNORE` read from
    /// `vars`.
    pub fn from_vars(cwd: PathBuf, vars: &HashMap<String, String>) -> Self {
        let on = |key: &str| {
            !vars.get(key).is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "no" | "off"
                )
            })
        };
        Self {
            options: Options {
                hidden: on("CLAUDE_CODE_GLOB_HIDDEN"),
                no_ignore: on("CLAUDE_CODE_GLOB_NO_IGNORE"),
            },
            ..Self::new(cwd)
        }
    }

    fn find(&self, input: Input) -> Result<String, String> {
        let cwd = std::path::absolute(&self.cwd)
            .map_err(|err| format!("Cannot resolve the search path: {err}"))?;
        let given = input.path.clone().unwrap_or_default();
        let root = std::path::absolute(resolve(&cwd, input.path))
            .map_err(|err| format!("Cannot resolve the search path: {err}"))?;
        match std::fs::metadata(&root) {
            Err(_) => {
                return Err(format!(
                    "Directory does not exist: {given}. Note: your current working directory is \
                     {}.",
                    cwd.display()
                ));
            }
            Ok(meta) if !meta.is_dir() => return Err(format!("Path is not a directory: {given}")),
            Ok(_) => {}
        }
        let pattern = Pattern::new(&input.pattern)?;

        let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        let Index { tree, found } = &mut *index;
        found.clear();
        let mut take = |path: &Path| {
            let matches = path
                .strip_prefix(&root)
                .is_ok_and(|relative| pattern.matcher.is_match(relative));
            let shown = path.strip_prefix(&cwd).unwrap_or(path);
            if let Some(shown) = shown.to_str().filter(|_| matches) {
                // Read for each file shown: writing a file does not move its folder's time.
                let modified = std::fs::symlink_metadata(path)
                    .and_then(|meta| meta.modified())
                    .ok();
                found.push(shown, modified);
            }
        };
        let folder = Path::new(pattern.folder());
        if self.options.no_ignore {
            tree.files(&root, folder, self.options.hidden, &mut take);
        } else {
            // A plain folder of the pattern that is not there holds nothing: its walk only errs.
            let walk = WalkBuilder::new(root.join(folder))
                .hidden(!self.options.hidden)
                .build();
            for entry in walk.flatten() {
                if entry.file_type().is_some_and(|kind| kind.is_file()) {
                    take(entry.path());
                }
            }
        }
        found.sort();
        Ok(found.render())
    }
}

#[derive(Deserialize)]
struct Input {
    pattern: String,
    path: Option<String>,
}

impl Tool for Glob {
    fn concurrent(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Glob".into(),
            description: DESCRIPTION.into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "The glob pattern to match files against"
                    },
                    "path": {
                        "type": "string",
                        "description": "The directory to search in. If not specified, the current working directory will be used. IMPORTANT: Omit this field to use the default directory. DO NOT enter \"undefined\" or \"null\" - simply omit it for the default behavior. Must be a valid directory path if provided."
                    }
                },
                "required": ["pattern"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Glob", input)?;
            let glob = self.clone();
            tokio::task::spawn_blocking(move || glob.find(input))
                .await
                .map_err(|err| format!("Glob failed: {err}"))?
        })
    }
}

/// A pattern as ripgrep's `--glob` reads it: one without a slash matches at any depth, `*` stops
/// at a slash.
struct Pattern {
    /// A set of the one glob: a set matches by the glob's shape (an extension, a name) where it
    /// can, without the regular expression a single matcher runs on every path.
    matcher: GlobSet,
    text: String,
    /// The length of the leading folders of `text` that hold no wildcard: only they are searched.
    folder_len: usize,
}

impl Pattern {
    fn new(pattern: &str) -> Result<Self, String> {
        let text = match pattern.contains('/') {
            true => pattern.to_owned(),
            false => format!("**/{pattern}"),
        };
        let glob = GlobBuilder::new(&text)
            .literal_separator(true)
            .build()
            .map_err(|err| format!("Invalid glob pattern: {err}"))?;
        let matcher = GlobSetBuilder::new()
            .add(glob)
            .build()
            .map_err(|err| format!("Invalid glob pattern: {err}"))?;
        // Every component but the last is a folder; the first that is not plain ends the prefix.
        let (mut folder_len, mut at) = (0, 0);
        while let Some(slash) = text[at..].find('/') {
            let component = &text[at..at + slash];
            let plain = !component.is_empty()
                && component != "."
                && component != ".."
                && !component.contains(['*', '?', '[', ']', '{', '}', '\\']);
            if !plain {
                break;
            }
            folder_len = at + slash;
            at += slash + 1;
        }
        Ok(Self {
            matcher,
            text,
            folder_len,
        })
    }

    fn folder(&self) -> &str {
        &self.text[..self.folder_len]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_plain_leading_folders_of_a_pattern_are_searched() {
        for (pattern, folder) in [
            ("*.rs", ""),
            ("src/*.rs", "src"),
            ("src/tools/**/*.rs", "src/tools"),
            ("src/{a,b}/x.rs", "src"),
            ("./src/x.rs", ""),
            ("/abs/x.rs", ""),
            ("a//b.rs", "a"),
        ] {
            assert_eq!(Pattern::new(pattern).unwrap().folder(), folder, "{pattern}");
        }
    }

    #[test]
    fn switches_are_on_unless_set_false() {
        let vars = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect::<HashMap<_, _>>()
        };
        let glob = Glob::from_vars(PathBuf::from("/"), &vars(&[]));
        assert!(glob.options.hidden && glob.options.no_ignore);
        let glob = Glob::from_vars(
            PathBuf::from("/"),
            &vars(&[
                ("CLAUDE_CODE_GLOB_HIDDEN", " False"),
                ("CLAUDE_CODE_GLOB_NO_IGNORE", "0"),
            ]),
        );
        assert!(!glob.options.hidden && !glob.options.no_ignore);
    }
}

use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use futures::future::BoxFuture;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::WorkingDirs;
use crate::file_tree::FileTree;
use crate::walk::resolve;
use crate::workdir::BaseDir;
use crate::{Tool, parse_input};

const MAX_RESULTS: usize = 100;
/// The files visited between two looks at the clock: the time limit costs nothing on a walk.
const CLOCK_EVERY: u32 = 256;
/// What leads a result the time limit cut short, as Claude Code 2.1.330 words it.
const STOPPED: &str = "The search stopped before it finished, most likely at its time limit, so \
                       these results are incomplete: more matches may exist. Search a more \
                       specific path or pattern.";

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
    base: BaseDir,
    options: Options,
    index: Arc<Mutex<Index>>,
    denials: Option<ReadDenials>,
}

/// The `Read` deny rules as a search reads them: whether there is one, and whether one covers a
/// file. Read at each call, as the rules change.
#[derive(Clone)]
pub struct ReadDenials {
    any: Arc<dyn Fn() -> bool + Send + Sync>,
    covers: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
}

impl ReadDenials {
    pub fn new(
        any: impl Fn() -> bool + Send + Sync + 'static,
        covers: impl Fn(&Path) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            any: Arc::new(any),
            covers: Arc::new(covers),
        }
    }
}

/// Claude Code's switches of the tool, both on unless set to a false value, and its time limit.
#[derive(Clone, Copy)]
struct Options {
    /// `CLAUDE_CODE_GLOB_HIDDEN`: dotfiles and dot-folders are searched.
    hidden: bool,
    /// `CLAUDE_CODE_GLOB_NO_IGNORE`: `.gitignore` and the other ignore files are not read.
    no_ignore: bool,
    limit: TimeLimit,
}

/// How long a glob may search, in milliseconds, as Claude Code 2.1.330 reckons it: the positive
/// seconds of `CLAUDE_CODE_GLOB_TIMEOUT_SECONDS`, at most `setTimeout`'s 2^31 - 1 ms, else 20 s,
/// 60 s under WSL.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TimeLimit(f64);

impl TimeLimit {
    const DEFAULT_MS: f64 = 20_000.0;
    const WSL_MS: f64 = 60_000.0;
    const MAX_MS: f64 = 2_147_483_647.0;

    fn new(seconds: Option<&str>, wsl: bool) -> Self {
        match seconds.and_then(|seconds| seconds.trim().parse::<f64>().ok()) {
            Some(seconds) if seconds > 0.0 => Self((seconds * 1000.0).min(Self::MAX_MS)),
            _ if wsl => Self(Self::WSL_MS),
            _ => Self(Self::DEFAULT_MS),
        }
    }

    fn duration(self) -> Duration {
        Duration::from_secs_f64(self.0 / 1000.0)
    }

    /// The error of a search that ran out of time before it found anything.
    fn exceeded(self) -> String {
        let seconds = self.0 / 1000.0;
        let unit = if seconds == 1.0 { "second" } else { "seconds" };
        format!(
            "Ripgrep search timed out after {seconds} {unit}. The search may have matched files \
             but did not complete in time. Try searching a more specific path or pattern."
        )
    }
}

/// Whether the system is the Linux of WSL, as Claude Code tells it from the kernel's version.
fn under_wsl() -> bool {
    std::fs::read_to_string("/proc/version").is_ok_and(|version| {
        let version = version.to_ascii_lowercase();
        version.contains("microsoft") || version.contains("wsl")
    })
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

    /// Claude Code's result when a `Read` deny rule may cover some of the files: those it covers
    /// are left out, one by one, until 100 are shown; the count of the rest is then unknown, and
    /// the note says there are more than 100.
    fn render_judged(&self, stopped: bool, denied: impl Fn(&str) -> bool) -> String {
        let mut kept = Vec::new();
        let mut judged = 0;
        while judged < self.files.len() && kept.len() < MAX_RESULTS {
            if !denied(self.path(judged)) {
                kept.push(judged);
            }
            judged += 1;
        }
        let mut out = String::new();
        if stopped {
            out.push_str(STOPPED);
            out.push('\n');
        }
        if kept.is_empty() {
            out.push_str("No files found");
            return out;
        }
        let paths: Vec<&str> = kept.iter().map(|&index| self.path(index)).collect();
        out.push_str(&paths.join("\n"));
        if judged < self.files.len() {
            out.push_str(&format!(
                "\n(Showing the first {shown} files; there are more than {shown} matches. Narrow \
                 the pattern or path to see the rest.)",
                shown = kept.len()
            ));
        }
        out
    }

    /// Claude Code's result: the first 100 paths, and a note when there are more, with their
    /// exact count unless the time limit cut the search short, which the result then says first.
    fn render(&self, stopped: bool) -> String {
        let mut out = String::new();
        if stopped {
            out.push_str(STOPPED);
            out.push('\n');
        }
        if self.files.is_empty() {
            out.push_str("No files found");
            return out;
        }
        let shown = self.files.len().min(MAX_RESULTS);
        out.reserve(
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
        let total = self.files.len();
        if total > MAX_RESULTS {
            out.push_str(&match stopped {
                false => format!(
                    "\n(Showing {shown} of {total} matching files; {} more are not listed. \
                     Narrow the pattern or path to see the rest.)",
                    total - shown
                ),
                true => format!(
                    "\n(Showing the first {shown} files; there are more than {total} matches. \
                     Narrow the pattern or path to see the rest.)"
                ),
            });
        }
        out
    }
}

impl Glob {
    /// Searches from `cwd`, dotfiles included and ignore files not read, as Claude Code does by
    /// default.
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            base: BaseDir::Fixed(cwd),
            options: Options {
                hidden: true,
                no_ignore: true,
                limit: TimeLimit::new(None, false),
            },
            index: Arc::default(),
            denials: None,
        }
    }

    /// Leaves out the files a `Read` deny rule covers, as Claude Code does.
    pub fn with_read_denials(self, denials: ReadDenials) -> Self {
        Self {
            denials: Some(denials),
            ..self
        }
    }

    /// [`Self::new`], with `CLAUDE_CODE_GLOB_HIDDEN`, `CLAUDE_CODE_GLOB_NO_IGNORE` and
    /// `CLAUDE_CODE_GLOB_TIMEOUT_SECONDS` read from `vars`.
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
                limit: TimeLimit::new(
                    vars.get("CLAUDE_CODE_GLOB_TIMEOUT_SECONDS")
                        .map(String::as_str),
                    under_wsl(),
                ),
            },
            ..Self::new(cwd)
        }
    }

    /// Searches from the root of the calling session in `dirs`: its worktree when it works in
    /// one, else the directory it was launched in. The folders read stay shared.
    pub fn with_dirs(self, dirs: Arc<WorkingDirs>) -> Self {
        Self {
            base: BaseDir::Sessions(dirs),
            ..self
        }
    }

    fn find(&self, input: Input) -> Result<String, String> {
        let cwd = std::path::absolute(self.base.of_caller())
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
        // As ripgrep's spawn refuses it: the pattern is its argument 3.
        if input.pattern.contains('\0') {
            return Err(
                "Cannot spawn ripgrep: caller argument 3 contains a null byte (\\0)".into(),
            );
        }
        let pattern = Pattern::new(&input.pattern)?;

        let deadline = Instant::now() + self.options.limit.duration();
        let mut visited = 0u32;
        let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        let Index { tree, found } = &mut *index;
        found.clear();
        let mut take = |path: &Path| {
            visited = visited.wrapping_add(1);
            if visited % CLOCK_EVERY == 1 && Instant::now() >= deadline {
                return ControlFlow::Break(());
            }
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
            ControlFlow::Continue(())
        };
        let folder = Path::new(pattern.folder());
        let mut flow = ControlFlow::Continue(());
        if self.options.no_ignore {
            flow = tree.files(&root, folder, self.options.hidden, &mut take);
        } else {
            // A plain folder of the pattern that is not there holds nothing: its walk only errs.
            let walk = WalkBuilder::new(root.join(folder))
                .hidden(!self.options.hidden)
                .build();
            for entry in walk.flatten() {
                if entry.file_type().is_some_and(|kind| kind.is_file()) {
                    flow = take(entry.path());
                    if flow.is_break() {
                        break;
                    }
                }
            }
        }
        let stopped = flow.is_break();
        if stopped && found.files.is_empty() {
            return Err(self.options.limit.exceeded());
        }
        found.sort();
        match self.denials.as_ref().filter(|denials| (denials.any)()) {
            Some(denials) => Ok(found.render_judged(stopped, |shown| {
                (denials.covers)(&cwd.join(shown))
            })),
            None => Ok(found.render(stopped)),
        }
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
    fn the_time_limit_is_read_as_claude_code_reads_it() {
        assert_eq!(TimeLimit::new(None, false), TimeLimit(20_000.0));
        assert_eq!(TimeLimit::new(None, true), TimeLimit(60_000.0));
        assert_eq!(TimeLimit::new(Some("0"), false), TimeLimit(20_000.0));
        assert_eq!(TimeLimit::new(Some("x"), true), TimeLimit(60_000.0));
        assert_eq!(TimeLimit::new(Some("2.5"), true), TimeLimit(2_500.0));
        assert_eq!(
            TimeLimit::new(Some("1e9"), false),
            TimeLimit(2_147_483_647.0)
        );
        assert_eq!(
            TimeLimit::new(None, false).exceeded(),
            "Ripgrep search timed out after 20 seconds. The search may have matched files but \
             did not complete in time. Try searching a more specific path or pattern."
        );
        assert!(
            TimeLimit::new(Some("1"), false)
                .exceeded()
                .starts_with("Ripgrep search timed out after 1 second.")
        );
        assert!(
            TimeLimit::new(Some("0.5"), false)
                .exceeded()
                .starts_with("Ripgrep search timed out after 0.5 seconds.")
        );
    }

    #[test]
    fn a_search_cut_short_says_so_and_counts_no_more_than_it_found() {
        let mut found = Found::default();
        assert_eq!(found.render(true), format!("{STOPPED}\nNo files found"));
        for n in 0..103 {
            found.push(&format!("f{n}"), None);
        }
        let complete = found.render(false);
        assert!(complete.starts_with("f0\nf1\n"));
        assert!(complete.ends_with(
            "\nf99\n(Showing 100 of 103 matching files; 3 more are not listed. Narrow the \
             pattern or path to see the rest.)"
        ));
        let stopped = found.render(true);
        assert!(stopped.starts_with(&format!("{STOPPED}\nf0\n")));
        assert!(stopped.ends_with(
            "\n(Showing the first 100 files; there are more than 103 matches. Narrow the \
             pattern or path to see the rest.)"
        ));
    }

    #[test]
    fn a_search_out_of_time_before_any_match_fails_and_a_null_byte_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "").unwrap();
        let mut glob = Glob::new(dir.path().to_path_buf());
        let find = |glob: &Glob, pattern: &str| {
            glob.find(Input {
                pattern: pattern.into(),
                path: None,
            })
        };
        assert_eq!(find(&glob, "*.rs").unwrap(), "a.rs");
        assert_eq!(
            find(&glob, "*.rs\0").unwrap_err(),
            "Cannot spawn ripgrep: caller argument 3 contains a null byte (\\0)"
        );
        glob.options.limit = TimeLimit(0.0);
        assert!(
            find(&glob, "*.rs")
                .unwrap_err()
                .starts_with("Ripgrep search timed out after 0 seconds.")
        );
        glob.options.no_ignore = false;
        assert!(find(&glob, "*.rs").unwrap_err().starts_with("Ripgrep"));
    }

    #[test]
    fn files_a_read_deny_rule_covers_are_left_out_and_the_rest_is_not_counted() {
        let mut found = Found::default();
        for index in 0..103 {
            found.push(&format!("f{index:03}"), None);
        }
        let all = found.render_judged(false, |path| path == "f001");
        assert!(!all.contains("f001\n") && all.contains("f100\n"));
        assert!(all.ends_with(
            "f100\n(Showing the first 100 files; there are more than 100 matches. Narrow the \
             pattern or path to see the rest.)"
        ));
        let few = found.render_judged(false, |path| path < "f010");
        assert!(few.ends_with("f102"), "all fit, no note");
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

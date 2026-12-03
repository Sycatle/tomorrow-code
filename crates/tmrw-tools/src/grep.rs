use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use futures::future::BoxFuture;
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::overrides::OverrideBuilder;
use ignore::types::TypesBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::WorkingDirs;
use crate::outputs::{OutputShelf, Stored, stored_ref};
use crate::walk::{display, resolve, walker};
use crate::workdir::BaseDir;
use crate::{Tool, parse_input};

const DEFAULT_HEAD_LIMIT: usize = 250;
/// A line longer than this is not shown, as ripgrep's `--max-columns 500` does for Claude Code.
const MAX_COLUMNS: usize = 500;

pub struct Grep {
    base: BaseDir,
}

impl Grep {
    /// Searches from `cwd` when the call names no path, and resolves a relative one there.
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            base: BaseDir::Fixed(cwd),
        }
    }

    /// Searches from the root of the calling session in `dirs`: its worktree when it works in
    /// one, else the directory it was launched in.
    pub fn with_dirs(self, dirs: Arc<WorkingDirs>) -> Self {
        Self {
            base: BaseDir::Sessions(dirs),
        }
    }
}

#[derive(Deserialize)]
struct Input {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    r#type: Option<String>,
    output_mode: Option<OutputMode>,
    #[serde(rename = "-i", default)]
    case_insensitive: bool,
    #[serde(rename = "-n")]
    line_numbers: Option<bool>,
    #[serde(rename = "-A")]
    after: Option<usize>,
    #[serde(rename = "-B")]
    before: Option<usize>,
    #[serde(rename = "-C")]
    context: Option<usize>,
    /// Claude Code's name of `-C`, which wins over it.
    #[serde(rename = "context")]
    context_lines: Option<usize>,
    #[serde(rename = "-o", default)]
    only_matching: bool,
    #[serde(default)]
    multiline: bool,
    head_limit: Option<usize>,
    #[serde(default)]
    offset: usize,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum OutputMode {
    Content,
    FilesWithMatches,
    Count,
}

impl Tool for Grep {
    fn concurrent(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Grep".into(),
            description: "A search tool built on ripgrep-style regex matching. Respects \
                .gitignore. Supports full regex syntax. Filter files with the glob or type \
                parameters. Output modes: \"content\" shows matching lines, \
                \"files_with_matches\" shows file paths (default), \"count\" shows match counts. \
                Use multiline: true for patterns that span lines. Pass path \"output:<id>\" to \
                search the full output of a tool result that was cut, or \"chapter:<n>\" to \
                search the conversation before a summary that continued it."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "The regular expression pattern to search for in file contents"
                    },
                    "path": {
                        "type": "string",
                        "description": "File or directory to search in (rg PATH). Defaults to current working directory."
                    },
                    "glob": {
                        "type": "string",
                        "description": "Glob pattern to filter files (e.g. \"*.js\", \"*.{ts,tsx}\") - maps to rg --glob"
                    },
                    "output_mode": {
                        "type": "string",
                        "enum": ["content", "files_with_matches", "count"],
                        "description": "Output mode: \"content\" shows matching lines (supports -A/-B/-C context, -n line numbers, head_limit), \"files_with_matches\" shows file paths (supports head_limit), \"count\" shows match counts (supports head_limit). Defaults to \"files_with_matches\"."
                    },
                    "-B": {
                        "type": "number",
                        "description": "Number of lines to show before each match (rg -B). Requires output_mode: \"content\", ignored otherwise."
                    },
                    "-A": {
                        "type": "number",
                        "description": "Number of lines to show after each match (rg -A). Requires output_mode: \"content\", ignored otherwise."
                    },
                    "-C": {
                        "type": "number",
                        "description": "Alias for context."
                    },
                    "context": {
                        "type": "number",
                        "description": "Number of lines to show before and after each match (rg -C). Requires output_mode: \"content\", ignored otherwise."
                    },
                    "-n": {
                        "type": "boolean",
                        "description": "Show line numbers in output (rg -n). Requires output_mode: \"content\", ignored otherwise. Defaults to true."
                    },
                    "-i": {
                        "type": "boolean",
                        "description": "Case insensitive search (rg -i)"
                    },
                    "-o": {
                        "type": "boolean",
                        "description": "Print only the matched (non-empty) parts of each matching line, one match per output line (rg -o / --only-matching). Requires output_mode: \"content\", ignored otherwise. Defaults to false."
                    },
                    "type": {
                        "type": "string",
                        "description": "File type to search (rg --type). Common types: js, py, rust, go, java, etc. More efficient than include for standard file types."
                    },
                    "head_limit": {
                        "type": "number",
                        "description": "Limit output to first N lines/entries, equivalent to \"| head -N\". Works across all output modes: content (limits output lines), files_with_matches (limits file paths), count (limits count entries). Defaults to 250 when unspecified. Pass 0 for unlimited (use sparingly \u{2014} large result sets waste context)."
                    },
                    "offset": {
                        "type": "number",
                        "description": "Skip first N lines/entries before applying head_limit, equivalent to \"| tail -n +N | head -N\". Works across all output modes. Defaults to 0."
                    },
                    "multiline": {
                        "type": "boolean",
                        "description": "Enable multiline mode where . matches newlines and patterns can span lines (rg -U --multiline-dotall). Default: false."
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
            let input = parse_input::<Input>("Grep", input)?;
            let cwd = self.base.of_caller();
            if let Some(stored) = input.path.as_deref().and_then(stored_ref) {
                let stored = stored?;
                let text = OutputShelf::text(stored).await?;
                return tokio::task::spawn_blocking(move || {
                    search_stored(&cwd, &input, stored, &text)
                })
                .await
                .map_err(|err| format!("Grep failed: {err}"))?;
            }
            tokio::task::spawn_blocking(move || search(&cwd, input))
                .await
                .map_err(|err| format!("Grep failed: {err}"))?
        })
    }
}

/// The pattern of a call, ready to search a file or a text.
struct Query {
    matcher: RegexMatcher,
    searcher: Searcher,
    mode: OutputMode,
    /// `-o`: each match on a line of its own, not the whole line.
    only_matching: bool,
}

impl Query {
    fn new(input: &Input) -> Result<Self, String> {
        let mode = input.output_mode.unwrap_or(OutputMode::FilesWithMatches);
        let matcher = RegexMatcherBuilder::new()
            .multi_line(true)
            .case_insensitive(input.case_insensitive)
            .dot_matches_new_line(input.multiline)
            .build(&input.pattern)
            .map_err(|err| format!("Invalid regex: {err}"))?;
        // As Claude Code: `context`, else `-C`; either one sets both sides, `-A` and `-B` aside.
        let (before, after) = match input.context_lines.or(input.context) {
            Some(around) => (around, around),
            None => (input.before.unwrap_or(0), input.after.unwrap_or(0)),
        };
        let mut searcher = SearcherBuilder::new();
        searcher
            .line_number(true)
            .multi_line(input.multiline)
            .binary_detection(BinaryDetection::quit(0));
        if mode == OutputMode::Content {
            searcher.before_context(before).after_context(after);
        }
        Ok(Self {
            matcher,
            searcher: searcher.build(),
            mode,
            only_matching: input.only_matching,
        })
    }

    fn sink(&self) -> Collector {
        Collector {
            keep_lines: self.mode == OutputMode::Content,
            stop_at_first: self.mode == OutputMode::FilesWithMatches,
            matcher: self.matcher.clone(),
            only_matching: self.only_matching,
            matches: 0,
            lines: Vec::new(),
        }
    }
}

/// Searches the full output or chapter `stored`, which `text` holds, as a file of that name.
fn search_stored(cwd: &Path, input: &Input, stored: Stored, text: &str) -> Result<String, String> {
    let mut query = Query::new(input)?;
    let mut sink = query.sink();
    query
        .searcher
        .search_slice(&query.matcher, text.as_bytes(), &mut sink)
        .map_err(|err| format!("Cannot search {stored}: {err}"))?;
    let mut files = BTreeMap::new();
    if sink.matches > 0 {
        files.insert(PathBuf::from(stored.to_string()), sink);
    }
    render(cwd, input, query.mode, &files)
}

fn search(cwd: &Path, input: Input) -> Result<String, String> {
    let root = resolve(cwd, input.path.clone());
    if !root.exists() {
        return Err(format!("Path does not exist: {}", root.display()));
    }
    let mut query = Query::new(&input)?;
    let mode = query.mode;

    let mut walk = walker(&root);
    if let Some(glob) = &input.glob {
        let overrides = OverrideBuilder::new(&root)
            .add(glob)
            .and_then(|builder| builder.build())
            .map_err(|err| format!("Invalid glob: {err}"))?;
        walk.overrides(overrides);
    }
    if let Some(name) = &input.r#type {
        let types = TypesBuilder::new()
            .add_defaults()
            .select(name)
            .build()
            .map_err(|err| format!("Invalid type: {err}"))?;
        walk.types(types);
    }

    let mut files = BTreeMap::new();
    for entry in walk.build().filter_map(Result::ok) {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let mut sink = query.sink();
        let Query {
            matcher, searcher, ..
        } = &mut query;
        if searcher
            .search_path(&*matcher, entry.path(), &mut sink)
            .is_err()
            || sink.matches == 0
        {
            continue;
        }
        files.insert(entry.into_path(), sink);
    }
    render(cwd, &input, mode, &files)
}

/// The result of a search: what each file matched, in the format of the mode.
fn render(
    cwd: &Path,
    input: &Input,
    mode: OutputMode,
    files: &BTreeMap<PathBuf, Collector>,
) -> Result<String, String> {
    let show_line_numbers = input.line_numbers.unwrap_or(true);
    let mut lines = match mode {
        OutputMode::FilesWithMatches => {
            let mut paths = files
                .keys()
                .map(|path| (modified(path), path))
                .collect::<Vec<_>>();
            paths.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
            paths
                .into_iter()
                .map(|(_, path)| display(cwd, path))
                .collect::<Vec<_>>()
        }
        OutputMode::Count => files
            .iter()
            .map(|(path, sink)| format!("{}:{}", display(cwd, path), sink.matches))
            .collect(),
        OutputMode::Content => files
            .iter()
            .flat_map(|(path, sink)| {
                let name = display(cwd, path);
                sink.lines.iter().map(move |line| match line {
                    Line::Break => "--".to_string(),
                    Line::Text {
                        number,
                        text,
                        is_match,
                    } => {
                        let sep = if *is_match { ':' } else { '-' };
                        if show_line_numbers {
                            format!("{name}{sep}{number}{sep}{text}")
                        } else {
                            format!("{name}{sep}{text}")
                        }
                    }
                })
            })
            .collect(),
    };

    if lines.is_empty() {
        return Ok("No matches found".into());
    }
    let limit = input.head_limit.unwrap_or(DEFAULT_HEAD_LIMIT);
    let total = lines.len();
    if input.offset >= total {
        return Ok(format!(
            "No results past offset {}: the search found {total}.",
            input.offset
        ));
    }
    let mut lines = lines.split_off(input.offset);
    let truncated = limit > 0 && lines.len() > limit;
    if truncated {
        lines.truncate(limit);
    }
    let mut out = lines.join("\n");
    if truncated {
        let last = input.offset + limit;
        out.push_str(&format!(
            "\n\n(Showing results {}-{last} of {total}. Narrow the search, or pass \
             offset={last} to see the next ones.)",
            input.offset + 1
        ));
    }
    Ok(out)
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|meta| meta.modified()).ok()
}

enum Line {
    Text {
        number: u64,
        text: String,
        is_match: bool,
    },
    Break,
}

struct Collector {
    keep_lines: bool,
    stop_at_first: bool,
    /// Finds the matches within a line: for `-o`, and to count those of a line too long to show.
    matcher: RegexMatcher,
    only_matching: bool,
    matches: usize,
    lines: Vec<Line>,
}

impl Collector {
    /// The parts of `line` the pattern matches.
    fn parts<'a>(&self, line: &'a [u8]) -> Vec<&'a [u8]> {
        let mut parts = Vec::new();
        let _ = self.matcher.find_iter(line, |found| {
            if !found.is_empty() {
                parts.push(&line[found]);
            }
            true
        });
        parts
    }
}

impl Sink for Collector {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.matches += 1;
        if self.keep_lines {
            let first = mat.line_number().unwrap_or(0);
            for (offset, line) in mat.lines().enumerate() {
                let number = first + offset as u64;
                let texts = match self.only_matching {
                    true => self.parts(line).into_iter().map(trim_line).collect(),
                    false => vec![match columns(line) > MAX_COLUMNS {
                        true => format!(
                            "[Omitted long line with {} matches]",
                            self.parts(line).len().max(1)
                        ),
                        false => trim_line(line),
                    }],
                };
                for text in texts {
                    self.lines.push(Line::Text {
                        number,
                        text,
                        is_match: true,
                    });
                }
            }
        }
        Ok(!self.stop_at_first)
    }

    fn context(&mut self, _: &Searcher, ctx: &SinkContext<'_>) -> Result<bool, Self::Error> {
        let text = match columns(ctx.bytes()) > MAX_COLUMNS {
            true => "[Omitted long context line]".to_owned(),
            false => trim_line(ctx.bytes()),
        };
        self.lines.push(Line::Text {
            number: ctx.line_number().unwrap_or(0),
            text,
            is_match: false,
        });
        Ok(true)
    }

    fn context_break(&mut self, _: &Searcher) -> Result<bool, Self::Error> {
        self.lines.push(Line::Break);
        Ok(true)
    }
}

/// The characters of a line, without its end.
fn columns(bytes: &[u8]) -> usize {
    String::from_utf8_lossy(bytes)
        .trim_end_matches(['\n', '\r'])
        .chars()
        .count()
}

fn trim_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches(['\n', '\r'])
        .to_string()
}

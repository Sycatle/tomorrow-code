use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use futures::future::BoxFuture;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::overrides::OverrideBuilder;
use ignore::types::TypesBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::outputs::{OutputShelf, Stored, stored_ref};
use crate::walk::{display, resolve, walker};
use crate::{Tool, parse_input};

const DEFAULT_HEAD_LIMIT: usize = 250;

pub struct Grep {
    cwd: PathBuf,
}

impl Grep {
    pub fn new(cwd: PathBuf) -> Self {
        Self { cwd }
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
    #[serde(default)]
    multiline: bool,
    head_limit: Option<usize>,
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
                        "description": "File or directory to search in. Defaults to the current working directory."
                    },
                    "glob": {
                        "type": "string",
                        "description": "Glob pattern to filter files (e.g. \"*.js\", \"*.{ts,tsx}\")"
                    },
                    "type": {
                        "type": "string",
                        "description": "File type to search (e.g. js, py, rust, go, java)"
                    },
                    "output_mode": {
                        "type": "string",
                        "enum": ["content", "files_with_matches", "count"],
                        "description": "Output mode. Defaults to \"files_with_matches\"."
                    },
                    "-i": {
                        "type": "boolean",
                        "description": "Case insensitive search"
                    },
                    "-n": {
                        "type": "boolean",
                        "description": "Show line numbers in output. Requires output_mode \"content\". Defaults to true."
                    },
                    "-A": {
                        "type": "number",
                        "description": "Number of lines to show after each match. Requires output_mode \"content\"."
                    },
                    "-B": {
                        "type": "number",
                        "description": "Number of lines to show before each match. Requires output_mode \"content\"."
                    },
                    "-C": {
                        "type": "number",
                        "description": "Number of lines to show before and after each match. Requires output_mode \"content\"."
                    },
                    "multiline": {
                        "type": "boolean",
                        "description": "Enable multiline mode where . matches newlines and patterns can span lines. Default: false."
                    },
                    "head_limit": {
                        "type": "number",
                        "description": "Limit output to the first N lines or entries. Defaults to 250. Pass 0 for unlimited."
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
            let cwd = self.cwd.clone();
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
        let before = input.before.or(input.context).unwrap_or(0);
        let after = input.after.or(input.context).unwrap_or(0);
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
        })
    }

    fn sink(&self) -> Collector {
        Collector {
            keep_lines: self.mode == OutputMode::Content,
            stop_at_first: self.mode == OutputMode::FilesWithMatches,
            ..Collector::default()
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
    let Query {
        matcher,
        mut searcher,
        mode,
    } = Query::new(&input)?;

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
        let mut sink = Collector {
            keep_lines: mode == OutputMode::Content,
            stop_at_first: mode == OutputMode::FilesWithMatches,
            ..Collector::default()
        };
        if searcher
            .search_path(&matcher, entry.path(), &mut sink)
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
    let truncated = limit > 0 && total > limit;
    if truncated {
        lines.truncate(limit);
    }
    let mut out = lines.join("\n");
    if truncated {
        out.push_str(&format!(
            "\n\n(Showing {limit} of {total} results. Narrow the search or raise head_limit.)"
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

#[derive(Default)]
struct Collector {
    keep_lines: bool,
    stop_at_first: bool,
    matches: usize,
    lines: Vec<Line>,
}

impl Sink for Collector {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.matches += 1;
        if self.keep_lines {
            let first = mat.line_number().unwrap_or(0);
            for (offset, line) in mat.lines().enumerate() {
                self.lines.push(Line::Text {
                    number: first + offset as u64,
                    text: trim_line(line),
                    is_match: true,
                });
            }
        }
        Ok(!self.stop_at_first)
    }

    fn context(&mut self, _: &Searcher, ctx: &SinkContext<'_>) -> Result<bool, Self::Error> {
        self.lines.push(Line::Text {
            number: ctx.line_number().unwrap_or(0),
            text: trim_line(ctx.bytes()),
            is_match: false,
        });
        Ok(true)
    }

    fn context_break(&mut self, _: &Searcher) -> Result<bool, Self::Error> {
        self.lines.push(Line::Break);
        Ok(true)
    }
}

fn trim_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches(['\n', '\r'])
        .to_string()
}

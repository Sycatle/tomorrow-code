use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use similar::TextDiff;
use tmrw_provider::ToolSpec;

use crate::files::{FileState, require_absolute};
use crate::{Tool, parse_input};

const DEFAULT_LIMIT: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;
const MAX_TOKENS: usize = 25_000;
/// Rough estimate of the characters in one token, for source code and prose.
const CHARS_PER_TOKEN: usize = 4;

pub struct Read {
    files: FileState,
}

impl Read {
    pub fn new(files: FileState) -> Self {
        Self { files }
    }
}

#[derive(Deserialize)]
struct Input {
    file_path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

impl Tool for Read {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Read".into(),
            description: "Reads a file from the local filesystem. file_path must be absolute. \
                Output is numbered like `cat -n`. Reads up to 2000 lines from the start by \
                default; use offset (1-based line number) and limit to read other parts of a \
                large file. Lines longer than 2000 characters are truncated. Output is capped at about \
                25000 tokens: past that, a partial view is returned. Reading a file again \
                returns a notice when it is unchanged, or the diff when it changed."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {
                        "type": "string",
                        "description": "The absolute path to the file to read"
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "The line number to start reading from"
                    },
                    "limit": {
                        "type": "integer",
                        "exclusiveMinimum": 0,
                        "description": "The number of lines to read"
                    }
                },
                "required": ["file_path"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Read", input)?;
            let path = require_absolute(&input.file_path)?;
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|err| format!("Cannot read {}: {err}", input.file_path))?;
            let text = String::from_utf8_lossy(&bytes);
            let start = input.offset.unwrap_or(1).max(1) - 1;
            let limit = input.limit.unwrap_or(DEFAULT_LIMIT);
            let previous = self.files.get(path);
            self.files
                .record(path, text.clone().into_owned(), Some((start, limit)));
            if let Some(previous) = previous {
                if previous.content == text {
                    if previous.window == Some((start, limit)) {
                        return Ok(format!(
                            "{} is unchanged since you last read it with the same offset and \
                             limit. Its content is still in this conversation: use that instead \
                             of reading it again.",
                            input.file_path
                        ));
                    }
                } else if let Some(diff) = changes(&previous.content, &text, &input.file_path) {
                    return Ok(diff);
                }
            }

            let total = text.lines().count();
            if total == 0 {
                return Ok("(the file is empty)".into());
            }
            if start >= total {
                return Err(format!(
                    "offset {} is past the end of the file, which has {total} lines",
                    start + 1
                ));
            }
            let mut used = 0;
            let shown = text
                .lines()
                .enumerate()
                .skip(start)
                .take(limit)
                .map(|(index, line)| {
                    let line = match line.char_indices().nth(MAX_LINE_CHARS) {
                        Some((cut, _)) => &line[..cut],
                        None => line,
                    };
                    format!("{:>6}\t{line}", index + 1)
                })
                // Always keep one line, so that a read makes progress.
                .take_while(|line| {
                    let first = used == 0;
                    used += line.len() + 1;
                    first || used <= MAX_TOKENS * CHARS_PER_TOKEN
                })
                .collect::<Vec<_>>();
            let end = start + shown.len();
            let mut out = shown.join("\n");
            if end < (start + limit).min(total) {
                out.push_str(&format!(
                    "\n\n(Partial view, lines {}-{end} of {total}: the output is limited to \
                     about {MAX_TOKENS} tokens. Call Read again with offset={} and a smaller \
                     limit to continue, or use Grep to find what you need.)",
                    start + 1,
                    end + 1
                ));
            } else if end < total {
                out.push_str(&format!(
                    "\n\n(Showing lines {}-{end} of {total}. Use offset and limit to read more.)",
                    start + 1
                ));
            }
            Ok(out)
        })
    }
}

/// A unified diff of what changed since the last read, unless it would be longer than the file.
fn changes(old: &str, new: &str, file_path: &str) -> Option<String> {
    let diff = TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header("previous read", "current")
        .to_string();
    (diff.len() < new.len()).then(|| {
        format!(
            "{file_path} changed since you last read it. Here is the diff against that read; \
             the rest of the file is unchanged.\n\n{diff}"
        )
    })
}

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use tmrw_provider::ToolSpec;

use crate::{Tool, parse_input};

const DEFAULT_LIMIT: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;

pub struct Read;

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
                large file. Lines longer than 2000 characters are truncated."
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
            let path = Path::new(&input.file_path);
            if !path.is_absolute() {
                return Err(format!(
                    "file_path must be an absolute path, got: {}",
                    input.file_path
                ));
            }
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|err| format!("Cannot read {}: {err}", input.file_path))?;
            let text = String::from_utf8_lossy(&bytes);
            let start = input.offset.unwrap_or(1).max(1) - 1;
            let limit = input.limit.unwrap_or(DEFAULT_LIMIT);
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
            let mut out = text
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
                .collect::<Vec<_>>()
                .join("\n");
            let end = (start + limit).min(total);
            if end < total {
                out.push_str(&format!(
                    "\n\n(Showing lines {}-{end} of {total}. Use offset and limit to read more.)",
                    start + 1
                ));
            }
            Ok(out)
        })
    }
}

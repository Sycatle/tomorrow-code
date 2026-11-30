use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use globset::GlobBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::walk::{resolve, walker};
use crate::{Tool, parse_input};

const MAX_RESULTS: usize = 100;

pub struct Glob {
    cwd: PathBuf,
}

impl Glob {
    pub fn new(cwd: PathBuf) -> Self {
        Self { cwd }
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
            description: "Fast file pattern matching tool. Supports glob patterns like \
                \"**/*.js\" or \"src/**/*.ts\". Returns matching absolute file paths sorted by \
                modification time, newest first. Respects .gitignore."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "The glob pattern to match files against"
                    },
                    "path": {
                        "type": "string",
                        "description": "The directory to search in. Defaults to the current working directory."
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
            let cwd = self.cwd.clone();
            tokio::task::spawn_blocking(move || find(&cwd, input))
                .await
                .map_err(|err| format!("Glob failed: {err}"))?
        })
    }
}

fn find(cwd: &Path, input: Input) -> Result<String, String> {
    // Absolute paths, whatever the cwd: the model passes them straight to Read and Edit.
    let root = std::path::absolute(resolve(cwd, input.path))
        .map_err(|err| format!("Cannot resolve the search path: {err}"))?;
    if !root.is_dir() {
        return Err(format!("Not a directory: {}", root.display()));
    }
    // Like ripgrep's --glob, a pattern without a slash matches at any depth.
    let pattern = if input.pattern.contains('/') {
        input.pattern
    } else {
        format!("**/{}", input.pattern)
    };
    let matcher = GlobBuilder::new(&pattern)
        .literal_separator(true)
        .build()
        .map_err(|err| format!("Invalid glob pattern: {err}"))?
        .compile_matcher();

    let mut found = walker(&root)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter(|entry| {
            entry
                .path()
                .strip_prefix(&root)
                .is_ok_and(|relative| matcher.is_match(relative))
        })
        .map(|entry| {
            let modified = entry.metadata().ok().and_then(|meta| meta.modified().ok());
            (modified, entry.into_path())
        })
        .collect::<Vec<_>>();
    if found.is_empty() {
        return Ok("No files found".into());
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let total = found.len();
    let mut out = found
        .iter()
        .take(MAX_RESULTS)
        .map(|(_, path)| path.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    if total > MAX_RESULTS {
        out.push_str(&format!(
            "\n\n(Showing {MAX_RESULTS} of {total} files. Use a more specific path or pattern.)"
        ));
    }
    Ok(out)
}

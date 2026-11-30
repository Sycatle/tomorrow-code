use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use tmrw_provider::ToolSpec;

use crate::files::{FileState, require_absolute};
use crate::{Tool, parse_input};

const SNIPPET_CONTEXT: usize = 4;

pub struct Edit {
    files: FileState,
}

impl Edit {
    pub fn new(files: FileState) -> Self {
        Self { files }
    }
}

#[derive(Deserialize)]
struct Input {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

impl Tool for Edit {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Edit".into(),
            description: "Performs an exact string replacement in a file. You must Read the \
                file in this session before editing it, and the edit fails if the file changed \
                since. old_string must match the file exactly, including whitespace and \
                indentation (without the line-number prefix of Read), and must be unique in \
                the file: add surrounding context to make it unique, or set replace_all to \
                replace every occurrence (useful to rename a variable). To create a new file, \
                pass an empty old_string for a path that does not exist."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {
                        "type": "string",
                        "description": "The absolute path to the file to modify"
                    },
                    "old_string": {
                        "type": "string",
                        "description": "The text to replace"
                    },
                    "new_string": {
                        "type": "string",
                        "description": "The text to replace it with (must be different from old_string)"
                    },
                    "replace_all": {
                        "type": "boolean",
                        "default": false,
                        "description": "Replace all occurrences of old_string (default false)"
                    }
                },
                "required": ["file_path", "old_string", "new_string"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Edit", input)?;
            let path = require_absolute(&input.file_path)?;
            if input.old_string == input.new_string {
                return Err(
                    "old_string and new_string are identical, so there is nothing to \
                    change. Provide a different new_string."
                        .into(),
                );
            }
            let content = match tokio::fs::read(path).await {
                Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
                    format!(
                        "{} is not valid UTF-8 text and cannot be edited",
                        path.display()
                    )
                })?,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if !input.old_string.is_empty() {
                        return Err(format!(
                            "{} does not exist. Check the path, or use Write to create the file.",
                            path.display()
                        ));
                    }
                    return create(&self.files, path, input.new_string).await;
                }
                Err(err) => return Err(format!("Cannot read {}: {err}", path.display())),
            };
            if input.old_string.is_empty() {
                if !content.trim().is_empty() {
                    return Err(format!(
                        "{} already exists and is not empty, so an empty old_string cannot \
                         create it. Pass the text to replace in old_string, or use Write to \
                         overwrite the file.",
                        path.display()
                    ));
                }
                self.files.check_fresh(path, &content).await?;
                return create(&self.files, path, input.new_string).await;
            }
            self.files.check_fresh(path, &content).await?;

            let matches = content.matches(&input.old_string).count();
            if matches == 0 {
                return Err(format!(
                    "old_string was not found in {}. It must match the file exactly, including \
                     whitespace, indentation and line endings, and without the line-number \
                     prefix that Read adds. Read the file again if it may have changed.\n\
                     old_string:\n{}",
                    path.display(),
                    input.old_string
                ));
            }
            if matches > 1 && !input.replace_all {
                return Err(format!(
                    "Found {matches} matches of old_string in {}, but replace_all is false. \
                     Add surrounding lines to old_string so that it matches once, or set \
                     replace_all to true to replace every occurrence.",
                    path.display()
                ));
            }
            let updated = if input.replace_all {
                content.replace(&input.old_string, &input.new_string)
            } else {
                content.replacen(&input.old_string, &input.new_string, 1)
            };
            tokio::fs::write(path, &updated)
                .await
                .map_err(|err| format!("Cannot write {}: {err}", path.display()))?;

            let first_change = content
                .find(&input.old_string)
                .map_or(0, |at| content[..at].matches('\n').count());
            let changed_lines = input.new_string.matches('\n').count() + 1;
            let report = if input.replace_all {
                format!(
                    "The file {} has been updated. All {matches} occurrences were replaced.",
                    path.display()
                )
            } else {
                format!(
                    "The file {} has been updated. Here is the result of `cat -n` on the edited \
                     part:\n{}",
                    path.display(),
                    snippet(&updated, first_change, changed_lines)
                )
            };
            self.files.record(path, &updated, None).await;
            Ok(report)
        })
    }
}

async fn create(files: &FileState, path: &Path, content: String) -> Result<String, String> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|err| format!("Cannot create {}: {err}", parent.display()))?;
    }
    tokio::fs::write(path, &content)
        .await
        .map_err(|err| format!("Cannot write {}: {err}", path.display()))?;
    files.record(path, &content, None).await;
    Ok(format!("The file {} has been created.", path.display()))
}

/// Numbered lines around the change, in the format of Read.
fn snippet(content: &str, first_change: usize, changed_lines: usize) -> String {
    let start = first_change.saturating_sub(SNIPPET_CONTEXT);
    content
        .lines()
        .enumerate()
        .skip(start)
        .take(first_change - start + changed_lines + SNIPPET_CONTEXT)
        .map(|(index, line)| format!("{:>6}\t{line}", index + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

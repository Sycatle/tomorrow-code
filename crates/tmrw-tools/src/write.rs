use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::files::{FileState, require_absolute};
use crate::{Tool, parse_input};

pub struct Write {
    files: FileState,
}

impl Write {
    pub fn new(files: FileState) -> Self {
        Self { files }
    }
}

#[derive(Deserialize)]
struct Input {
    file_path: String,
    content: String,
}

impl Tool for Write {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Write".into(),
            description: "Writes a file to the local filesystem, creating it and its parent \
                directories when needed. Overwriting an existing file requires reading it with \
                Read in this session first, and fails if it changed since. Prefer Edit to \
                modify an existing file: it sends only the change."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {
                        "type": "string",
                        "description": "The absolute path to the file to write (must be absolute, not relative)"
                    },
                    "content": {
                        "type": "string",
                        "description": "The content to write to the file"
                    }
                },
                "required": ["file_path", "content"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Write", input)?;
            let path = require_absolute(&input.file_path)?;
            let existed = match tokio::fs::read(path).await {
                Ok(bytes) => {
                    self.files
                        .check_fresh(path, &String::from_utf8_lossy(&bytes))
                        .await?;
                    true
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(err) => return Err(format!("Cannot read {}: {err}", path.display())),
            };
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|err| format!("Cannot create {}: {err}", parent.display()))?;
            }
            tokio::fs::write(path, &input.content)
                .await
                .map_err(|err| format!("Cannot write {}: {err}", path.display()))?;
            self.files.record(path, &input.content, None).await;
            Ok(if existed {
                format!("The file {} has been overwritten.", path.display())
            } else {
                format!("The file {} has been created.", path.display())
            })
        })
    }
}

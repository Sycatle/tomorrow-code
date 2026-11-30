use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::ser::{PrettyFormatter, Serializer};
use serde_json::{Map, Value, json};
use std::path::Path;
use tmrw_provider::ToolSpec;

use crate::files::FileState;
use crate::{Tool, parse_input};

/// Edits one cell of a Jupyter notebook, keeping the rest of the file as nbformat writes it.
pub struct NotebookEdit {
    files: FileState,
}

impl NotebookEdit {
    pub fn new(files: FileState) -> Self {
        Self { files }
    }
}

#[derive(Deserialize)]
struct Input {
    notebook_path: String,
    cell_id: Option<String>,
    new_source: String,
    cell_type: Option<CellType>,
    edit_mode: Option<EditMode>,
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum CellType {
    Code,
    Markdown,
}

impl CellType {
    fn name(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Markdown => "markdown",
        }
    }
}

#[derive(Deserialize, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
enum EditMode {
    #[default]
    Replace,
    Insert,
    Delete,
}

impl Tool for NotebookEdit {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "NotebookEdit".into(),
            description: "Replaces, inserts or deletes one cell of a Jupyter notebook \
                (.ipynb). You must Read the notebook in this session before editing it, and \
                the edit fails if the file changed since. The cell is the one whose id is \
                cell_id, or the one at that index with \"cell-N\" (0-based). Use edit_mode \
                \"insert\" to add a cell after cell_id, or at the start without cell_id \
                (cell_type is then required), and \"delete\" to remove one. Replacing a code \
                cell clears its saved outputs and execution count."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "notebook_path": {
                        "type": "string",
                        "description": "The absolute path to the Jupyter notebook file to edit (must be absolute, not relative)"
                    },
                    "cell_id": {
                        "type": "string",
                        "description": "The ID of the cell to edit. When inserting a new cell, the new cell will be inserted after the cell with this ID, or at the beginning if not specified."
                    },
                    "new_source": {
                        "type": "string",
                        "description": "The new source for the cell"
                    },
                    "cell_type": {
                        "type": "string",
                        "enum": ["code", "markdown"],
                        "description": "The type of the cell (code or markdown). If not specified, it defaults to the current cell type. If using edit_mode=insert, this is required."
                    },
                    "edit_mode": {
                        "type": "string",
                        "enum": ["replace", "insert", "delete"],
                        "description": "The type of edit to make (replace, insert, delete). Defaults to replace."
                    }
                },
                "required": ["notebook_path", "new_source"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("NotebookEdit", input)?;
            let path = Path::new(&input.notebook_path);
            if !path.is_absolute() {
                return Err(format!(
                    "notebook_path must be an absolute path, got: {}",
                    path.display()
                ));
            }
            if path.extension().is_none_or(|ext| ext != "ipynb") {
                return Err(
                    "File must be a Jupyter notebook (.ipynb file). For editing other file \
                     types, use the Edit tool."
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
                    return Err(format!("{} does not exist.", path.display()));
                }
                Err(err) => return Err(format!("Cannot read {}: {err}", path.display())),
            };
            self.files.check_fresh(path, &content).await?;
            let mut notebook = serde_json::from_str::<Value>(&content)
                .map_err(|err| format!("{} is not valid JSON: {err}", path.display()))?;

            let message = edit(&mut notebook, &input)?;

            let written = notebook_json(&notebook)?;
            tokio::fs::write(path, &written)
                .await
                .map_err(|err| format!("Cannot write {}: {err}", path.display()))?;
            self.files.record(path, &written, None).await;
            Ok(message)
        })
    }
}

/// Applies the edit to the parsed notebook and says what was done.
fn edit(notebook: &mut Value, input: &Input) -> Result<String, String> {
    let nbformat = (
        notebook["nbformat"].as_u64().unwrap_or(4),
        notebook["nbformat_minor"].as_u64().unwrap_or(0),
    );
    let cells = notebook["cells"]
        .as_array_mut()
        .ok_or("The notebook has no `cells` list.")?;
    let mode = input.edit_mode.unwrap_or_default();
    let found = input
        .cell_id
        .as_deref()
        .map(|id| find(cells, id))
        .transpose()?;

    match mode {
        EditMode::Insert => {
            let cell_type = input
                .cell_type
                .ok_or("cell_type is required when edit_mode is insert.")?;
            let mut cell = Map::new();
            cell.insert("cell_type".into(), cell_type.name().into());
            cell.insert("metadata".into(), json!({}));
            cell.insert("source".into(), source_value(&input.new_source, None));
            if cell_type == CellType::Code {
                cell.insert("execution_count".into(), Value::Null);
                cell.insert("outputs".into(), json!([]));
            }
            let id = match nbformat >= (4, 5) {
                true => Some(new_id(cells)),
                false => None,
            };
            if let Some(id) = &id {
                cell.insert("id".into(), id.as_str().into());
            }
            let at = found.map_or(0, |index| index + 1);
            cells.insert(at, Value::Object(cell));
            Ok(format!(
                "Inserted cell {} with {}",
                id.unwrap_or_else(|| format!("cell-{at}")),
                input.new_source
            ))
        }
        EditMode::Delete => {
            let index = found.ok_or("cell_id is required when edit_mode is delete.")?;
            cells.remove(index);
            Ok(format!(
                "Deleted cell {}",
                input.cell_id.as_deref().unwrap_or_default()
            ))
        }
        EditMode::Replace => {
            let index = found.ok_or("cell_id is required when edit_mode is replace.")?;
            let cell = cells[index]
                .as_object_mut()
                .ok_or("The cell is not an object.")?;
            let previous = cell.get("source").cloned();
            cell.insert(
                "source".into(),
                source_value(&input.new_source, previous.as_ref()),
            );
            if let Some(cell_type) = input.cell_type {
                cell.insert("cell_type".into(), cell_type.name().into());
                match cell_type {
                    CellType::Code => {
                        cell.entry("outputs").or_insert_with(|| json!([]));
                        cell.entry("execution_count").or_insert(Value::Null);
                    }
                    CellType::Markdown => {
                        cell.remove("outputs");
                        cell.remove("execution_count");
                    }
                }
            }
            if cell.get("cell_type").and_then(Value::as_str) == Some("code") {
                cell.insert("outputs".into(), json!([]));
                cell.insert("execution_count".into(), Value::Null);
            }
            Ok(format!(
                "Updated cell {} with {}",
                input.cell_id.as_deref().unwrap_or_default(),
                input.new_source
            ))
        }
    }
}

/// The cell whose `id` is `wanted`, or the one at index N for `cell-N` or `N`.
fn find(cells: &[Value], wanted: &str) -> Result<usize, String> {
    let by_id = cells
        .iter()
        .position(|cell| cell["id"].as_str() == Some(wanted));
    let by_index = wanted
        .strip_prefix("cell-")
        .unwrap_or(wanted)
        .parse::<usize>()
        .ok()
        .filter(|index| *index < cells.len());
    by_id.or(by_index).ok_or_else(|| {
        format!(
            "Cell with ID \"{wanted}\" not found in the notebook, which has {} cells. Use a cell \
             id, or cell-N with N from 0 to {}.",
            cells.len(),
            cells.len().saturating_sub(1)
        )
    })
}

/// A cell id nbformat accepts (1 to 64 of `[a-zA-Z0-9-_]`) that no cell has.
fn new_id(cells: &[Value]) -> String {
    let taken = |id: &str| cells.iter().any(|cell| cell["id"].as_str() == Some(id));
    (cells.len()..)
        .map(|n| format!("{n:08x}"))
        .find(|id| !taken(id))
        .expect("an unused id exists")
}

/// nbformat stores a source as a string or as a list of lines; the new one keeps the form the cell
/// had, and is a list of lines for a new cell, as Jupyter writes it.
fn source_value(source: &str, previous: Option<&Value>) -> Value {
    if previous.is_some_and(Value::is_string) {
        return source.into();
    }
    Value::Array(source.split_inclusive('\n').map(Value::from).collect())
}

/// The notebook as nbformat writes it: one space of indent, sorted keys, no ASCII escapes and a
/// final newline.
fn notebook_json(notebook: &Value) -> Result<String, String> {
    let mut out = Vec::new();
    let formatter = PrettyFormatter::with_indent(b" ");
    serde::Serialize::serialize(
        notebook,
        &mut Serializer::with_formatter(&mut out, formatter),
    )
    .map_err(|err| format!("Cannot write the notebook: {err}"))?;
    out.push(b'\n');
    String::from_utf8(out).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTEBOOK: &str = r##"{
 "cells": [
  {
   "cell_type": "markdown",
   "id": "intro",
   "metadata": {},
   "source": [
    "# Title\n",
    "text é"
   ]
  },
  {
   "cell_type": "code",
   "execution_count": 3,
   "id": "calc",
   "metadata": {
    "tags": [
     "keep"
    ]
   },
   "outputs": [
    {
     "name": "stdout",
     "output_type": "stream",
     "text": [
      "2\n"
     ]
    }
   ],
   "source": [
    "print(1 + 1)"
   ]
  }
 ],
 "metadata": {
  "language_info": {
   "name": "python"
  }
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"##;

    async fn run(input: Value) -> (Result<String, String>, Value, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.ipynb");
        std::fs::write(&path, NOTEBOOK).unwrap();
        let files = FileState::default();
        files.record(&path, NOTEBOOK, None).await;
        let mut input = input;
        input["notebook_path"] = path.to_string_lossy().as_ref().into();
        let result = NotebookEdit::new(files).call(input).await;
        let text = std::fs::read_to_string(&path).unwrap();
        (result, serde_json::from_str(&text).unwrap(), text)
    }

    #[test]
    fn writing_an_untouched_notebook_gives_the_same_bytes() {
        let parsed = serde_json::from_str::<Value>(NOTEBOOK).unwrap();
        assert_eq!(notebook_json(&parsed).unwrap(), NOTEBOOK);
    }

    #[tokio::test]
    async fn replace_rewrites_the_source_and_clears_the_outputs_of_a_code_cell() {
        let (result, notebook, text) =
            run(json!({ "cell_id": "calc", "new_source": "print(2)\nprint(3)" })).await;

        assert_eq!(result.unwrap(), "Updated cell calc with print(2)\nprint(3)");
        let cell = &notebook["cells"][1];
        assert_eq!(cell["source"], json!(["print(2)\n", "print(3)"]));
        assert_eq!(cell["outputs"], json!([]));
        assert_eq!(cell["execution_count"], Value::Null);
        assert_eq!(cell["metadata"]["tags"], json!(["keep"]));
        assert_eq!(
            notebook["cells"][0],
            serde_json::from_str::<Value>(NOTEBOOK).unwrap()["cells"][0]
        );
        assert!(text.contains("text é") && text.ends_with("}\n"));
    }

    #[tokio::test]
    async fn insert_adds_a_cell_after_the_one_named_or_at_the_start() {
        let (result, notebook, _) = run(json!({
            "cell_id": "intro", "new_source": "x = 1", "cell_type": "code", "edit_mode": "insert"
        }))
        .await;
        let message = result.unwrap();
        let cells = notebook["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[1]["source"], json!(["x = 1"]));
        assert_eq!(cells[1]["outputs"], json!([]));
        assert!(message.starts_with(&format!(
            "Inserted cell {} ",
            cells[1]["id"].as_str().unwrap()
        )));

        let (_, notebook, _) = run(json!({
            "new_source": "# first", "cell_type": "markdown", "edit_mode": "insert"
        }))
        .await;
        assert_eq!(notebook["cells"][0]["source"], json!(["# first"]));
        assert_eq!(notebook["cells"][0].get("outputs"), None);
        assert_eq!(notebook["cells"][1]["id"], "intro");
    }

    #[tokio::test]
    async fn delete_removes_the_cell_found_by_id_or_index() {
        let (result, notebook, _) =
            run(json!({ "cell_id": "cell-0", "new_source": "", "edit_mode": "delete" })).await;
        assert_eq!(result.unwrap(), "Deleted cell cell-0");
        assert_eq!(notebook["cells"].as_array().unwrap().len(), 1);
        assert_eq!(notebook["cells"][0]["id"], "calc");
    }

    #[tokio::test]
    async fn bad_calls_leave_the_file_alone() {
        for input in [
            json!({ "cell_id": "nope", "new_source": "x" }),
            json!({ "new_source": "x" }),
            json!({ "new_source": "x", "edit_mode": "insert" }),
            json!({ "cell_id": "calc", "new_source": "x", "edit_mode": "other" }),
        ] {
            let (result, _, text) = run(input).await;
            assert!(result.is_err());
            assert_eq!(text, NOTEBOOK);
        }
    }

    #[tokio::test]
    async fn the_notebook_must_have_been_read_and_be_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.ipynb");
        std::fs::write(&path, NOTEBOOK).unwrap();
        let files = FileState::default();
        let tool = NotebookEdit::new(files.clone());
        let input = json!({ "notebook_path": path, "cell_id": "calc", "new_source": "x" });

        let unread = tool.call(input.clone()).await.unwrap_err();
        files
            .record(&path, &NOTEBOOK.replace("print", "show"), None)
            .await;
        let stale = tool.call(input.clone()).await.unwrap_err();
        let text = tool
            .call(json!({ "notebook_path": dir.path().join("a.py"), "new_source": "x" }))
            .await
            .unwrap_err();

        assert!(unread.contains("has not been read"), "{unread}");
        assert!(stale.contains("has changed"), "{stale}");
        assert!(text.contains(".ipynb"), "{text}");
    }
}

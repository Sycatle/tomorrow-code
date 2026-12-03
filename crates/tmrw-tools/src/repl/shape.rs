//! A tool's text result as the object a script reads, in the shapes of Claude Code's tool
//! outputs: `const { filenames } = await Glob(...)`, `const { file } = await Read(...)`.

use serde_json::{Value, json};

pub(super) fn shape(tool: &str, input: &Value, text: String) -> Value {
    match tool {
        "Glob" => files(&text, "No files found"),
        "Grep" => grep(input, text),
        "Read" => read(input, &text),
        "Bash" => json!({ "stdout": text, "stderr": "", "exitCode": 0 }),
        _ => serde_json::from_str(&text).unwrap_or(Value::String(text)),
    }
}

fn files(text: &str, none: &str) -> Value {
    let filenames: Vec<&str> = match text.trim() {
        found if found == none || found.is_empty() => Vec::new(),
        found => found.lines().take_while(|line| !line.is_empty()).collect(),
    };
    json!({ "filenames": filenames, "numFiles": filenames.len() })
}

fn grep(input: &Value, text: String) -> Value {
    match input.get("output_mode").and_then(Value::as_str) {
        Some("content" | "count") => {
            let content = if text == "No matches found" {
                String::new()
            } else {
                text
            };
            let lines = content.lines().count();
            json!({ "content": content, "numLines": lines })
        }
        _ => files(&text, "No matches found"),
    }
}

/// The `cat -n` lines of Read without their numbers.
fn read(input: &Value, text: &str) -> Value {
    let numbered: Vec<&str> = text
        .lines()
        .map_while(|line| {
            let (number, rest) = line.split_once('\t')?;
            number.trim().parse::<u64>().ok().map(|_| rest)
        })
        .collect();
    if numbered.is_empty() {
        return json!({ "type": "text", "file": { "filePath": input.get("file_path"), "content": text } });
    }
    json!({
        "type": "text",
        "file": {
            "filePath": input.get("file_path"),
            "content": numbered.join("\n"),
            "numLines": numbered.len(),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_the_file_tools() {
        assert_eq!(
            shape("Glob", &json!({}), "a.rs\nb.rs".into())["filenames"],
            json!(["a.rs", "b.rs"])
        );
        assert_eq!(
            shape("Glob", &json!({}), "No files found".into())["numFiles"],
            0
        );
        let read = shape(
            "Read",
            &json!({"file_path": "/x"}),
            "     1\tfn a() {}\n     2\t}".into(),
        );
        assert_eq!(read["file"]["content"], "fn a() {}\n}");
        assert_eq!(
            shape("Other", &json!({}), "{\"a\":1}".into()),
            json!({"a": 1})
        );
    }
}

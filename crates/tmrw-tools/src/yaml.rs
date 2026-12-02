//! The nested blocks of a frontmatter (`hooks`), read as JSON: the subset of YAML that skills and
//! agents write. Block mappings and sequences by indentation, `- key: value` items, quoted,
//! plain and `|` / `>` scalars, and flow lists of scalars.

use serde_json::{Map, Value};

use crate::task::unquote;

/// The block under the top-level `key:` of `header`, the lines of a frontmatter; `None` when
/// the key is absent or holds no block.
pub(crate) fn nested(header: &[&str], key: &str) -> Option<Value> {
    let start = header.iter().position(|line| {
        line.split_once(':')
            .is_some_and(|(name, rest)| name == key && rest.trim().is_empty())
    })?;
    let lines = header[start + 1..]
        .iter()
        .take_while(|line| line.trim().is_empty() || line.starts_with([' ', '\t', '-']))
        .filter_map(|line| Line::of(line))
        .collect::<Vec<_>>();
    let first = lines.first()?;
    let mut at = 0;
    Some(block(&lines, &mut at, first.indent))
}

/// A line that says something: its indentation and its text, comments cut.
#[derive(Debug, Clone)]
struct Line {
    indent: usize,
    text: String,
}

impl Line {
    fn of(line: &str) -> Option<Self> {
        let text = line.trim_start();
        if text.is_empty() || text.starts_with('#') {
            return None;
        }
        Some(Self {
            indent: line.len() - text.len(),
            text: text.trim_end().to_owned(),
        })
    }

    fn is_item(&self) -> bool {
        self.text == "-" || self.text.starts_with("- ")
    }
}

/// The mapping or sequence whose entries start at `indent`.
fn block(lines: &[Line], at: &mut usize, indent: usize) -> Value {
    match lines.get(*at) {
        Some(line) if line.is_item() => sequence(lines, at, indent),
        Some(_) => mapping(lines, at, indent),
        None => Value::Null,
    }
}

fn sequence(lines: &[Line], at: &mut usize, indent: usize) -> Value {
    let mut items = Vec::new();
    while let Some(line) = lines.get(*at) {
        if line.indent != indent || !line.is_item() {
            break;
        }
        let rest = line.text[1..].trim_start();
        if rest.is_empty() {
            *at += 1;
            items.push(child(lines, at, indent));
        } else if key_value(rest).is_some() {
            // `- key: value`: a mapping whose keys line up with the first one.
            let inner = indent + (line.text.len() - rest.len());
            let mut local = lines[*at..].to_vec();
            local[0] = Line {
                indent: inner,
                text: rest.to_owned(),
            };
            let mut here = 0;
            items.push(mapping(&local, &mut here, inner));
            *at += here;
        } else {
            *at += 1;
            items.push(scalar(rest));
        }
    }
    Value::Array(items)
}

fn mapping(lines: &[Line], at: &mut usize, indent: usize) -> Value {
    let mut map = Map::new();
    while let Some(line) = lines.get(*at) {
        if line.indent != indent || line.is_item() {
            break;
        }
        let Some((key, value)) = key_value(&line.text) else {
            *at += 1;
            continue;
        };
        *at += 1;
        let value = match value {
            "" => child(lines, at, indent),
            block @ ("|" | "|-" | ">" | ">-") => folded(lines, at, indent, block),
            value => scalar(value),
        };
        map.insert(unquote(key), value);
    }
    Value::Object(map)
}

/// What a key or an item with nothing after it holds: the block below it, or a sequence at its
/// own indentation (`key:` then `- item`).
fn child(lines: &[Line], at: &mut usize, indent: usize) -> Value {
    match lines.get(*at) {
        Some(next) if next.indent > indent => block(lines, at, next.indent),
        Some(next) if next.indent == indent && next.is_item() => sequence(lines, at, indent),
        _ => Value::Null,
    }
}

/// A `|` (lines kept) or `>` (lines joined) scalar: the lines below, deeper than its key.
fn folded(lines: &[Line], at: &mut usize, indent: usize, style: &str) -> Value {
    let mut parts = Vec::new();
    while let Some(line) = lines.get(*at).filter(|line| line.indent > indent) {
        parts.push(line.text.clone());
        *at += 1;
    }
    let separator = if style.starts_with('|') { "\n" } else { " " };
    let mut text = parts.join(separator);
    if !style.ends_with('-') && style.starts_with('|') {
        text.push('\n');
    }
    Value::String(text)
}

/// `key: value` or `key:`, with a plain or quoted key.
fn key_value(text: &str) -> Option<(&str, &str)> {
    let end = match text.chars().next()? {
        quote @ ('"' | '\'') => text[1..].find(quote)? + 2,
        _ => 0,
    };
    let colon = end + text[end..].find(':')?;
    let rest = &text[colon + 1..];
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    Some((text[..colon].trim(), rest.trim()))
}

fn scalar(text: &str) -> Value {
    let text = match text.starts_with(['"', '\'']) {
        true => text,
        // A comment after a plain value.
        false => text.split(" #").next().unwrap_or(text).trim(),
    };
    if let Some(inner) = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        return Value::Array(
            inner
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(scalar)
                .collect(),
        );
    }
    if text.starts_with(['"', '\'']) {
        return Value::String(unquote(text));
    }
    match text {
        "{}" => Value::Object(Map::new()),
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        "null" | "~" => Value::Null,
        _ => text
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| text.parse::<f64>().map(Value::from))
            .unwrap_or_else(|_| Value::String(text.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::nested;

    #[test]
    fn the_hooks_of_a_frontmatter_read_as_their_json() {
        let header = r#"name: checker
description: Checks
hooks:
  PreToolUse:
    - matcher: "Bash"
      hooks:
        - type: command
          command: "./scripts/check.sh $1"
          timeout: 30
          once: true
  Stop:
  - hooks:
    - type: prompt
      prompt: |
        Is the work done?
        Answer.
      statusMessage: 'Judging: done'
      if: Bash(git *)
model: sonnet"#;
        let lines = header.lines().collect::<Vec<_>>();
        assert_eq!(
            nested(&lines, "hooks"),
            Some(json!({
                "PreToolUse": [{"matcher": "Bash", "hooks": [{
                    "type": "command",
                    "command": "./scripts/check.sh $1",
                    "timeout": 30,
                    "once": true,
                }]}],
                "Stop": [{"hooks": [{
                    "type": "prompt",
                    "prompt": "Is the work done?\nAnswer.\n",
                    "statusMessage": "Judging: done",
                    "if": "Bash(git *)",
                }]}],
            }))
        );
        assert_eq!(nested(&lines, "model"), None);
        assert_eq!(nested(&lines, "tools"), None);
    }
}

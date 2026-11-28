//! Repair of the tool-call arguments small models get wrong.
//!
//! A model that is not tuned for function calling writes the arguments as almost-JSON: inside a
//! code fence, with single quotes, a trailing comma, a raw newline in a string, Python's `True`,
//! or cut short by the token limit. The repair is a single pass that rewrites those into JSON; it
//! never invents a value, and what it cannot read is reported so that the caller can say so.

use serde_json::{Map, Value};

/// The arguments of a tool call as an object. An empty text is an empty object; `None` when the
/// text cannot be read even after repair.
pub(crate) fn parse_arguments(text: &str) -> Option<Value> {
    parse(text, 0)
}

fn parse(text: &str, depth: u8) -> Option<Value> {
    let text = strip_fence(text.trim());
    if text.is_empty() {
        return Some(Value::Object(Map::new()));
    }
    let value = serde_json::from_str(text).ok().or_else(|| {
        // Prose around the object: from the first brace on.
        let start = text.find('{')?;
        serde_json::from_str(&normalize(&text[start..])).ok()
    })?;
    match value {
        Value::Object(_) => Some(value),
        Value::Null => Some(Value::Object(Map::new())),
        // A string that holds the JSON: the arguments were encoded twice.
        Value::String(inner) if depth == 0 => parse(&inner, depth + 1),
        _ => None,
    }
}

fn strip_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let rest = rest.split_once('\n').map_or(rest, |(_, body)| body);
    rest.trim_end().trim_end_matches("```").trim()
}

/// Rewrites almost-JSON into JSON, and closes what the end of the text left open.
fn normalize(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    let mut closers: Vec<char> = Vec::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(open) = quote {
            if escaped {
                escaped = false;
                // `\'` is not a JSON escape.
                match ch {
                    '\'' => out.push('\''),
                    _ => {
                        out.push('\\');
                        out.push(ch);
                    }
                }
                continue;
            }
            match ch {
                '\\' => escaped = true,
                _ if ch == open => {
                    out.push('"');
                    quote = None;
                }
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                _ if ch < ' ' => out.push_str(&format!("\\u{:04x}", ch as u32)),
                _ => out.push(ch),
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                out.push('"');
            }
            '{' | '[' => {
                closers.push(if ch == '{' { '}' } else { ']' });
                out.push(ch);
            }
            '}' | ']' => {
                drop_trailing_comma(&mut out);
                closers.pop();
                out.push(ch);
            }
            _ if ch.is_alphabetic() || ch == '_' => {
                let mut word = String::from(ch);
                while let Some(next) = chars.next_if(|c| c.is_alphanumeric() || *c == '_') {
                    word.push(next);
                }
                let is_key = chars.clone().find(|c| !c.is_whitespace()) == Some(':');
                match (word.as_str(), is_key) {
                    (_, true) => out.push_str(&format!("\"{word}\"")),
                    ("True" | "true", _) => out.push_str("true"),
                    ("False" | "false", _) => out.push_str("false"),
                    ("None" | "null" | "Null", _) => out.push_str("null"),
                    _ => out.push_str(&format!("\"{word}\"")),
                }
            }
            _ => out.push(ch),
        }
    }
    if quote.is_some() {
        out.push('"');
    }
    // A text cut after a comma, or after a key: leave out what has no value.
    drop_trailing_comma(&mut out);
    if out.trim_end().ends_with(':') {
        out.push_str(" null");
    }
    while let Some(closer) = closers.pop() {
        out.push(closer);
    }
    out
}

fn drop_trailing_comma(out: &mut String) {
    let kept = out.trim_end().len();
    if out[..kept].ends_with(',') {
        out.truncate(kept - 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn repaired(text: &str) -> Option<Value> {
        parse_arguments(text)
    }

    #[test]
    fn valid_json_and_empty_arguments_pass_through() {
        assert_eq!(
            repaired(r#"{"city":"Paris","n":2}"#),
            Some(json!({"city": "Paris", "n": 2}))
        );
        assert_eq!(repaired(""), Some(json!({})));
        assert_eq!(repaired("  null "), Some(json!({})));
    }

    #[test]
    fn a_code_fence_and_prose_are_stripped() {
        let fenced = "```json\n{\"path\": \"a.rs\"}\n```";
        assert_eq!(repaired(fenced), Some(json!({"path": "a.rs"})));
        let prose = "Sure! {\"path\": \"a.rs\"}";
        assert_eq!(repaired(prose), Some(json!({"path": "a.rs"})));
    }

    #[test]
    fn arguments_encoded_twice_are_decoded() {
        assert_eq!(
            repaired(r#""{\"path\":\"a.rs\"}""#),
            Some(json!({"path": "a.rs"}))
        );
    }

    #[test]
    fn python_flavoured_json_is_read() {
        assert_eq!(
            repaired("{'path': 'a.rs', 'force': True, 'mode': None, 'tags': ['x', 'y',],}"),
            Some(json!({"path": "a.rs", "force": true, "mode": null, "tags": ["x", "y"]}))
        );
        assert_eq!(
            repaired("{path: \"a.rs\", n: 3}"),
            Some(json!({"path": "a.rs", "n": 3}))
        );
    }

    #[test]
    fn raw_newlines_and_quotes_inside_a_string_are_escaped() {
        assert_eq!(
            repaired("{\"content\": \"line 1\nline 2\t\\\"end\\\"\"}"),
            Some(json!({"content": "line 1\nline 2\t\"end\""}))
        );
        assert_eq!(
            repaired("{'text': 'it\\'s \"fine\"'}"),
            Some(json!({"text": "it's \"fine\""}))
        );
    }

    #[test]
    fn a_text_cut_short_is_closed() {
        assert_eq!(
            repaired(r#"{"path": "a.rs", "edits": [{"old": "x", "new": "y"#),
            Some(json!({"path": "a.rs", "edits": [{"old": "x", "new": "y"}]}))
        );
        assert_eq!(
            repaired(r#"{"path": "a.rs","#),
            Some(json!({"path": "a.rs"}))
        );
        assert_eq!(repaired(r#"{"path":"#), Some(json!({"path": null})));
    }

    #[test]
    fn what_is_not_an_object_is_reported() {
        assert_eq!(repaired("[1, 2]"), None);
        assert_eq!(repaired("not json at all"), None);
        assert_eq!(repaired("42"), None);
    }
}

//! Sets one value of a JSONC document and leaves the rest of the text as it was: the comments,
//! the trailing commas and the layout stay. Only the span of the value, or the place a new key goes,
//! is touched.

use std::fmt;
use std::ops::Range;

use serde_json::Value;

use crate::jsonc;

/// Why a document could not be edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    /// The text is not a JSONC object that this editor can read.
    Syntax,
    /// The key at the end of this path holds something that is not an object.
    NotAnObject(String),
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax => f.write_str("the text is not a JSONC object"),
            Self::NotAnObject(path) => write!(f, "`{path}` is not an object"),
        }
    }
}

/// A key of an object and where its value sits in the text.
struct Member {
    key: String,
    /// Where the key starts, quote included.
    key_start: usize,
    value: Range<usize>,
}

/// An object found in the text: its braces and its members.
struct Object {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

/// A change of the text: the bytes of `range` become `text`.
struct Edit {
    range: Range<usize>,
    text: String,
}

/// Reads the structure of a JSONC text without building it: only positions.
struct Scanner<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str, at: usize) -> Self {
        Self { text, at }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn skip_trivia(&mut self) {
        loop {
            match self.peek() {
                Some(byte) if byte.is_ascii_whitespace() => self.at += 1,
                Some(b'/') if self.text[self.at..].starts_with("//") => {
                    self.at += self.text[self.at..]
                        .find('\n')
                        .unwrap_or(self.text.len() - self.at);
                }
                Some(b'/') if self.text[self.at..].starts_with("/*") => {
                    self.at = self.text[self.at + 2..]
                        .find("*/")
                        .map_or(self.text.len(), |end| self.at + 2 + end + 2);
                }
                _ => return,
            }
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), EditError> {
        if self.peek() == Some(byte) {
            self.at += 1;
            Ok(())
        } else {
            Err(EditError::Syntax)
        }
    }

    /// The span of the string at the cursor, quotes included.
    fn string(&mut self) -> Result<Range<usize>, EditError> {
        let start = self.at;
        self.expect(b'"')?;
        loop {
            match self.peek().ok_or(EditError::Syntax)? {
                b'\\' => self.at += 2,
                b'"' => {
                    self.at += 1;
                    return Ok(start..self.at);
                }
                _ => self.at += 1,
            }
        }
    }

    /// Moves past the value at the cursor.
    fn skip_value(&mut self) -> Result<(), EditError> {
        match self.peek().ok_or(EditError::Syntax)? {
            b'{' => {
                self.object()?;
            }
            b'[' => {
                self.at += 1;
                loop {
                    self.skip_trivia();
                    if self.peek() == Some(b']') {
                        self.at += 1;
                        return Ok(());
                    }
                    self.skip_value()?;
                    self.skip_trivia();
                    if self.peek() == Some(b',') {
                        self.at += 1;
                    }
                }
            }
            b'"' => {
                self.string()?;
            }
            _ => {
                while let Some(byte) = self.peek() {
                    if byte.is_ascii_whitespace() || matches!(byte, b',' | b'}' | b']' | b'/') {
                        break;
                    }
                    self.at += 1;
                }
            }
        }
        Ok(())
    }

    /// The object at the cursor.
    fn object(&mut self) -> Result<Object, EditError> {
        let open = self.at;
        self.expect(b'{')?;
        let mut members = Vec::new();
        loop {
            self.skip_trivia();
            if self.peek() == Some(b'}') {
                let close = self.at;
                self.at += 1;
                return Ok(Object {
                    open,
                    close,
                    members,
                });
            }
            let key_start = self.at;
            let quoted = self.string()?;
            let key = serde_json::from_str(&self.text[quoted]).map_err(|_| EditError::Syntax)?;
            self.skip_trivia();
            self.expect(b':')?;
            self.skip_trivia();
            let start = self.at;
            self.skip_value()?;
            members.push(Member {
                key,
                key_start,
                value: start..self.at,
            });
            self.skip_trivia();
            if self.peek() == Some(b',') {
                self.at += 1;
            }
        }
    }
}

/// A JSONC text, edited in place.
pub struct Document {
    text: String,
}

impl Document {
    pub fn new(text: String) -> Self {
        Self { text }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Puts `value` at `path` (keys, from the root), creating the objects it needs. Everything
    /// else in the text stays where it was. The text is left untouched on an error.
    ///
    /// # Errors
    /// The text is not a JSONC object, or a key on the way holds something else than an object.
    pub fn set(&mut self, path: &[&str], value: &Value) -> Result<(), EditError> {
        let edits = self.plan(path, value)?;
        let mut text = self.text.clone();
        let mut edits = edits;
        edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
        for edit in edits {
            text.replace_range(edit.range, &edit.text);
        }
        let parsed: Value =
            serde_json::from_str(&jsonc::to_json(&text)).map_err(|_| EditError::Syntax)?;
        let found = path.iter().try_fold(&parsed, |at, key| at.get(key));
        if found != Some(value) {
            return Err(EditError::Syntax);
        }
        self.text = text;
        Ok(())
    }

    /// Takes the key at `path` out, with its value and its comma, and its line when it stood
    /// alone on it. Whether there was one; the text is left untouched on an error.
    ///
    /// # Errors
    /// The text is not a JSONC object.
    pub fn remove(&mut self, path: &[&str]) -> Result<bool, EditError> {
        let (last, parents) = path.split_last().ok_or(EditError::Syntax)?;
        let mut scanner = Scanner::new(&self.text, 0);
        scanner.skip_trivia();
        match scanner.peek() {
            None => return Ok(false),
            Some(b'{') => {}
            Some(_) => return Err(EditError::Syntax),
        }
        let mut object = scanner.object()?;
        for key in parents {
            let Some(member) = object.members.iter().rev().find(|m| m.key == *key) else {
                return Ok(false);
            };
            let mut inner = Scanner::new(&self.text, member.value.start);
            if inner.peek() != Some(b'{') {
                return Ok(false);
            }
            object = inner.object()?;
        }
        let Some(member) = object.members.iter().rev().find(|m| m.key == *last) else {
            return Ok(false);
        };
        let bytes = self.text.as_bytes();
        let mut end = member.value.end;
        let mut after = end;
        while matches!(bytes.get(after), Some(b' ' | b'\t')) {
            after += 1;
        }
        if bytes.get(after) == Some(&b',') {
            end = after + 1;
        }
        let start = member.key_start;
        let line_start = self.text[..start].rfind('\n').map_or(0, |at| at + 1);
        let line_end = self.text[end..].find('\n').map(|at| end + at);
        let alone = self.text[line_start..start].trim().is_empty()
            && line_end.is_some_and(|line_end| self.text[end..line_end].trim().is_empty());
        let range = match (alone, line_end) {
            (true, Some(line_end)) => line_start..line_end + 1,
            _ => start..end,
        };
        let mut text = self.text.clone();
        text.replace_range(range, "");
        let parsed: Value =
            serde_json::from_str(&jsonc::to_json(&text)).map_err(|_| EditError::Syntax)?;
        if path
            .iter()
            .try_fold(&parsed, |at, key| at.get(key))
            .is_some()
        {
            return Err(EditError::Syntax);
        }
        self.text = text;
        Ok(true)
    }

    fn plan(&self, path: &[&str], value: &Value) -> Result<Vec<Edit>, EditError> {
        let mut scanner = Scanner::new(&self.text, 0);
        scanner.skip_trivia();
        if scanner.peek().is_none() {
            let mut text = String::new();
            if !self.text.is_empty() && !self.text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&render(path, value, ""));
            text.push('\n');
            let end = self.text.len();
            return Ok(vec![Edit {
                range: end..end,
                text,
            }]);
        }
        if scanner.peek() != Some(b'{') {
            return Err(EditError::NotAnObject(String::new()));
        }
        let root = scanner.object()?;
        self.plan_in(&root, "", path, value)
    }

    /// The edits that put `value` at `path` below `object`, which sits under `parents`.
    fn plan_in(
        &self,
        object: &Object,
        parents: &str,
        path: &[&str],
        value: &Value,
    ) -> Result<Vec<Edit>, EditError> {
        let (key, rest) = path.split_first().ok_or(EditError::Syntax)?;
        let base = self.line_indent(object.open);
        if let Some(member) = object
            .members
            .iter()
            .rev()
            .find(|member| member.key == *key)
        {
            if rest.is_empty() {
                return Ok(vec![Edit {
                    range: member.value.clone(),
                    text: json(value),
                }]);
            }
            let here = join(parents, key);
            let mut scanner = Scanner::new(&self.text, member.value.start);
            if scanner.peek() != Some(b'{') {
                return Err(EditError::NotAnObject(here));
            }
            let inner = scanner.object()?;
            return self.plan_in(&inner, &here, rest, value);
        }

        let indent = self.member_indent(object, &base);
        let entry = format!(
            "{}: {}",
            json(&Value::from(*key)),
            render(rest, value, &indent)
        );
        let mut edits = Vec::new();
        match object.members.last() {
            None => {
                let inner = &self.text[object.open + 1..object.close];
                if inner.trim().is_empty() {
                    edits.push(Edit {
                        range: object.open + 1..object.close,
                        text: format!("\n{indent}{entry}\n{base}"),
                    });
                } else {
                    edits.push(Edit {
                        range: object.open + 1..object.open + 1,
                        text: format!("\n{indent}{entry}"),
                    });
                }
            }
            Some(last) => {
                let mut scanner = Scanner::new(&self.text, last.value.end);
                scanner.skip_trivia();
                let comma = (scanner.peek() == Some(b',')).then_some(scanner.at);
                let after = comma.map_or(last.value.end, |at| at + 1);
                let anchor = self.past_line_comment(after);
                let tail = if comma.is_some() { "," } else { "" };
                // Applied in this order: when both edits sit at the same offset, the comma, which
                // comes second, ends up before the entry.
                edits.push(Edit {
                    range: anchor..anchor,
                    text: format!("\n{indent}{entry}{tail}"),
                });
                if comma.is_none() {
                    edits.push(Edit {
                        range: last.value.end..last.value.end,
                        text: ",".to_owned(),
                    });
                }
            }
        }
        Ok(edits)
    }

    /// The end of the `//` comment that follows `at` on its line, else `at`.
    fn past_line_comment(&self, at: usize) -> usize {
        let rest = &self.text[at..];
        let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        if rest[spaces..].starts_with("//") {
            let line = rest.find('\n').unwrap_or(rest.len());
            at + rest[..line].trim_end_matches('\r').len()
        } else {
            at
        }
    }

    /// The whitespace that starts the line `at` is on.
    fn line_indent(&self, at: usize) -> String {
        let start = self.text[..at].rfind('\n').map_or(0, |newline| newline + 1);
        self.text[start..at]
            .chars()
            .take_while(|ch| *ch == ' ' || *ch == '\t')
            .collect()
    }

    /// The indent of the keys of `object`: the one of its first key when that key starts its
    /// line, else two spaces more than the line of the brace.
    fn member_indent(&self, object: &Object, base: &str) -> String {
        if let Some(first) = object.members.first() {
            let start = self.text[..first.key_start]
                .rfind('\n')
                .map_or(0, |newline| newline + 1);
            let before = &self.text[start..first.key_start];
            if before.chars().all(|ch| ch == ' ' || ch == '\t') {
                return before.to_owned();
            }
        }
        format!("{base}  ")
    }
}

fn join(parents: &str, key: &str) -> String {
    if parents.is_empty() {
        key.to_owned()
    } else {
        format!("{parents}.{key}")
    }
}

fn json(value: &Value) -> String {
    serde_json::to_string(value).expect("a JSON value serializes")
}

/// `value` under the keys of `path`, as objects of one key each, laid out below `indent`. With no
/// key left it is the value alone.
fn render(path: &[&str], value: &Value, indent: &str) -> String {
    match path.split_first() {
        None => json(value),
        Some((key, rest)) => {
            let inner = format!("{indent}  ");
            format!(
                "{{\n{inner}{}: {}\n{indent}}}",
                json(&Value::from(*key)),
                render(rest, value, &inner)
            )
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_key_is_removed_with_its_line_and_the_rest_stays() {
        let mut document = Document::new(
            "{\n  // mine\n  \"model\": \"opus\",\n  \"lang\": \"fr\", // français\n  \"objectives\": { \"a\": { \"maxBudgetUsd\": 3 } }\n}\n"
                .to_owned(),
        );
        assert_eq!(document.remove(&["model"]), Ok(true));
        assert_eq!(
            document.remove(&["objectives", "a", "maxBudgetUsd"]),
            Ok(true)
        );
        assert_eq!(document.remove(&["absent"]), Ok(false));
        assert_eq!(
            document.text(),
            "{\n  // mine\n  \"lang\": \"fr\", // français\n  \"objectives\": { \"a\": {  } }\n}\n"
        );
        let mut last = Document::new("{ \"a\": 1, \"b\": 2 }".to_owned());
        assert_eq!(last.remove(&["b"]), Ok(true));
        assert_eq!(last.text(), "{ \"a\": 1,  }");
    }

    use serde_json::json;

    use super::*;

    fn edited(text: &str, path: &[&str], value: Value) -> String {
        let mut document = Document::new(text.to_owned());
        document.set(path, &value).unwrap();
        document.text().to_owned()
    }

    fn parsed(text: &str) -> Value {
        serde_json::from_str(&jsonc::to_json(text)).unwrap()
    }

    #[test]
    fn a_new_document_gets_the_key() {
        let text = edited("", &["account"], json!("max"));
        assert_eq!(text, "{\n  \"account\": \"max\"\n}\n");
        let text = edited("// mine\n", &["account"], json!("max"));
        assert!(text.starts_with("// mine\n{"), "{text}");
        assert_eq!(parsed(&text), json!({ "account": "max" }));
    }

    #[test]
    fn replacing_a_value_keeps_every_comment_and_the_layout() {
        let before = "{\n  // who pays\n  \"account\": \"old\", /* kept */\n  \"other\": [1, 2,], // tail\n}\n";
        let after = edited(before, &["account"], json!("max"));
        assert_eq!(
            after,
            "{\n  // who pays\n  \"account\": \"max\", /* kept */\n  \"other\": [1, 2,], // tail\n}\n"
        );
    }

    #[test]
    fn a_new_key_goes_after_the_last_one_with_its_comment_and_comma_style() {
        let with_comma = "{\n  \"a\": 1, // one\n}\n";
        assert_eq!(
            edited(with_comma, &["b"], json!(2)),
            "{\n  \"a\": 1, // one\n  \"b\": 2,\n}\n"
        );
        let without = "{\n  \"a\": 1 // one\n}\n";
        assert_eq!(
            edited(without, &["b"], json!(2)),
            "{\n  \"a\": 1, // one\n  \"b\": 2\n}\n"
        );
    }

    #[test]
    fn an_empty_object_is_filled_and_nested_keys_create_their_objects() {
        assert_eq!(edited("{}", &["a"], json!(1)), "{\n  \"a\": 1\n}");
        let text = edited(
            "{\n  \"account\": \"x\"\n}",
            &["objectives", "42", "account"],
            json!("max"),
        );
        assert_eq!(
            parsed(&text),
            json!({ "account": "x", "objectives": { "42": { "account": "max" } } })
        );
        assert!(text.contains("\"account\": \"x\","), "{text}");
    }

    #[test]
    fn a_nested_key_is_set_inside_the_existing_object() {
        let before = "{\n  \"objectives\": {\n    // the first\n    \"42\": { \"account\": \"a\" },\n  },\n}\n";
        let text = edited(before, &["objectives", "42", "account"], json!("b"));
        assert_eq!(
            text,
            "{\n  \"objectives\": {\n    // the first\n    \"42\": { \"account\": \"b\" },\n  },\n}\n"
        );
        let text = edited(before, &["objectives", "7", "account"], json!("c"));
        assert!(text.contains("// the first"), "{text}");
        assert_eq!(
            parsed(&text),
            json!({ "objectives": { "42": { "account": "a" }, "7": { "account": "c" } } })
        );
    }

    #[test]
    fn a_key_with_special_characters_is_written_escaped() {
        let text = edited("{}", &["a\"b"], json!(1));
        assert_eq!(parsed(&text), json!({ "a\"b": 1 }));
    }

    #[test]
    fn what_is_not_an_object_is_refused_and_the_text_stays() {
        let mut document = Document::new("[1]".to_owned());
        assert!(document.set(&["a"], &json!(1)).is_err());
        assert_eq!(document.text(), "[1]");

        let mut document = Document::new("{ \"a\": 1 }".to_owned());
        assert_eq!(
            document.set(&["a", "b"], &json!(1)),
            Err(EditError::NotAnObject("a".into()))
        );
        assert_eq!(document.text(), "{ \"a\": 1 }");
    }
}

//! The text an edit call proposes to write, which a person may rewrite in their editor before
//! allowing the call ([`Answer::Edited`](crate::Answer::Edited)).

use serde_json::Value;

/// What an `Edit` or a `Write` call proposes to write, with the input it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    input: Value,
    /// The field of the input that holds the text.
    field: &'static str,
    path: String,
    text: String,
}

impl Proposal {
    /// The proposal of the call `name` with `input`; `None` for a call that writes no text of
    /// its own (a `MultiEdit` has several).
    pub fn of(name: &str, input: &Value) -> Option<Self> {
        let field = match name {
            "Edit" => "new_string",
            "Write" => "content",
            _ => return None,
        };
        let path = input.get("file_path")?.as_str()?.to_owned();
        let text = input.get(field)?.as_str()?.to_owned();
        Some(Self {
            input: input.clone(),
            field,
            path,
            text,
        })
    }

    /// The file the call writes.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The text the call proposes.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The input of the call with `text` in place of the proposed one: what
    /// [`Answer::Edited`](crate::Answer::Edited) carries.
    pub fn rewritten(&self, text: String) -> Value {
        let mut input = self.input.clone();
        input[self.field] = Value::String(text);
        input
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_edit_or_a_write_proposes_its_text_and_takes_another_in_its_place() {
        let edit = json!({"file_path": "a.rs", "old_string": "x", "new_string": "y"});
        let proposal = Proposal::of("Edit", &edit).unwrap();
        assert_eq!((proposal.path(), proposal.text()), ("a.rs", "y"));
        assert_eq!(
            proposal.rewritten("z".into()),
            json!({"file_path": "a.rs", "old_string": "x", "new_string": "z"})
        );
        let write = json!({"file_path": "b.rs", "content": "fn b() {}"});
        assert_eq!(Proposal::of("Write", &write).unwrap().text(), "fn b() {}");
        assert_eq!(Proposal::of("Bash", &json!({"command": "ls"})), None);
        assert_eq!(Proposal::of("Edit", &json!({"file_path": "a.rs"})), None);
    }
}

//! JSONC to JSON: the comments and the trailing commas go, in one pass over the text.

/// Removes `//` and `/* */` comments and the commas before a closing bracket, outside strings.
/// A line comment leaves its newline; a block comment becomes one space, so that the positions of
/// the parser's errors stay close to the file's.
pub(crate) fn to_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    // Where the last comma sits in `out`, while only whitespace has followed it.
    let mut comma = None;
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                comma = None;
                out.push(ch);
                while let Some(inner) = chars.next() {
                    out.push(inner);
                    if inner == '\\' {
                        out.extend(chars.next());
                    } else if inner == '"' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                while chars.next_if(|next| *next != '\n').is_some() {}
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = None;
                for next in chars.by_ref() {
                    if previous == Some('*') && next == '/' {
                        break;
                    }
                    previous = Some(next);
                }
                out.push(' ');
            }
            ',' => {
                comma = Some(out.len());
                out.push(ch);
            }
            '}' | ']' => {
                if let Some(at) = comma.take() {
                    out.remove(at);
                }
                out.push(ch);
            }
            _ if ch.is_whitespace() => out.push(ch),
            _ => {
                comma = None;
                out.push(ch);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_trailing_commas_are_dropped_but_not_inside_strings() {
        let text = r#"{
            // the account
            "account": "ultra", /* block */
            "note": "a // b, /* c */ \" d",
            "list": [1, 2,],
        }"#;
        let value: serde_json::Value = serde_json::from_str(&to_json(text)).unwrap();
        assert_eq!(value["account"], "ultra");
        assert_eq!(value["note"], "a // b, /* c */ \" d");
        assert_eq!(value["list"], serde_json::json!([1, 2]));
    }

    #[test]
    fn a_comma_followed_by_a_comment_then_a_bracket_is_trailing() {
        assert_eq!(to_json("[1, // last\n]"), "[1 \n]");
        assert_eq!(to_json("[1,/* last */]"), "[1 ]");
        assert_eq!(to_json("[1,,]"), "[1,]");
    }

    #[test]
    fn an_unterminated_comment_or_string_runs_to_the_end() {
        assert_eq!(to_json("1 /* open"), "1  ");
        assert_eq!(to_json("\"open, }"), "\"open, }");
    }
}

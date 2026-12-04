//! Colours code: the blocks of an answer between fences, and the lines of an edit by the extension
//! of its file. A light scanner per family of languages (keywords, strings, comments, numbers), a
//! line at a time: no grammar to load, nothing that slows the screen. The colours are the roles of
//! the theme, so a colour-blind or high-contrast theme colours code as it colours the rest.

use ratatui::style::Color;

use crate::theme::Theme;

/// What sets a language apart for the scanner.
#[derive(Debug, PartialEq, Eq)]
pub struct Grammar {
    keywords: &'static [&'static str],
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
}

const C_BLOCK: Option<(&str, &str)> = Some(("/*", "*/"));

const RUST: Grammar = Grammar {
    keywords: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait",
        "true", "type", "unsafe", "use", "where", "while",
    ],
    line_comments: &["//"],
    block_comment: C_BLOCK,
    quotes: &['"'],
};

const C_LIKE: Grammar = Grammar {
    keywords: &[
        "abstract",
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "default",
        "defer",
        "delete",
        "do",
        "else",
        "enum",
        "export",
        "extends",
        "false",
        "final",
        "finally",
        "fn",
        "for",
        "from",
        "fun",
        "func",
        "function",
        "go",
        "if",
        "implements",
        "import",
        "in",
        "instanceof",
        "interface",
        "let",
        "map",
        "namespace",
        "new",
        "nil",
        "null",
        "override",
        "package",
        "private",
        "protected",
        "public",
        "range",
        "return",
        "select",
        "static",
        "struct",
        "switch",
        "this",
        "throw",
        "throws",
        "true",
        "try",
        "type",
        "typeof",
        "undefined",
        "val",
        "var",
        "void",
        "while",
        "yield",
    ],
    line_comments: &["//"],
    block_comment: C_BLOCK,
    quotes: &['"', '\'', '`'],
};

const C: Grammar = Grammar {
    keywords: &[
        "auto",
        "bool",
        "break",
        "case",
        "char",
        "class",
        "const",
        "continue",
        "default",
        "delete",
        "do",
        "double",
        "else",
        "enum",
        "extern",
        "false",
        "float",
        "for",
        "if",
        "include",
        "define",
        "inline",
        "int",
        "long",
        "namespace",
        "new",
        "nullptr",
        "private",
        "public",
        "return",
        "short",
        "signed",
        "sizeof",
        "static",
        "struct",
        "switch",
        "template",
        "this",
        "true",
        "typedef",
        "union",
        "unsigned",
        "using",
        "virtual",
        "void",
        "while",
    ],
    line_comments: &["//"],
    block_comment: C_BLOCK,
    quotes: &['"', '\''],
};

const PYTHON: Grammar = Grammar {
    keywords: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
        "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "self",
        "True", "try", "while", "with", "yield",
    ],
    line_comments: &["#"],
    block_comment: None,
    quotes: &['"', '\''],
};

const SHELL: Grammar = Grammar {
    keywords: &[
        "case", "do", "done", "echo", "elif", "else", "esac", "exit", "export", "fi", "for",
        "function", "if", "in", "local", "return", "set", "then", "until", "while",
    ],
    line_comments: &["#"],
    block_comment: None,
    quotes: &['"', '\''],
};

const RUBY: Grammar = Grammar {
    keywords: &[
        "begin", "class", "def", "do", "else", "elsif", "end", "ensure", "false", "if", "module",
        "nil", "require", "rescue", "return", "self", "true", "unless", "until", "while", "yield",
    ],
    line_comments: &["#"],
    block_comment: None,
    quotes: &['"', '\''],
};

const SQL: Grammar = Grammar {
    keywords: &[
        "add",
        "alter",
        "and",
        "as",
        "asc",
        "by",
        "create",
        "delete",
        "desc",
        "distinct",
        "drop",
        "from",
        "group",
        "having",
        "in",
        "index",
        "insert",
        "into",
        "is",
        "join",
        "key",
        "left",
        "limit",
        "not",
        "null",
        "on",
        "or",
        "order",
        "primary",
        "references",
        "select",
        "set",
        "table",
        "update",
        "values",
        "where",
        "with",
    ],
    line_comments: &["--"],
    block_comment: C_BLOCK,
    quotes: &['\'', '"'],
};

/// JSON, TOML, YAML: no keywords but their constants, `#` comments where they have them.
const DATA: Grammar = Grammar {
    keywords: &["true", "false", "null"],
    line_comments: &["#"],
    block_comment: None,
    quotes: &['"', '\''],
};

const CSS: Grammar = Grammar {
    keywords: &["important", "media", "import"],
    line_comments: &[],
    block_comment: C_BLOCK,
    quotes: &['"', '\''],
};

impl Grammar {
    /// The language a fence names (```` ```rust ````), or the extension of a file.
    pub fn named(name: &str) -> Option<&'static Self> {
        let name = name.trim().to_ascii_lowercase();
        let name = name.split([' ', ',', '{']).next().unwrap_or_default();
        Some(match name {
            "rust" | "rs" => &RUST,
            "js" | "javascript" | "jsx" | "mjs" | "cjs" | "ts" | "typescript" | "tsx" | "go"
            | "golang" | "java" | "kotlin" | "kt" | "kts" | "swift" | "scala" | "dart" | "cs"
            | "csharp" | "php" => &C_LIKE,
            "c" | "h" | "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" | "objc" | "m" => &C,
            "python" | "py" | "pyi" => &PYTHON,
            "sh" | "bash" | "zsh" | "shell" | "console" | "fish" => &SHELL,
            "ruby" | "rb" => &RUBY,
            "sql" => &SQL,
            "json" | "jsonc" | "json5" | "toml" | "yaml" | "yml" => &DATA,
            "css" | "scss" | "less" => &CSS,
            _ => return None,
        })
    }

    /// The language of the file at `path`, by its extension.
    pub fn of_path(path: &str) -> Option<&'static Self> {
        let file = path.rsplit('/').next().unwrap_or(path);
        let (_, extension) = file.rsplit_once('.')?;
        Self::named(extension)
    }
}

/// Reads the lines of one block of code in order: a block comment goes on to the next line.
#[derive(Debug)]
pub struct Highlighter {
    grammar: &'static Grammar,
    in_comment: bool,
}

/// A run of text and the colour it takes, `None` for the plain text.
pub type Segment = (String, Option<Color>);

impl Highlighter {
    pub fn new(grammar: &'static Grammar) -> Self {
        Self {
            grammar,
            in_comment: false,
        }
    }

    /// The runs of `line`, coloured with the roles of `theme`.
    pub fn line(&mut self, line: &str, theme: Theme) -> Vec<Segment> {
        let grammar = self.grammar;
        let mut out: Vec<Segment> = Vec::new();
        let push = |out: &mut Vec<Segment>, text: &str, color: Option<Color>| {
            if text.is_empty() {
                return;
            }
            match out.last_mut() {
                Some((last, last_color)) if *last_color == color => last.push_str(text),
                _ => out.push((text.to_owned(), color)),
            }
        };
        let mut rest = line;
        while !rest.is_empty() {
            if self.in_comment {
                let close = grammar.block_comment.map_or("", |(_, close)| close);
                match rest.find(close).filter(|_| !close.is_empty()) {
                    Some(at) => {
                        push(&mut out, &rest[..at + close.len()], Some(theme.dim));
                        rest = &rest[at + close.len()..];
                        self.in_comment = false;
                    }
                    None => {
                        push(&mut out, rest, Some(theme.dim));
                        rest = "";
                    }
                }
                continue;
            }
            if grammar
                .line_comments
                .iter()
                .any(|start| rest.starts_with(start))
            {
                push(&mut out, rest, Some(theme.dim));
                break;
            }
            if let Some((open, _)) = grammar.block_comment
                && rest.starts_with(open)
            {
                push(&mut out, open, Some(theme.dim));
                rest = &rest[open.len()..];
                self.in_comment = true;
                continue;
            }
            let Some(first) = rest.chars().next() else {
                break;
            };
            if grammar.quotes.contains(&first) {
                let end = string_end(rest, first);
                push(&mut out, &rest[..end], Some(theme.ok));
                rest = &rest[end..];
            } else if first.is_ascii_digit() {
                let end = rest
                    .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '.' || ch == '_'))
                    .unwrap_or(rest.len());
                push(&mut out, &rest[..end], Some(theme.warn));
                rest = &rest[end..];
            } else if first.is_alphabetic() || first == '_' {
                let end = rest
                    .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                    .unwrap_or(rest.len());
                let word = &rest[..end];
                let keyword = grammar.keywords.contains(&word)
                    || (std::ptr::eq(grammar, &SQL)
                        && grammar
                            .keywords
                            .contains(&word.to_ascii_lowercase().as_str()));
                push(&mut out, word, keyword.then_some(theme.accent));
                rest = &rest[end..];
            } else {
                let end = first.len_utf8();
                push(&mut out, &rest[..end], None);
                rest = &rest[end..];
            }
        }
        out
    }
}

/// Where the string that opens `text` with `quote` ends: past its closing quote, or at the end
/// of the line.
fn string_end(text: &str, quote: char) -> usize {
    let mut escaped = false;
    for (at, ch) in text.char_indices().skip(1) {
        match ch {
            '\\' if !escaped => escaped = true,
            ch if ch == quote && !escaped => return at + ch.len_utf8(),
            _ => escaped = false,
        }
    }
    text.len()
}

/// The language of a fence line (```` ``` ```` or `~~~`) once it opens a block: `Some(info)`.
pub fn fence(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix("```")
        .or_else(|| trimmed.strip_prefix("~~~"))
        .map(str::trim)
}

/// Whether `CLAUDE_CODE_SYNTAX_HIGHLIGHT` turns the colouring off, as Claude Code reads it: a
/// value that says no.
pub fn disabled_by_env(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colours(grammar: &'static Grammar, lines: &[&str]) -> Vec<Vec<Segment>> {
        let mut highlighter = Highlighter::new(grammar);
        lines
            .iter()
            .map(|line| highlighter.line(line, Theme::default()))
            .collect()
    }

    #[test]
    fn keywords_strings_numbers_and_comments_take_their_roles() {
        let theme = Theme::default();
        let line = &colours(&RUST, &[r#"let x = "a\"b" + 42; // done"#])[0];
        assert_eq!(line[0], ("let".into(), Some(theme.accent)));
        assert!(line.contains(&(r#""a\"b""#.into(), Some(theme.ok))));
        assert!(line.contains(&("42".into(), Some(theme.warn))));
        assert_eq!(line.last().unwrap(), &("// done".into(), Some(theme.dim)));
        let text: String = line.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(text, r#"let x = "a\"b" + 42; // done"#);
    }

    #[test]
    fn a_block_comment_goes_on_to_the_next_lines() {
        let theme = Theme::default();
        let lines = colours(&C_LIKE, &["a /* one", "two", "three */ return"]);
        assert_eq!(lines[1], vec![("two".into(), Some(theme.dim))]);
        assert_eq!(lines[2][0], ("three */".into(), Some(theme.dim)));
        assert_eq!(
            lines[2].last().unwrap(),
            &("return".into(), Some(theme.accent))
        );
    }

    #[test]
    fn the_language_comes_from_the_fence_or_the_extension() {
        assert_eq!(Grammar::named("rust"), Some(&RUST));
        assert_eq!(Grammar::named("ts {title=x}"), Some(&C_LIKE));
        assert_eq!(Grammar::of_path("src/app.py"), Some(&PYTHON));
        assert_eq!(Grammar::of_path("Makefile"), None);
        assert_eq!(fence("  ```bash"), Some("bash"));
        assert_eq!(fence("```"), Some(""));
        assert_eq!(fence("text"), None);
    }

    #[test]
    fn a_value_that_says_no_turns_it_off() {
        assert!(disabled_by_env(Some("0")));
        assert!(disabled_by_env(Some("False")));
        assert!(!disabled_by_env(Some("1")));
        assert!(!disabled_by_env(None));
    }
}

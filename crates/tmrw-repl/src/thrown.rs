//! "Thrown at": the script's statements on an error's stack, quoted from the script itself.

/// The name the script is evaluated under, which its stack frames carry.
pub(crate) const SCRIPT_FILE: &str = "repl";

const NAME_CHARS: usize = 40;
const STATEMENT_CHARS: usize = 160;

/// The block that follows an error's message, empty when no frame points into the script.
pub(crate) fn thrown_at(stack: &str, code: &str) -> String {
    let lines: Vec<&str> = code.lines().collect();
    let mut quoted: Vec<String> = Vec::new();
    for frame in stack.lines().filter_map(Frame::parse) {
        let Some(statement) = frame.line.checked_sub(1).and_then(|i| lines.get(i)) else {
            continue;
        };
        let statement = statement.trim();
        if statement.is_empty() {
            continue;
        }
        let entry = format!(
            "  in {}: {}",
            cut(frame.function.unwrap_or("<anonymous>"), NAME_CHARS),
            cut(statement, STATEMENT_CHARS)
        );
        if quoted.last() != Some(&entry) {
            quoted.push(entry);
        }
    }
    if quoted.is_empty() {
        return String::new();
    }
    let mut out = vec![
        "Thrown at (statements quoted from the script as it ran, which is reformatted):".to_owned(),
    ];
    out.extend(quoted);
    out.join("\n")
}

struct Frame<'a> {
    function: Option<&'a str>,
    line: usize,
}

impl<'a> Frame<'a> {
    /// `at [async ][name (]repl:line:col[)]`, QuickJS's frame format.
    fn parse(text: &'a str) -> Option<Self> {
        let rest = text.trim().strip_prefix("at ")?;
        let rest = rest.strip_prefix("async ").unwrap_or(rest);
        let (function, location) = match rest.strip_suffix(')').and_then(|r| r.rsplit_once(" (")) {
            Some((name, location)) => (
                Some(name).filter(|n| !n.is_empty() && *n != "<eval>"),
                location,
            ),
            None => (None, rest),
        };
        let mut parts = location.rsplitn(3, ':');
        let _column = parts.next()?;
        let line = parts.next()?.parse().ok()?;
        (parts.next()? == SCRIPT_FILE).then_some(Self { function, line })
    }
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('\u{2026}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_the_script_lines_of_the_stack() {
        let code = "const a = 1\nfunction f() {\n  throw new Error('x')\n}\nf()";
        let stack = "    at f (repl:3:9)\n    at <eval> (repl:5:1)\n    at native\n";
        assert_eq!(
            thrown_at(stack, code),
            "Thrown at (statements quoted from the script as it ran, which is reformatted):\n  \
             in f: throw new Error('x')\n  in <anonymous>: f()"
        );
        assert_eq!(thrown_at("    at other (lib.js:1:1)", code), "");
    }
}

//! Splits a Bash command into the commands it runs (tree-sitter-bash), so that a rule is checked
//! against each of them and not against the whole text.

use tree_sitter::{Node, Parser};

use crate::readonly::ReadOnly;
use crate::wildcard::{has_wildcard, unescape, wildcard};

/// Longer commands exceed what Claude Code analyzes: they always need approval.
const MAX_LEN: usize = 10_000;

/// Variables an allow rule may see past: a prefix such as `NODE_ENV=test npm test`.
const SAFE_VARIABLES: [&str; 17] = [
    "CGO_ENABLED",
    "CI",
    "COLORTERM",
    "FORCE_COLOR",
    "GOARCH",
    "GOOS",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "NODE_ENV",
    "NO_COLOR",
    "PYTHONDONTWRITEBYTECODE",
    "PYTHONUNBUFFERED",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "TERM",
    "TZ",
];

/// Programs that never leave the sandbox, whatever `excludedCommands` says.
pub(crate) const ALWAYS_SANDBOXED: [&str; 6] = ["sudo", "eval", "xargs", "cd", "pushd", "popd"];

/// Words that open a compound command.
const FLOW_KEYWORDS: [&str; 9] = [
    "if", "for", "while", "until", "case", "select", "{", "(", "function",
];

#[derive(Debug, Default)]
pub(crate) struct Parsed {
    commands: Vec<Command>,
    redirects: Vec<Redirect>,
    /// A `cd` runs somewhere in the command, so a relative path no longer means what it says.
    changes_dir: bool,
    /// The text holds `$(`, a backtick, `<(` or `>(`.
    has_substitution: bool,
    /// A piece of the text, cut at `;`, `&`, `|` and newlines, starts with a flow keyword or a
    /// variable.
    starts_with_flow_keyword: bool,
}

impl Parsed {
    pub(crate) fn commands(&self) -> &[Command] {
        &self.commands
    }

    pub(crate) fn redirects(&self) -> &[Redirect] {
        &self.redirects
    }

    pub(crate) fn changes_dir(&self) -> bool {
        self.changes_dir
    }

    /// A substitution or process substitution, judged on the text as written, quotes included.
    pub(crate) fn has_substitution(&self) -> bool {
        self.has_substitution
    }

    /// Some piece of the text opens a compound command or starts with a variable, judged on the
    /// text as written.
    pub(crate) fn starts_with_flow_keyword(&self) -> bool {
        self.starts_with_flow_keyword
    }
}

/// One command of a call, with the texts the rules see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Command {
    /// Texts a deny or ask rule is matched against: the command as written, then with each
    /// leading assignment and wrapper removed.
    deny_forms: Vec<String>,
    /// Same, but stopping at an assignment of a variable that is not known to be safe.
    allow_forms: Vec<String>,
}

impl Command {
    fn new(text: &str) -> Self {
        Self {
            deny_forms: forms(text, false),
            allow_forms: forms(text, true),
        }
    }

    /// Some form of the command runs this program.
    pub(crate) fn runs(&self, program: &str) -> bool {
        self.deny_forms
            .iter()
            .any(|form| form.split_whitespace().next() == Some(program))
    }

    /// Some form of the command runs one of these programs.
    pub(crate) fn runs_any(&self, programs: &[&str]) -> bool {
        programs.iter().any(|program| self.runs(program))
    }

    /// A `make` form that sets a variable (`make CC=evil`).
    pub(crate) fn assigns_make_variables(&self) -> bool {
        self.deny_forms.iter().any(|form| {
            let mut words = form.split_whitespace();
            words.next() == Some("make") && words.any(|word| word.contains('='))
        })
    }

    /// A variable set before the command that is not known to be safe, which can change the
    /// program that runs.
    pub(crate) fn has_unsafe_prefix(&self) -> bool {
        self.allow_forms.len() != self.deny_forms.len()
    }

    /// The command as Claude Code runs it with no question, when it only reads: its wrappers and
    /// safe variables put aside. `xargs` gives it operands nobody sees, so it is never one.
    pub(crate) fn read_only(&self) -> Option<ReadOnly> {
        if self.runs("xargs") {
            return None;
        }
        ReadOnly::recognize(self.allow_forms.last()?)
    }

    /// The program and the path operands of a command that changes files (`rm`, `cp`, `mv`,
    /// `mkdir`, `touch`, `sed -i`, `tee`...), as written, quotes taken off; `None` for any other
    /// command.
    pub(crate) fn written_paths(&self) -> Option<(String, Vec<String>)> {
        let form = self.deny_forms.last()?;
        let words = tokens(form)
            .into_iter()
            .map(|(start, end)| unquote(&form[start..end]))
            .collect::<Vec<_>>();
        let (program, args) = words.split_first()?;
        let options = |arg: &&String| arg.starts_with('-') && arg.len() > 1;
        // The first operand of these is not a path: a mode, an owner, a script.
        let skip = match program.as_str() {
            "rm" | "rmdir" | "cp" | "mv" | "mkdir" | "touch" | "ln" | "truncate" | "tee"
            | "install" | "shred" | "unlink" => 0,
            "chmod" | "chown" | "chgrp" => 1,
            "sed"
                if args
                    .iter()
                    .any(|arg| arg.starts_with("-i") || arg == "--in-place") =>
            {
                usize::from(!args.iter().any(|arg| arg == "-e" || arg == "-f"))
            }
            _ => return None,
        };
        // The script after `sed -e` or `-f` is no operand.
        let mut script = false;
        let mut operands = args
            .iter()
            .filter(|arg| {
                let follows = std::mem::replace(&mut script, *arg == "-e" || *arg == "-f");
                !follows && !options(arg)
            })
            .skip(skip)
            .filter(|arg| !matches!(arg.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr"))
            .cloned()
            .collect::<Vec<_>>();
        // A link may point anywhere: only the link itself is written.
        if program == "ln" && operands.len() > 1 {
            operands.drain(..operands.len() - 1);
        }
        Some((program.clone(), operands))
    }

    /// The absolute paths among the arguments of the command, which a program that is not known
    /// to only read may read: `/dev` and the program itself apart.
    pub(crate) fn absolute_operands(&self) -> Vec<String> {
        self.words()
            .into_iter()
            .skip(1)
            .filter(|word| word.starts_with('/') && !word.starts_with("/dev/"))
            .collect()
    }

    /// The words of the command as it runs, wrappers and assignments put aside, quotes taken off.
    pub(crate) fn words(&self) -> Vec<String> {
        let Some(form) = self.deny_forms.last() else {
            return Vec::new();
        };
        tokens(form)
            .into_iter()
            .map(|(start, end)| unquote(&form[start..end]))
            .collect()
    }

    /// The pattern matches a form an allow rule may see.
    pub(crate) fn matches_allow(&self, pattern: &str) -> bool {
        self.allow_forms.iter().any(|form| matches(pattern, form))
    }

    /// The pattern matches a form a deny or ask rule may see.
    pub(crate) fn matches_deny(&self, pattern: &str) -> bool {
        self.deny_forms.iter().any(|form| matches(pattern, form))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Redirect {
    target: String,
    write: bool,
}

impl Redirect {
    pub(crate) fn target(&self) -> &str {
        &self.target
    }

    pub(crate) fn writes(&self) -> bool {
        self.write
    }
}

/// `None` when the command cannot be fully parsed: the caller must not trust any allow rule.
pub(crate) fn parse(source: &str) -> Option<Parsed> {
    if source.trim().is_empty() || source.len() > MAX_LEN {
        return None;
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(source, None)?;
    if tree.root_node().has_error() {
        return None;
    }
    let mut parsed = Parsed {
        has_substitution: ["$(", "`", "<(", ">("]
            .iter()
            .any(|mark| source.contains(mark)),
        starts_with_flow_keyword: source.split([';', '&', '|', '\n']).any(|piece| {
            let first = piece.split_whitespace().next().unwrap_or_default();
            FLOW_KEYWORDS.contains(&first) || first.starts_with('$')
        }),
        ..Parsed::default()
    };
    collect(tree.root_node(), source, &mut parsed);
    if parsed.commands.is_empty() && parsed.redirects.is_empty() {
        // Only assignments or comments: nothing runs, but no rule names it either.
        parsed.commands.push(Command::new(source.trim()));
    }
    Some(parsed)
}

/// What can be matched when the parser gives up: pieces split on every shell operator. Only deny
/// and ask rules use it.
pub(crate) fn fallback(source: &str) -> Vec<Command> {
    source
        .replace("$(", "\n")
        .replace(['\n', ';', '|', '&', '(', ')', '`', '{', '}'], "\n")
        .lines()
        .map(str::trim)
        .filter(|piece| !piece.is_empty())
        .map(Command::new)
        .collect()
}

fn collect(node: Node, source: &str, parsed: &mut Parsed) {
    match node.kind() {
        "command" | "declaration_command" | "unset_command" => {
            let text = without_redirects(node, source);
            let command = Command::new(&text);
            // A wrapper (`command cd`, `builtin cd`) changes the directory just the same.
            parsed.changes_dir |= command.runs_any(&["cd", "pushd", "popd"]);
            parsed.commands.push(command);
        }
        "file_redirect" => {
            if let Some(redirect) = redirect(node, source) {
                parsed.redirects.push(redirect);
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect(child, source, parsed);
    }
}

fn without_redirects(node: Node, source: &str) -> String {
    let mut text = String::new();
    let mut at = node.start_byte();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "file_redirect" | "heredoc_redirect" | "herestring_redirect"
        ) {
            text.push_str(&source[at..child.start_byte()]);
            at = child.end_byte();
        }
    }
    text.push_str(&source[at..node.end_byte()]);
    text.trim().to_string()
}

fn redirect(node: Node, source: &str) -> Option<Redirect> {
    let destination = node.child_by_field_name("destination")?;
    let target = source[destination.byte_range()].trim();
    let operator = source[node.start_byte()..destination.start_byte()].trim();
    let operator = operator.trim_start_matches(|c: char| c.is_ascii_digit());
    // `2>&1` and `<&3` duplicate a descriptor, `/dev/null` has no file behind it.
    let duplicates = operator.ends_with('&') && (target == "-" || target.parse::<u32>().is_ok());
    if duplicates || target == "/dev/null" {
        return None;
    }
    Some(Redirect {
        target: unquote(target),
        write: operator.contains('>'),
    })
}

fn unquote(text: &str) -> String {
    let quoted = |quote: char| text.len() > 1 && text.starts_with(quote) && text.ends_with(quote);
    if quoted('"') || quoted('\'') {
        return text[1..text.len() - 1].to_string();
    }
    text.to_string()
}

fn forms(text: &str, strict: bool) -> Vec<String> {
    let mut forms = vec![text.to_string()];
    let mut rest = text;
    while let Some(next) = strip_once(rest, strict) {
        forms.push(next.to_string());
        rest = next;
    }
    forms
}

/// Removes the first assignment or wrapper of `text`; `None` when there is none or nothing would
/// be left.
fn strip_once(text: &str, strict: bool) -> Option<&str> {
    let tokens = tokens(text);
    let words = tokens
        .iter()
        .map(|(start, end)| &text[*start..*end])
        .collect::<Vec<_>>();
    let first = *words.first()?;
    let count = match assignment(first) {
        Some((name, value)) if strict && !is_safe(name, value) => return None,
        Some(_) => 1,
        None => wrapper_len(&words)?,
    };
    let rest = tokens.get(count).map(|(start, _)| &text[*start..])?;
    Some(rest)
}

/// `NAME=value` as a leading word.
fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let valid = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some((name, value))
}

fn is_safe(name: &str, value: &str) -> bool {
    SAFE_VARIABLES.contains(&name) && !value.contains(['$', '`', '(', ')', ';', '&', '|', '<', '>'])
}

/// Number of words a wrapper takes before the command it runs: `timeout`, `time`, `nice`,
/// `nohup`, `stdbuf`, `command`, `builtin`, `noglob` and a flagless `xargs`.
fn wrapper_len(words: &[&str]) -> Option<usize> {
    let flag = |at: usize| words.get(at).is_some_and(|word| word.starts_with('-'));
    let len = match words[0] {
        "timeout" => {
            let mut at = 1;
            while flag(at) {
                at += if matches!(words[at], "-s" | "-k" | "--signal" | "--kill-after") {
                    2
                } else {
                    1
                };
            }
            at + 1
        }
        "time" | "nohup" | "builtin" | "noglob" => {
            let mut at = 1;
            while words[0] == "time" && flag(at) {
                at += 1;
            }
            at
        }
        "nice" => match words.get(1) {
            Some(&"-n") => 3,
            Some(word) if word.starts_with('-') => 2,
            _ => 1,
        },
        "stdbuf" => {
            let mut at = 1;
            while flag(at) {
                at += if matches!(words[at], "-i" | "-o" | "-e") {
                    2
                } else {
                    1
                };
            }
            at
        }
        // `command -v` looks a command up instead of running it.
        "command" => match words.get(1) {
            Some(&"-v" | &"-V") => return None,
            Some(&"-p") => 2,
            _ => 1,
        },
        "xargs" if !flag(1) => 1,
        _ => return None,
    };
    (len < words.len()).then_some(len)
}

/// Byte ranges of the words of a command, quotes and escapes kept in the word.
fn tokens(text: &str) -> Vec<(usize, usize)> {
    let mut tokens = Vec::new();
    let mut start = None;
    let mut quote = None;
    let mut escaped = false;
    for (at, ch) in text.char_indices() {
        if start.is_none() && !ch.is_whitespace() {
            start = Some(at);
        }
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, ch) {
            (_, '\\') if quote != Some('\'') => escaped = true,
            (None, '\'' | '"') => quote = Some(ch),
            (Some(open), _) if open == ch => quote = None,
            (None, _) if ch.is_whitespace() => {
                if let Some(from) = start.take() {
                    tokens.push((from, at));
                }
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        tokens.push((from, text.len()));
    }
    tokens
}

/// Bash rule semantics: `*` matches any text; a trailing ` *` (or `:*`) also matches the bare
/// command; without `*` the rule matches one exact command.
fn matches(pattern: &str, command: &str) -> bool {
    let command = command.trim();
    let pattern = pattern.trim();
    let pattern = pattern
        .strip_suffix(":*")
        .map_or_else(|| pattern.to_string(), |prefix| format!("{prefix} *"));
    if let Some(prefix) = pattern.strip_suffix(" *")
        && !has_wildcard(prefix)
    {
        return command == unescape(prefix)
            || command
                .strip_prefix(&unescape(prefix))
                .is_some_and(|rest| rest.starts_with(' '));
    }
    wildcard(&pattern, command)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str) -> Vec<String> {
        parse(source)
            .expect("parses")
            .commands
            .into_iter()
            .map(|command| command.deny_forms[0].clone())
            .collect()
    }

    #[test]
    fn operators_split_into_commands() {
        assert_eq!(
            texts("ls && pwd || echo hi; date"),
            ["ls", "pwd", "echo hi", "date"]
        );
        assert_eq!(texts("git status | wc -l"), ["git status", "wc -l"]);
        assert_eq!(texts("sleep 1 & ls"), ["sleep 1", "ls"]);
        assert_eq!(texts("ls\npwd"), ["ls", "pwd"]);
    }

    #[test]
    fn substitutions_and_subshells_are_commands_too() {
        assert_eq!(texts("echo $(rm x)"), ["echo $(rm x)", "rm x"]);
        assert_eq!(texts("echo `rm x`"), ["echo `rm x`", "rm x"]);
        assert_eq!(
            texts("echo \"a $(rm x) b\""),
            ["echo \"a $(rm x) b\"", "rm x"]
        );
        assert_eq!(texts("(cd a && rm x)"), ["cd a", "rm x"]);
        assert_eq!(texts("cat <(rm x)"), ["cat <(rm x)", "rm x"]);
        assert_eq!(texts("for f in a b; do rm $f; done"), ["rm $f"]);
        assert_eq!(texts("if true; then rm x; fi"), ["true", "rm x"]);
    }

    #[test]
    fn quoted_operators_do_not_split() {
        assert_eq!(texts("echo 'a && b; c'"), ["echo 'a && b; c'"]);
        assert_eq!(texts("grep \"a|b\" file"), ["grep \"a|b\" file"]);
    }

    #[test]
    fn redirects_leave_the_command_text_and_become_targets() {
        let parsed = parse("echo hi > out.txt 2>&1 < in.txt >> /dev/null").unwrap();
        assert_eq!(parsed.commands[0].deny_forms[0], "echo hi");
        assert_eq!(
            parsed.redirects,
            [
                Redirect {
                    target: "out.txt".into(),
                    write: true
                },
                Redirect {
                    target: "in.txt".into(),
                    write: false
                },
            ]
        );
        let quoted = parse("ls > \"a b\"").unwrap();
        assert_eq!(quoted.redirects[0].target, "a b");
    }

    #[test]
    fn heredocs_are_not_redirect_targets_but_their_substitutions_run() {
        let parsed = parse("cat <<EOF\nhello $(rm x)\nEOF").unwrap();
        assert!(parsed.redirects.is_empty());
        let names = parsed
            .commands
            .iter()
            .map(|c| c.deny_forms[0].as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"rm x"), "{names:?}");
    }

    #[test]
    fn unparseable_commands_are_reported() {
        assert!(parse("npm test &&").is_none());
        assert!(parse("echo $(").is_none());
        assert!(parse("if true; then").is_none());
        assert!(parse("").is_none());
        assert!(parse(&format!("echo {}", "a".repeat(MAX_LEN))).is_none());
    }

    #[test]
    fn the_fallback_splits_on_every_operator() {
        let texts = fallback("npm test && rm -rf x $(curl a")
            .into_iter()
            .map(|command| command.deny_forms[0].clone())
            .collect::<Vec<_>>();
        assert_eq!(texts, ["npm test", "rm -rf x", "curl a"]);
    }

    #[test]
    fn a_cd_is_noticed() {
        assert!(parse("cd a && ls").unwrap().changes_dir);
        assert!(!parse("ls a").unwrap().changes_dir);
        assert!(!parse("echo cd").unwrap().changes_dir);
        assert!(parse("command cd a && ls").unwrap().changes_dir);
        assert!(parse("builtin pushd a").unwrap().changes_dir);
    }

    #[test]
    fn wrappers_and_safe_assignments_are_stripped() {
        let forms = |text: &str, strict: bool| forms(text, strict);
        assert_eq!(
            forms("timeout 30 npm test", true),
            ["timeout 30 npm test", "npm test"]
        );
        assert_eq!(forms("timeout -s KILL 30 npm test", true)[1], "npm test");
        assert_eq!(forms("nice -n 5 npm test", true)[1], "npm test");
        assert_eq!(forms("nice npm test", true)[1], "npm test");
        assert_eq!(
            forms("nohup time npm test", true),
            ["nohup time npm test", "time npm test", "npm test"]
        );
        assert_eq!(forms("stdbuf -oL grep a", true)[1], "grep a");
        assert_eq!(forms("command grep a", true)[1], "grep a");
        assert_eq!(forms("builtin cd a", true)[1], "cd a");
        assert_eq!(forms("xargs grep a", true)[1], "grep a");
        assert_eq!(forms("NODE_ENV=test npm test", true)[1], "npm test");
    }

    #[test]
    fn what_is_not_a_wrapper_stays_whole() {
        assert_eq!(forms("command -v git", false).len(), 1);
        assert_eq!(forms("xargs -n1 grep a", false).len(), 1);
        assert_eq!(forms("npx rm x", false).len(), 1);
        assert_eq!(forms("timeout 30", false).len(), 1);
        assert_eq!(forms("/usr/bin/timeout 30 npm test", false).len(), 1);
    }

    #[test]
    fn an_unsafe_assignment_hides_the_command_from_allow_rules_only() {
        assert_eq!(forms("FOO=bar rm x", true), ["FOO=bar rm x"]);
        assert_eq!(forms("FOO=bar rm x", false), ["FOO=bar rm x", "rm x"]);
        assert_eq!(forms("NODE_ENV=$(rm x) npm test", true).len(), 1);
        assert_eq!(
            forms("FOO=bar NODE_ENV=test timeout 5 rm x", false).last(),
            Some(&"rm x".to_string())
        );
    }

    #[test]
    fn rules_match_like_claude_code() {
        assert!(matches("npm run build", "npm run build"));
        assert!(!matches("npm run build", "npm run build --watch"));
        assert!(matches("npm run *", "npm run build"));
        assert!(matches("npm run *", "npm run test --watch"));
        assert!(matches("npm run *", "npm run"));
        assert!(!matches("npm run *", "npm install"));
        assert!(matches("ls *", "ls"));
        assert!(!matches("ls *", "lsof"));
        assert!(matches("ls*", "lsof"));
        assert!(matches("ls:*", "ls -la"));
        assert!(!matches("ls:*", "lsof"));
        assert!(matches("git log * main", "git log --oneline main"));
        assert!(!matches("git log * main", "git log main"));
        assert!(matches("git * main", "git push origin main"));
        assert!(matches("* --version", "node --version"));
        assert!(!matches("* --version", "node -v"));
        assert!(matches("* --help *", "npm --help x"));
        assert!(!matches("* --help *", "npm --help"));
        assert!(matches("*", "anything at all"));
        assert!(!matches("git:* push", "git push"));
        assert!(matches("echo a\\*b", "echo a*b"));
        assert!(!matches("echo a\\*b", "echo axb"));
    }
}

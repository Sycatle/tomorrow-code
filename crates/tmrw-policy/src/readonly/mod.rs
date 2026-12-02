//! The commands Claude Code 2.1.330 runs with no question because they only read: `ls`, `cat`,
//! `git status`, `grep`... with the flags it lists. A command it does not know, a flag it does
//! not list, a substitution, an expansion or a home path makes the command ask as before.
//!
//! What such a command reads is not free: [`ReadOnly::paths`] gives what each operand may name,
//! and the policy keeps the command to the working directories.

mod flags;
mod special;
mod table;

use flags::Spec;

/// Whether the operands of a command name files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operands {
    /// Files or directories it reads: each must lie in the working directories.
    Paths,
    /// Text it prints or matches (`echo`, `pgrep`): no file.
    Text,
}

/// A command that only reads, and the words that may name what it reads.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReadOnly {
    operands: Vec<String>,
}

impl ReadOnly {
    /// The command `text` as Claude Code recognizes it: one command with no operator,
    /// redirect, substitution or variable.
    pub(crate) fn recognize(text: &str) -> Option<Self> {
        if text.contains(['\n', '\r', '$', '`']) {
            return None;
        }
        let argv = words(text)?;
        if argv.is_empty() || argv.iter().any(|word| expands(word)) {
            return None;
        }
        let (kind, operands) = match special::recognize(text, &argv) {
            special::Known::Reads(kind, operands) => (kind, operands),
            special::Known::Writes => return None,
            special::Known::Unknown => {
                let spec = Spec::find(table::SPECS, &argv)?;
                (spec.operands, spec.operands(&argv)?)
            }
        };
        // A wildcard before the last `/` could lead up (`*/../..`) or through a link.
        if operands.iter().any(|operand| {
            operand
                .find(WILDCARDS)
                .is_some_and(|at| operand[at..].contains('/'))
        }) {
            return None;
        }
        Some(Self {
            operands: match kind {
                Operands::Paths => operands,
                Operands::Text => Vec::new(),
            },
        })
    }

    /// What the command may read: each operand, or the directory a pattern lists.
    pub(crate) fn reaches(&self) -> impl Iterator<Item = Reach<'_>> {
        self.operands.iter().map(|operand| Reach::of(operand))
    }
}

/// The characters that make an operand a pattern.
const WILDCARDS: [char; 3] = ['*', '?', '['];

/// What one operand may read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach<'a> {
    /// The path it names.
    Path(&'a str),
    /// The entries of this directory that the pattern of the operand's last part names.
    Entries(&'a str, EntryPattern<'a>),
}

/// The last part of an operand, a pattern the shell expands to entries of a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EntryPattern<'a>(&'a str);

impl EntryPattern<'_> {
    /// The pattern compiled once, to be matched against each entry of the directory.
    pub(crate) fn compile(self) -> EntryFilter {
        if self.0.contains(['(', '\\']) {
            return EntryFilter(None);
        }
        EntryFilter(
            globset::GlobBuilder::new(self.0)
                .case_insensitive(true)
                .literal_separator(true)
                .build()
                .ok()
                .map(|glob| glob.compile_matcher()),
        )
    }
}

/// The entries an [`EntryPattern`] may name. A dot file counts, and case does not, as `dotglob`
/// and `nocaseglob` may be on in the person's shell; a pattern that cannot be read names every
/// entry.
pub(crate) struct EntryFilter(Option<globset::GlobMatcher>);

impl EntryFilter {
    /// Whether the shell may expand the pattern to `name`.
    pub(crate) fn may_name(&self, name: &std::ffi::OsStr) -> bool {
        match (&self.0, name.to_str()) {
            (Some(matcher), Some(name)) => matcher.is_match(name),
            _ => true,
        }
    }
}

impl<'a> Reach<'a> {
    fn of(operand: &'a str) -> Self {
        let Some(at) = operand.find(WILDCARDS) else {
            return Self::Path(operand);
        };
        let (dir, last) = match operand[..at].rfind('/') {
            Some(0) => ("/", &operand[1..]),
            Some(slash) => (&operand[..slash], &operand[slash + 1..]),
            None => (".", operand),
        };
        Self::Entries(dir, EntryPattern(last))
    }
}

/// A word the shell would expand: a brace list or range, or a home directory (`~`, `a=~`).
fn expands(word: &str) -> bool {
    let braces = word.contains('{') && (word.contains(',') || word.contains(".."));
    let home = word.starts_with('~') || word.contains("=~") || word.contains(":~");
    braces || home || (word.contains('~') && word.contains('{'))
}

/// The words of a command as the shell passes them, quotes removed; `None` when a quote is left
/// open.
fn words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                started = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        ch => word.push(ch),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            escaped @ ('"' | '\\') => word.push(escaped),
                            other => {
                                word.push('\\');
                                word.push(other);
                            }
                        },
                        ch => word.push(ch),
                    }
                }
            }
            '\\' => {
                started = true;
                word.push(chars.next()?);
            }
            ch if ch.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            ch => {
                started = true;
                word.push(ch);
            }
        }
    }
    if started {
        words.push(word);
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reads(text: &str) -> bool {
        ReadOnly::recognize(text).is_some()
    }

    fn paths(text: &str) -> Vec<String> {
        ReadOnly::recognize(text)
            .expect("read-only")
            .reaches()
            .map(|reach| match reach {
                Reach::Path(path) => path.to_owned(),
                Reach::Entries(dir, _) => format!("{dir}/*"),
            })
            .collect()
    }

    #[test]
    fn words_lose_their_quotes() {
        assert_eq!(
            words(r#"grep -e 'a b' "c \"d\"" e\ f"#).unwrap(),
            ["grep", "-e", "a b", "c \"d\"", "e f"]
        );
        assert!(words("echo 'open").is_none());
    }

    #[test]
    fn the_commands_claude_code_lists_only_read() {
        for text in [
            "ls",
            "ls -la src",
            "cat Cargo.toml",
            "head -n 20 README.md",
            "wc -l src/lib.rs",
            "pwd",
            "echo hello",
            "git status",
            "git status --short",
            "git diff --stat HEAD~1",
            "git log --oneline -n 5",
            "git log -5",
            "git show HEAD",
            "git branch -a",
            "grep -rn foo src",
            "grep -A3 foo file",
            "rg -n foo",
            "find . -name '*.rs'",
            "sort -u list.txt",
            "which cargo",
            "date +%Y",
            "gh pr view 12",
            "printf '%s\\n' a",
        ] {
            assert!(reads(text), "{text}");
        }
    }

    #[test]
    fn what_writes_runs_or_expands_is_not_read_only() {
        for text in [
            "rm -rf x",
            "git push",
            "git branch new-feature",
            "git tag v1",
            "git log --output=x",
            "git -C /tmp status",
            "sort -o out.txt in.txt",
            "find . -delete",
            "find . -exec rm {} ;",
            "tree -o out",
            "fd -x rm",
            "date 0101010126",
            "hostname evil",
            "pwd -P",
            "cat ~/.ssh/id_rsa",
            "ls {a,b}",
            "echo $HOME",
            "echo `id`",
            "cd a b",
            "printf -v x %s y",
            "jq -f prog.jq",
            "jq 'env'",
            "xargs cat",
            "sed -i s/a/b/ file",
            "ls 'a;b'",
            "gh pr view https://github.com/a/b/pull/1",
            "ps auxe",
            "cat */../../etc/passwd",
            "cat src/*/x",
            "grep -R foo .",
            "rg --follow foo",
            "find -L . -name x",
            "ls -RL",
            "du --dereference x",
            "git config --get --global user.name",
        ] {
            assert!(!reads(text), "{text}");
        }
    }

    #[test]
    fn a_pattern_reaches_the_entries_of_its_directory() {
        assert_eq!(paths("cat a/b.txt"), ["a/b.txt"]);
        assert_eq!(paths("ls src/*.rs"), ["src/*"]);
        assert_eq!(paths("cat /etc/pass*"), ["/etc/*"]);
        assert_eq!(paths("ls *.rs"), ["./*"]);
        assert_eq!(
            paths("grep -rn --include=*.rs foo /etc"),
            ["./*", "foo", "/etc"]
        );
        assert_eq!(paths("git log -- /tmp"), ["/tmp"]);
        assert!(paths("echo /etc/passwd").is_empty());
        assert!(paths("pgrep -f /usr/bin/x").is_empty());
    }
}

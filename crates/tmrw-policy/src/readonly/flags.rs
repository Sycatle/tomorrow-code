//! A command known by its flags: each flag it may take and the kind of value that flag takes,
//! checked as Claude Code 2.1.330 checks them, then a check of its own for what flags cannot say.

use super::Operands;

/// The value a flag takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Arg {
    None,
    Number,
    Text,
}

impl Arg {
    fn accepts(self, value: &str) -> bool {
        match self {
            Self::None => false,
            Self::Number => !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
            Self::Text => true,
        }
    }
}

/// What a command's flags cannot tell: a family closed to Claude Code's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Check {
    Nothing,
    /// `git log` and the like: no format that runs a signature check or a configured alias.
    GitFormat,
    /// `git diff`: submodules only in their short form.
    GitDiff,
    /// `git reflog`: only `show` and `list`.
    GitReflog,
    /// `git remote`: only `-v`.
    GitRemote,
    /// `git branch`: an operand only when listing.
    GitBranch,
    /// `git tag`: an operand only when listing.
    GitTag,
    /// `date`: only a `+FORMAT` operand, never a date to set.
    Date,
    /// `which`: plain flags.
    Which,
    /// `ps`: no environment of the processes.
    Ps,
    /// `gh`: no URL, host or path in an operand.
    Gh,
    /// Flags only.
    NoOperand,
}

impl Check {
    /// Whether the arguments after the command name pass.
    fn passes(self, args: &[String]) -> bool {
        match self {
            Self::Nothing => true,
            Self::GitFormat => !git_format_is_dangerous(args),
            Self::GitDiff => git_diff_passes(args),
            Self::GitReflog => git_reflog_passes(args),
            Self::GitRemote => args.iter().all(|arg| arg == "-v" || arg == "--verbose"),
            Self::GitBranch => {
                !git_format_is_dangerous(args) && git_list_passes(args, Listing::Branch)
            }
            Self::GitTag => !git_format_is_dangerous(args) && git_list_passes(args, Listing::Tag),
            Self::Date => date_passes(args),
            Self::Which => which_passes(args),
            Self::Ps => ps_passes(args),
            Self::Gh => gh_passes(args),
            Self::NoOperand => args.iter().all(|arg| arg.starts_with('-')),
        }
    }
}

/// A command of the table.
#[derive(Debug)]
pub(super) struct Spec {
    pub(super) command: &'static [&'static str],
    pub(super) flags: &'static [(&'static str, Arg)],
    /// `--` ends the flags: what follows is only operands.
    pub(super) double_dash: bool,
    pub(super) check: Check,
    pub(super) operands: Operands,
}

impl Spec {
    /// The spec whose command starts `argv`.
    pub(super) fn find(table: &'static [Spec], argv: &[String]) -> Option<&'static Spec> {
        table.iter().find(|spec| {
            argv.len() >= spec.command.len()
                && spec.command.iter().zip(argv).all(|(word, arg)| word == arg)
        })
    }

    fn flag(&self, name: &str) -> Option<Arg> {
        self.flags
            .iter()
            .find(|(flag, _)| *flag == name)
            .map(|(_, arg)| *arg)
    }

    /// The words of `argv` that may name files, when every flag is one the spec lists with a
    /// value of its kind and the spec's own check passes.
    pub(super) fn operands(&self, argv: &[String]) -> Option<Vec<String>> {
        let args = &argv[self.command.len()..];
        let operands = self.walk(args)?;
        self.check.passes(args).then_some(operands)
    }

    fn walk(&self, args: &[String]) -> Option<Vec<String>> {
        let program = self.command[0];
        let mut operands = Vec::new();
        let mut at = 0;
        while at < args.len() {
            let word = &args[at];
            if word.is_empty() {
                at += 1;
                continue;
            }
            if word == "--" {
                at += 1;
                if self.double_dash {
                    operands.extend(args[at..].iter().cloned());
                    break;
                }
                continue;
            }
            if !is_flag(word) {
                operands.push(word.clone());
                at += 1;
                continue;
            }
            let (name, value) = match word.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (word.as_str(), None),
            };
            let Some(kind) = self.flag(name) else {
                at += 1;
                if self.short_combination(program, name)? {
                    continue;
                }
                return None;
            };
            if kind == Arg::None {
                if value.is_some() {
                    return None;
                }
                at += 1;
                continue;
            }
            let value = match value {
                Some(value) => {
                    at += 1;
                    value.to_owned()
                }
                None => {
                    let next = args.get(at + 1).filter(|next| !is_flag(next))?;
                    at += 2;
                    next.clone()
                }
            };
            let sort_key = name == "--sort"
                && program == "git"
                && value.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic);
            if kind == Arg::Text && value.starts_with('-') && !sort_key {
                return None;
            }
            if !kind.accepts(&value) {
                return None;
            }
            operands.push(value);
        }
        Some(operands)
    }

    /// A flag the spec does not list as written: `-5` for git, `-A5` for grep, `-la` for any
    /// command whose single letters take no value. `Some(true)` when it passes, `None` when it
    /// does not.
    fn short_combination(&self, program: &str, name: &str) -> Option<bool> {
        let short = !name.starts_with("--") && name.len() > 2;
        if program == "git" && name.len() > 1 && name[1..].bytes().all(|b| b.is_ascii_digit()) {
            return Some(true);
        }
        if !short {
            return None;
        }
        if matches!(program, "grep" | "egrep" | "fgrep" | "rg")
            && let Some(kind @ (Arg::Number | Arg::Text)) = self.flag(&name[..2])
            && name[2..].bytes().all(|b| b.is_ascii_digit())
        {
            return kind.accepts(&name[2..]).then_some(true);
        }
        name[1..]
            .chars()
            .all(|letter| self.flag(&format!("-{letter}")) == Some(Arg::None))
            .then_some(true)
    }
}

/// A word Claude Code reads as a flag: a dash and something after it.
pub(super) fn is_flag(word: &str) -> bool {
    word.len() > 1 && word.starts_with('-')
}

/// The part of a flag before its `=`.
fn flag_name(word: &str) -> &str {
    word.split_once('=').map_or(word, |(name, _)| name)
}

/// The built-in names of `--pretty` and `--format`: any other bare name is an alias the
/// configuration may define.
const PRETTY_NAMES: [&str; 7] = [
    "oneline", "short", "medium", "full", "fuller", "email", "raw",
];

/// A placeholder that verifies a signature (`%G?`, `%(signature)`), which runs gpg.
fn checks_signature(text: &str) -> bool {
    text.contains("signature")
        || text.match_indices('%').any(|(at, _)| {
            let rest = text[at + 1..].trim_start_matches(['-', '+', ' ']);
            rest.starts_with('G')
                || rest.starts_with("(*signature")
                || rest.starts_with("(signature")
        })
}

fn git_format_is_dangerous(args: &[String]) -> bool {
    let value_is_dangerous = |value: &str| {
        value.starts_with('~')
            || value.contains("=~")
            || value.contains(":~")
            || checks_signature(value)
    };
    for (at, arg) in args.iter().enumerate() {
        if checks_signature(arg) {
            return true;
        }
        for flag in ["--format", "--pretty", "--sort", "--group"] {
            let value = if arg == flag {
                args.get(at + 1).map(String::as_str)
            } else {
                arg.strip_prefix(flag)
                    .and_then(|rest| rest.strip_prefix('='))
            };
            let Some(value) = value else {
                continue;
            };
            if value_is_dangerous(value) {
                return true;
            }
            let alias = !value.is_empty()
                && !value.contains('%')
                && !value.starts_with("format:")
                && !value.starts_with("tformat:")
                && !PRETTY_NAMES.contains(&value);
            if matches!(flag, "--format" | "--pretty") && alias {
                return true;
            }
        }
    }
    false
}

fn git_diff_passes(args: &[String]) -> bool {
    let before_dashes = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let short_submodules = args[..before_dashes]
        .iter()
        .any(|arg| arg == "--submodule=short");
    !args.iter().any(|arg| {
        let name = flag_name(arg);
        (name == "--submodule" && arg != "--submodule=short")
            || (name == "--ignore-submodules"
                && arg != "--ignore-submodules=all"
                && !(arg == "--ignore-submodules=dirty" && short_submodules))
    })
}

fn git_reflog_passes(args: &[String]) -> bool {
    if let Some(first) = args.first()
        && !first.starts_with('-')
        && !matches!(first.as_str(), "show" | "list")
    {
        return false;
    }
    !args.iter().any(|arg| {
        matches!(
            arg.as_str(),
            "expire" | "delete" | "exists" | "drop" | "write"
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Listing {
    Branch,
    Tag,
}

/// `git branch` and `git tag` create what an operand names, unless they list.
fn git_list_passes(args: &[String], listing: Listing) -> bool {
    let takes_value: &[&str] = match listing {
        Listing::Branch => &["--contains", "--no-contains", "--points-at", "--sort"],
        Listing::Tag => &[
            "--contains",
            "--no-contains",
            "--merged",
            "--no-merged",
            "--points-at",
            "--sort",
            "--format",
            "-n",
        ],
    };
    let mut listing_flag = false;
    let mut after_dashes = false;
    let mut last = "";
    let mut at = 0;
    while at < args.len() {
        let arg = args[at].as_str();
        if arg.is_empty() {
            at += 1;
            continue;
        }
        if arg == "--" && !after_dashes {
            after_dashes = true;
            last = "";
            at += 1;
            continue;
        }
        if !after_dashes && arg.starts_with('-') {
            let combined_list = !arg.starts_with("--")
                && arg.len() > 2
                && !arg.contains('=')
                && arg[1..].contains('l');
            if arg == "--list" || arg == "-l" || combined_list {
                listing_flag = true;
            }
            if arg.contains('=') {
                last = flag_name(arg);
                at += 1;
            } else if takes_value.contains(&arg) {
                last = arg;
                at += 2;
            } else {
                last = arg;
                at += 1;
            }
            continue;
        }
        let merged_value = listing == Listing::Branch && matches!(last, "--merged" | "--no-merged");
        if !listing_flag && !merged_value {
            return false;
        }
        at += 1;
    }
    true
}

fn date_passes(args: &[String]) -> bool {
    let takes_value = ["-d", "--date", "-r", "--reference", "--rfc-3339"];
    let mut at = 0;
    while at < args.len() {
        let arg = args[at].as_str();
        if arg.starts_with("--") && arg.contains('=') {
            at += 1;
        } else if arg.starts_with('-') {
            at += if takes_value.contains(&arg) { 2 } else { 1 };
        } else if arg.starts_with('+') {
            at += 1;
        } else {
            return false;
        }
    }
    true
}

fn which_passes(args: &[String]) -> bool {
    let plain = |arg: &str| match arg.strip_prefix("--") {
        Some(long) => !long.is_empty() && long.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
        None => arg.len() > 1 && arg[1..].bytes().all(|b| b.is_ascii_alphabetic()),
    };
    let mut after_dashes = false;
    for arg in args {
        if after_dashes {
            continue;
        }
        if arg == "--" {
            after_dashes = true;
        } else if arg.starts_with('-') && !plain(arg) {
            return false;
        }
    }
    true
}

/// `ps e` and `ps -e...` show the environment of processes, unless only forest and BSD-style
/// letters with at most one of `H`, `L`, `T`, `m` are given.
fn ps_passes(args: &[String]) -> bool {
    let bsd_e = args
        .iter()
        .any(|arg| !is_flag(arg) && arg.contains(['e', 'E']));
    let dash_e = args.iter().any(|arg| {
        arg.strip_prefix('-').is_some_and(|rest| {
            rest.chars()
                .take_while(char::is_ascii_alphabetic)
                .any(|c| c == 'e')
        })
    });
    let selectors = args.iter().all(|arg| {
        arg == "--forest"
            || arg.strip_prefix('-').is_some_and(|rest| {
                !rest.is_empty() && rest.chars().all(|c| "AacdeFfjlwHLTm".contains(c))
            })
    });
    let threads = args
        .iter()
        .map(|arg| match arg.as_str() {
            "--forest" => 1,
            _ => arg.chars().filter(|c| "HLTm".contains(*c)).count(),
        })
        .sum::<usize>();
    !(bsd_e || (dash_e && !(selectors && threads <= 1)))
}

fn gh_passes(args: &[String]) -> bool {
    if args.iter().any(|arg| arg.contains('~')) {
        return false;
    }
    args.iter().all(|arg| {
        let value = match arg.strip_prefix('-') {
            Some(_) => match arg.split_once('=') {
                Some((_, value)) => value,
                None => return true,
            },
            None => arg.as_str(),
        };
        !(value.contains("://") || value.contains('@') || value.matches('/').count() >= 2)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn git_formats_that_run_gpg_or_an_alias_are_dangerous() {
        assert!(!git_format_is_dangerous(&args("--oneline -n 5")));
        assert!(!git_format_is_dangerous(&args("--format=%h")));
        assert!(!git_format_is_dangerous(&args("--pretty=oneline")));
        assert!(git_format_is_dangerous(&args("--format=%G?")));
        assert!(git_format_is_dangerous(&args("--pretty myalias")));
        assert!(git_format_is_dangerous(&args("--format=%(signature)")));
    }

    #[test]
    fn git_branch_and_tag_take_an_operand_only_to_list() {
        assert!(git_list_passes(&args("-a"), Listing::Branch));
        assert!(git_list_passes(&args("--merged main"), Listing::Branch));
        assert!(!git_list_passes(&args("new-branch"), Listing::Branch));
        assert!(git_list_passes(&args("-l feat*"), Listing::Branch));
        assert!(!git_list_passes(&args("v1.0"), Listing::Tag));
        assert!(git_list_passes(&args("--list v1*"), Listing::Tag));
    }

    #[test]
    fn date_reads_a_format_and_never_sets_the_clock() {
        assert!(date_passes(&args("+%Y-%m-%d")));
        assert!(date_passes(&args("-d yesterday")));
        assert!(!date_passes(&args("010203042026")));
    }

    #[test]
    fn ps_hides_the_environment() {
        assert!(ps_passes(&args("aux")));
        assert!(!ps_passes(&args("auxe")));
        assert!(ps_passes(&args("-ef")));
        assert!(!ps_passes(&args("-ef --cols 5")));
    }

    #[test]
    fn gh_operands_name_no_host() {
        assert!(gh_passes(&args("123 --repo owner/repo")));
        assert!(!gh_passes(&args("https://github.com/a/b/pull/1")));
        assert!(!gh_passes(&args("--repo=host/owner/repo")));
    }
}

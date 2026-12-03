//! What a shell command may lose: Claude Code 2.1.330's destructive command warnings, each with
//! its note, and the narrow part of them tmrw holds as irreversible (decision
//! `bypass-irreversible`): `rm` outside the working directories and `/tmp`, a forced push, the
//! deletion of a protected branch or of one it cannot name, SQL that drops or empties, `terraform
//! destroy` and `kubectl delete`. The `boundary` rules of the settings add to it, never take away.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::bash;
use crate::workspace::Workspace;

/// A kind of command that may lose work or data, by Claude Code's name for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    GitResetHard,
    GitForcePush,
    GitCleanForce,
    GitCheckoutDot,
    GitRestoreDot,
    GitStashDrop,
    GitBranchForceDelete,
    GitNoVerify,
    GitCommitAmend,
    RmRecursiveForce,
    RmRecursive,
    RmForce,
    SqlDropTruncate,
    SqlDeleteFrom,
    KubectlDelete,
    TerraformDestroy,
}

impl Category {
    /// Claude Code's name for it.
    pub fn name(self) -> &'static str {
        match self {
            Self::GitResetHard => "git_reset_hard",
            Self::GitForcePush => "git_force_push",
            Self::GitCleanForce => "git_clean_force",
            Self::GitCheckoutDot => "git_checkout_dot",
            Self::GitRestoreDot => "git_restore_dot",
            Self::GitStashDrop => "git_stash_drop",
            Self::GitBranchForceDelete => "git_branch_force_delete",
            Self::GitNoVerify => "git_no_verify",
            Self::GitCommitAmend => "git_commit_amend",
            Self::RmRecursiveForce => "rm_recursive_force",
            Self::RmRecursive => "rm_recursive",
            Self::RmForce => "rm_force",
            Self::SqlDropTruncate => "sql_drop_truncate",
            Self::SqlDeleteFrom => "sql_delete_from",
            Self::KubectlDelete => "kubectl_delete",
            Self::TerraformDestroy => "terraform_destroy",
        }
    }

    /// Claude Code's note, word for word.
    pub fn note(self) -> &'static str {
        match self {
            Self::GitResetHard => "Note: may discard uncommitted changes",
            Self::GitForcePush => "Note: may overwrite remote history",
            Self::GitCleanForce => "Note: may permanently delete untracked files",
            Self::GitCheckoutDot | Self::GitRestoreDot => {
                "Note: may discard all working tree changes"
            }
            Self::GitStashDrop => "Note: may permanently remove stashed changes",
            Self::GitBranchForceDelete => "Note: may force-delete a branch",
            Self::GitNoVerify => "Note: may skip safety hooks",
            Self::GitCommitAmend => "Note: may rewrite the last commit",
            Self::RmRecursiveForce => "Note: may recursively force-remove files",
            Self::RmRecursive => "Note: may recursively remove files",
            Self::RmForce => "Note: may force-remove files",
            Self::SqlDropTruncate => "Note: may drop or truncate database objects",
            Self::SqlDeleteFrom => "Note: may delete all rows from a database table",
            Self::KubectlDelete => "Note: may delete Kubernetes resources",
            Self::TerraformDestroy => "Note: may destroy Terraform infrastructure",
        }
    }
}

/// What the policy says before a call that may lose something: the note shown with the
/// question, and whether nothing but a person lets it run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caution {
    note: String,
    irreversible: bool,
    category: Option<Category>,
}

/// The note of an `rm` that has none in Claude Code's table.
const RM_OUTSIDE: &str = "Note: may remove files outside the working directories";

/// Branches whose deletion nothing brings back, as Claude Code names them.
static PROTECTED_BRANCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:refs/heads/)?(?:main|master|develop|trunk|release|prod|staging)(?:[/-].*)?$")
        .expect("valid regex")
});
static SQL_DROP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:DROP|TRUNCATE)\s+(?:TABLE|DATABASE|SCHEMA)\b").expect("valid regex")
});
static SQL_DELETE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)\bDELETE\s+FROM\s+[\w.]+[ \t]*(?:;|$)").expect("valid regex")
});

impl Caution {
    /// A call that the `boundary` rule `rule` keeps for a person.
    pub(crate) fn boundary(rule: &str) -> Self {
        Self {
            note: format!("Note: the boundary rule `{rule}` keeps it for a person"),
            irreversible: true,
            category: None,
        }
    }

    pub fn note(&self) -> &str {
        &self.note
    }

    /// Nothing but a person's answer for this call lets it run: no rule, no hook, no prompt tool.
    pub fn is_irreversible(&self) -> bool {
        self.irreversible
    }

    pub fn category(&self) -> Option<Category> {
        self.category
    }

    /// The caution of the gravest of `commands`: an irreversible one first, then the first with
    /// a note.
    pub(crate) fn of_commands(commands: &[bash::Command], workspace: &Workspace) -> Option<Self> {
        let mut found: Option<Self> = None;
        for command in commands {
            let Some(caution) = Self::of_words(&command.words(), workspace) else {
                continue;
            };
            if caution.irreversible {
                return Some(caution);
            }
            found.get_or_insert(caution);
        }
        found
    }

    /// The caution of a shell `command` run from `cwd`, in a workspace of that one directory.
    pub fn of_command(command: &str, cwd: &Path, home: Option<&Path>) -> Option<Self> {
        let commands = match bash::parse(command) {
            Some(parsed) => parsed.commands().to_vec(),
            None => bash::fallback(command),
        };
        Self::of_commands(&commands, &Workspace::new(cwd, home))
    }

    fn of_category(category: Category, irreversible: bool) -> Self {
        Self {
            note: category.note().to_owned(),
            irreversible,
            category: Some(category),
        }
    }

    fn of_words(words: &[String], workspace: &Workspace) -> Option<Self> {
        let (program, args) = words.split_first()?;
        let program = program.rsplit('/').next().unwrap_or(program);
        let text = words.join(" ");
        if SQL_DROP.is_match(&text) {
            return Some(Self::of_category(Category::SqlDropTruncate, true));
        }
        if SQL_DELETE.is_match(&text) {
            return Some(Self::of_category(Category::SqlDeleteFrom, true));
        }
        let sub = args.iter().find(|arg| !arg.starts_with('-'));
        match program {
            "git" => Self::of_git(args)
                .map(|(category, irreversible)| Self::of_category(category, irreversible)),
            "rm" => Self::of_rm(args, workspace),
            "kubectl" if sub.is_some_and(|sub| sub == "delete") => {
                Some(Self::of_category(Category::KubectlDelete, true))
            }
            "terraform" | "tofu"
                if sub.is_some_and(|sub| sub == "destroy")
                    || args.iter().any(|arg| arg == "-destroy") =>
            {
                Some(Self::of_category(Category::TerraformDestroy, true))
            }
            _ => None,
        }
    }

    /// The category of a `git` command with `args`, and whether it is irreversible.
    fn of_git(args: &[String]) -> Option<(Category, bool)> {
        let mut rest = args.iter().map(String::as_str);
        let sub = loop {
            match rest.next()? {
                "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                    rest.next();
                }
                arg if arg.starts_with('-') => {}
                sub => break sub,
            }
        };
        let args: Vec<&str> = rest.collect();
        let has = |flags: &[&str]| args.iter().any(|arg| flags.contains(arg));
        let short = |letter: char| {
            args.iter().any(|arg| {
                arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(letter)
            })
        };
        let operands: Vec<&str> = args
            .iter()
            .copied()
            .filter(|arg| !arg.starts_with('-'))
            .collect();
        let only_dot = operands == ["."];
        match sub {
            "reset" if has(&["--hard"]) => Some((Category::GitResetHard, false)),
            // `push --force` is one of the defaults the person always decides (web spec,
            // « Toujours à l'humain »), whatever the branch.
            "push"
                if has(&["--force", "-f", "--force-if-includes"])
                    || args.iter().any(|arg| arg.starts_with("--force-with-lease"))
                    || operands
                        .iter()
                        .skip(1)
                        .any(|refspec| refspec.starts_with('+')) =>
            {
                Some((Category::GitForcePush, true))
            }
            "clean"
                if (short('f') || has(&["--force"])) && !(short('n') || has(&["--dry-run"])) =>
            {
                Some((Category::GitCleanForce, false))
            }
            "checkout" if only_dot => Some((Category::GitCheckoutDot, false)),
            "restore" if only_dot => Some((Category::GitRestoreDot, false)),
            "stash" if matches!(operands.first(), Some(&("drop" | "clear"))) => {
                Some((Category::GitStashDrop, false))
            }
            "branch"
                if has(&["-D", "-df", "-fd"])
                    || (has(&["--delete", "-d"]) && has(&["--force", "-f"])) =>
            {
                let unknown = operands.is_empty()
                    || operands
                        .iter()
                        .any(|branch| branch.contains(['$', '*', '`']));
                let protected = operands
                    .iter()
                    .any(|branch| PROTECTED_BRANCH.is_match(branch));
                Some((Category::GitBranchForceDelete, unknown || protected))
            }
            "commit" | "push" | "merge" if has(&["--no-verify"]) => {
                Some((Category::GitNoVerify, false))
            }
            "commit" if has(&["--amend"]) => Some((Category::GitCommitAmend, false)),
            _ => None,
        }
    }

    /// An `rm` with `args`: its note by its flags, irreversible when an operand lies outside the
    /// working directories and the temporary directory, or cannot be known before the shell
    /// expands it.
    fn of_rm(args: &[String], workspace: &Workspace) -> Option<Self> {
        let mut recursive = false;
        let mut force = false;
        let mut operands = Vec::new();
        let mut options = true;
        for arg in args {
            match arg.as_str() {
                "--" if options => options = false,
                "--recursive" if options => recursive = true,
                "--force" if options => force = true,
                flag if options && flag.starts_with("--") => {}
                flag if options && flag.starts_with('-') && flag.len() > 1 => {
                    recursive |= flag.contains(['r', 'R']);
                    force |= flag.contains('f');
                }
                operand => operands.push(operand),
            }
        }
        let temp = std::env::temp_dir();
        let outside = operands.iter().any(|operand| {
            if operand.contains(['$', '`']) {
                return true;
            }
            let path = workspace.absolute(operand);
            !(workspace.in_working_directories(&path)
                || path.starts_with("/tmp")
                || path.starts_with(&temp))
        });
        let category = match (recursive, force) {
            (true, true) => Some(Category::RmRecursiveForce),
            (true, false) => Some(Category::RmRecursive),
            (false, true) => Some(Category::RmForce),
            (false, false) => None,
        };
        match category {
            Some(category) => Some(Self::of_category(category, outside)),
            None => outside.then(|| Self {
                note: RM_OUTSIDE.to_owned(),
                irreversible: true,
                category: None,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(command: &str) -> Option<(Option<&'static str>, bool)> {
        let dir = Path::new("/work/project");
        Caution::of_command(command, dir, Some(Path::new("/home/me"))).map(|caution| {
            (
                caution.category().map(Category::name),
                caution.is_irreversible(),
            )
        })
    }

    #[test]
    fn claude_codes_categories_carry_their_note() {
        let cases = [
            ("git reset --hard HEAD~1", Some("git_reset_hard"), false),
            (
                "git push --force origin feature",
                Some("git_force_push"),
                true,
            ),
            ("git push origin +main", Some("git_force_push"), true),
            ("git clean -fd", Some("git_clean_force"), false),
            ("git checkout -- .", Some("git_checkout_dot"), false),
            ("git restore .", Some("git_restore_dot"), false),
            ("git stash drop", Some("git_stash_drop"), false),
            (
                "git branch -D feature",
                Some("git_branch_force_delete"),
                false,
            ),
            ("git branch -D main", Some("git_branch_force_delete"), true),
            (
                "git branch -D release/1.2",
                Some("git_branch_force_delete"),
                true,
            ),
            (
                "git commit --amend --no-edit",
                Some("git_commit_amend"),
                false,
            ),
            ("git commit --no-verify -m x", Some("git_no_verify"), false),
            ("rm -rf target", Some("rm_recursive_force"), false),
            ("rm -r /tmp/x", Some("rm_recursive"), false),
            ("rm -f ~/.cache/x", Some("rm_force"), true),
            (
                "psql -c 'DROP TABLE users'",
                Some("sql_drop_truncate"),
                true,
            ),
            (
                "psql -c 'DELETE FROM users;'",
                Some("sql_delete_from"),
                true,
            ),
            ("kubectl delete pod x", Some("kubectl_delete"), true),
            ("terraform destroy", Some("terraform_destroy"), true),
        ];
        for (command, category, irreversible) in cases {
            assert_eq!(of(command), Some((category, irreversible)), "{command}");
        }
        assert_eq!(of("git clean -fdn"), None);
        assert_eq!(of("git push origin main"), None);
        assert_eq!(of("psql -c 'DELETE FROM users WHERE id = 1'"), None);
    }

    #[test]
    fn a_deletion_outside_the_working_directories_is_irreversible() {
        assert_eq!(of("rm ../other/file"), Some((None, true)));
        assert_eq!(of("rm notes.txt"), None);
        assert_eq!(
            of("cargo test && rm -rf $DIR"),
            Some((Some("rm_recursive_force"), true))
        );
        let note = Caution::of_command("git reset --hard", Path::new("/w"), None)
            .map(|caution| caution.note().to_owned());
        assert_eq!(
            note.as_deref(),
            Some("Note: may discard uncommitted changes")
        );
    }
}

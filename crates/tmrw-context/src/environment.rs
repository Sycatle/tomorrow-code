//! The environment of a session (ADR 0015): what differs from one worktree, machine or day to the
//! next. It opens the conversation after the project context, in a block of its own, out of the
//! system prompt and of the frozen context, which sessions in other worktrees and folders share in
//! the cache. It is written once, when the conversation starts, and the journal keeps it: a resume
//! sends the same bytes whatever changed since, as Claude Code's environment and date are a
//! snapshot of the start.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const OPENING: &str = "<system-reminder>\n# Environment\n";
/// The opening of the blocks that the journals of earlier versions hold.
const OLD_OPENING: &str = "<system-reminder>\n# environment\n";
const CLOSING: &str = "\n</system-reminder>\n";

/// What Claude Code 2.1.330 tells an agent in a worktree of its own, under its working directory.
const IN_WORKTREE: [&str; 2] = [
    "This is a git worktree \u{2014} an isolated copy of the repository. Run all commands from \
     this directory. Do NOT `cd` to the original repository root.",
    "The git stash stack is shared with the main checkout and all other worktrees, and other \
     Claude sessions may push or pop it concurrently. Never use bare `git stash` / `git stash \
     pop` \u{2014} you could pop another session's changes. Prefer a temporary WIP commit to set \
     work aside; if you must stash, use `git stash push -u -m \"<unique-tag>\"`, immediately \
     capture your entry's SHA via `git stash list --format='%H %gs'`, restore with `git stash \
     apply <sha>` (not pop), and afterwards drop the entry, re-finding its current \
     `stash@{n}` by tag first.",
];

/// What the environment block says. A plain record: [`Surroundings::probe`] reads it from the
/// machine, a test writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Surroundings {
    pub cwd: String,
    /// Whether `cwd` is a git worktree a subagent works in (`isolation: "worktree"`), apart
    /// from the checkout the session was launched in.
    pub worktree: bool,
    /// Where the `HEAD` of the repository that holds `cwd` points; `None` out of one.
    pub git: Option<GitHead>,
    /// The working directories beside `cwd`: `permissions.additionalDirectories`, then `--add-dir`.
    pub additional: Vec<String>,
    /// `linux`, `darwin` or `win32`: Node's names, which Claude Code gives.
    pub platform: String,
    /// The name of the user's shell; `None` when no variable names one.
    pub shell: Option<String>,
    /// `Linux 6.8.0-45-generic`; `None` where it cannot be read from a file.
    pub os_version: Option<String>,
    /// The day the session starts, `2026-12-02`, in UTC.
    pub date: String,
}

/// Where the `HEAD` of a repository points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHead {
    Branch(String),
    Detached,
}

impl Surroundings {
    /// What the machine, the shell `$SHELL` names and the folder `cwd` say now. It reads a few
    /// small files and starts no process: the session does not wait for `git`.
    pub fn probe(cwd: &Path, shell: Option<&str>) -> Self {
        Self {
            cwd: cwd.display().to_string(),
            worktree: false,
            git: GitHead::of(cwd),
            additional: Vec::new(),
            platform: match std::env::consts::OS {
                "macos" => "darwin",
                "windows" => "win32",
                other => other,
            }
            .to_owned(),
            shell: shell
                .and_then(|shell| Path::new(shell).file_name()?.to_str())
                .map(|name| name.trim_end_matches(".exe").to_ascii_lowercase())
                .filter(|name| !name.is_empty()),
            os_version: os_version(),
            date: utc_date(SystemTime::now()),
        }
    }
}

impl GitHead {
    /// The `HEAD` of the repository that holds `cwd`, read from its file: `.git` is a folder, or
    /// a file that names one (a worktree, a submodule). `None` out of a repository.
    fn of(cwd: &Path) -> Option<Self> {
        let dot_git = cwd
            .ancestors()
            .map(|dir| dir.join(".git"))
            .find(|git| git.exists())?;
        let git_dir = match std::fs::read_to_string(&dot_git) {
            Ok(pointer) => {
                let named = pointer.trim().strip_prefix("gitdir:")?.trim().to_owned();
                dot_git.parent()?.join(named)
            }
            Err(_) => dot_git,
        };
        let head = std::fs::read_to_string(git_dir.join("HEAD")).unwrap_or_default();
        Some(match head.trim().strip_prefix("ref: refs/heads/") {
            Some(branch) => Self::Branch(branch.to_owned()),
            None => Self::Detached,
        })
    }
}

#[cfg(target_os = "linux")]
fn os_version() -> Option<String> {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").ok()?;
    Some(format!("Linux {}", release.trim()))
}

#[cfg(not(target_os = "linux"))]
fn os_version() -> Option<String> {
    None
}

/// `2026-12-02` for `at`, in UTC: the civil date from the days since 1970-01-01 (Howard
/// Hinnant's algorithm).
fn utc_date(at: SystemTime) -> String {
    let days = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
        / 86_400;
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The environment block of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    surroundings: Surroundings,
    text: String,
}

impl Environment {
    /// The block that says `surroundings`, in the words of Claude Code 2.1.330.
    pub fn new(surroundings: &Surroundings) -> Self {
        let mut lines = vec![format!("Primary working directory: {}", surroundings.cwd)];
        if surroundings.worktree {
            lines.extend(IN_WORKTREE.map(str::to_owned));
        }
        lines.push(format!(
            "Is a git repository: {}",
            surroundings.git.is_some()
        ));
        match &surroundings.git {
            Some(GitHead::Branch(branch)) => lines.push(format!("Current branch: {branch}")),
            Some(GitHead::Detached) => lines.push("Current branch: HEAD (detached)".to_owned()),
            None => {}
        }
        // Claude Code nests the directories under their line.
        if !surroundings.additional.is_empty() {
            let nested = surroundings
                .additional
                .iter()
                .map(|dir| format!("\n  - {dir}"));
            lines.push(format!(
                "Additional working directories:{}",
                nested.collect::<String>()
            ));
        }
        lines.push(format!("Platform: {}", surroundings.platform));
        lines.extend(
            surroundings
                .shell
                .iter()
                .map(|shell| format!("Shell: {shell}")),
        );
        lines.extend(
            surroundings
                .os_version
                .iter()
                .map(|version| format!("OS Version: {version}")),
        );
        let mut text = format!("{OPENING}You have been invoked in the following environment: \n");
        for line in lines {
            text.push_str(" - ");
            text.push_str(&line);
            text.push('\n');
        }
        text.push_str("Today's date is ");
        text.push_str(&surroundings.date);
        text.push('.');
        text.push_str(CLOSING);
        Self {
            surroundings: surroundings.clone(),
            text,
        }
    }

    /// This block for an agent that works in the git worktree `path`: its working directory and
    /// branch are the worktree's, and the block says it is one; the other lines stay.
    pub fn in_worktree(&self, path: &Path) -> Self {
        Self::new(&Surroundings {
            cwd: path.display().to_string(),
            worktree: true,
            git: GitHead::of(path),
            ..self.surroundings.clone()
        })
    }

    /// The text of the block, which the session writes once, at its start.
    pub fn render(&self) -> &str {
        &self.text
    }

    /// Whether `text` is an environment block rendered by [`Environment::render`], as the
    /// journal holds it, this version's or an earlier one's.
    pub fn is_environment(text: &str) -> bool {
        text.starts_with(OPENING) || text.starts_with(OLD_OPENING)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn surroundings() -> Surroundings {
        Surroundings {
            cwd: "/work/project".into(),
            worktree: false,
            git: Some(GitHead::Branch("main".into())),
            additional: Vec::new(),
            platform: "linux".into(),
            shell: Some("bash".into()),
            os_version: Some("Linux 6.8.0".into()),
            date: "2026-12-02".into(),
        }
    }

    #[test]
    fn the_block_says_the_environment_in_claude_code_s_words_and_is_recognized() {
        let environment = Environment::new(&surroundings());

        assert_eq!(
            environment.render(),
            "<system-reminder>\n# Environment\nYou have been invoked in the following \
             environment: \n - Primary working directory: /work/project\n - Is a git \
             repository: true\n - Current branch: main\n - Platform: linux\n - Shell: bash\n \
             - OS Version: Linux 6.8.0\nToday's date is 2026-12-02.\n</system-reminder>\n"
        );
        assert!(Environment::is_environment(environment.render()));
        assert!(Environment::is_environment(
            "<system-reminder>\n# environment\nWorking directory: /w\n</system-reminder>\n"
        ));
        assert!(!Environment::is_environment("fix the bug"));
        assert!(!crate::Instructions::is_context(environment.render()));
    }

    #[test]
    fn the_added_directories_are_nested_under_their_line_after_the_branch() {
        let added = Environment::new(&Surroundings {
            additional: vec!["/work/shared".into(), "/work/docs".into()],
            ..surroundings()
        });
        assert!(added.render().contains(
            " - Current branch: main\n - Additional working directories:\n  - /work/shared\n  \
             - /work/docs\n - Platform: linux\n"
        ));
    }

    #[test]
    fn out_of_a_repository_and_without_a_shell_their_lines_are_left_out() {
        let outside = Environment::new(&Surroundings {
            git: None,
            shell: None,
            os_version: None,
            ..surroundings()
        });
        assert!(
            outside
                .render()
                .contains(" - Is a git repository: false\n - Platform: linux\nToday's")
        );
    }

    #[test]
    fn the_head_names_the_branch_of_a_folder_or_of_a_worktree_or_says_it_is_detached() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        assert_eq!(
            GitHead::of(&repo.join("src/deep")),
            Some(GitHead::Branch("feat/x".into()))
        );

        let worktree = dir.path().join("wt");
        let admin = repo.join(".git/worktrees/wt");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(admin.join("HEAD"), "0123456789abcdef\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();
        assert_eq!(GitHead::of(&worktree), Some(GitHead::Detached));
    }

    #[test]
    fn in_a_worktree_the_block_says_so_under_its_directory_and_names_its_branch() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("wt");
        let admin = dir.path().join("admin");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(admin.join("HEAD"), "ref: refs/heads/worktree-agent-a1\n").unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", admin.display()),
        )
        .unwrap();
        let launched = Environment::new(&Surroundings {
            additional: vec!["/work/shared".into()],
            ..surroundings()
        });

        let isolated = launched.in_worktree(&worktree);
        let text = isolated.render();
        let opening = format!(
            " - Primary working directory: {}\n - This is a git worktree \u{2014} an isolated \
             copy of the repository. Run all commands from this directory. Do NOT `cd` to the \
             original repository root.\n - The git stash stack is shared",
            worktree.display()
        );
        assert!(text.contains(&opening), "{text}");
        assert!(text.contains(
            "re-finding its current `stash@{n}` by tag first.\n - Is a git repository: true\n \
             - Current branch: worktree-agent-a1\n - Additional working directories:\n  - \
             /work/shared\n - Platform: linux\n"
        ));
        assert!(text.ends_with("Today's date is 2026-12-02.\n</system-reminder>\n"));
        assert!(!launched.render().contains("worktree"));
    }

    #[test]
    fn the_date_is_the_civil_day_in_utc() {
        let at = |secs| utc_date(UNIX_EPOCH + Duration::from_secs(secs));
        assert_eq!(at(0), "1970-01-01");
        assert_eq!(at(951_782_400), "2000-02-29");
        assert_eq!(at(1_796_212_800), "2026-12-02");
    }

    #[test]
    fn the_probe_names_the_shell_by_its_file() {
        let probed = Surroundings::probe(Path::new("/"), Some("/usr/bin/zsh"));
        assert_eq!(probed.shell.as_deref(), Some("zsh"));
        assert_eq!(probed.date.len(), 10);
        assert_eq!(Surroundings::probe(Path::new("/"), Some("")).shell, None);
    }
}

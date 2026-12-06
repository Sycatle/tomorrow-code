//! What proves a piece of work done: a commit, a green verification command, a pull request or a
//! capture. Proofs are taken from the calls the session really made (the command and what it
//! printed), never from what the model says, and a step of the plan marked completed gets those
//! made since it went in progress.

use serde::{Deserialize, Serialize};

use crate::narrative::Activity;

/// The characters of output a verification keeps, from its end.
const EXCERPT_CHARS: usize = 800;

/// One proof of work done.
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(rename = "WorkProof"))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Proof {
    /// A commit the session made. `repo` is the folder the command ran in when it named one
    /// (`cd dir &&`, `git -C dir`); `None` is the folder of the session.
    Commit {
        sha: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        repo: Option<String>,
    },
    /// A verification command (tests, check, build, lint) with its exit code and the end of
    /// what it printed.
    Check {
        command: String,
        exit_code: i32,
        excerpt: String,
    },
    /// A pull request the session opened or merged: `open` or `merged`.
    PullRequest { url: String, state: String },
    /// A capture of the screen, by its path.
    Capture { path: String },
}

impl Proof {
    /// The proof the call `name` with `input` gives, which answered `output` (`failed` when it
    /// ended in error). A verification that failed proves nothing.
    pub fn of(name: &str, input: &serde_json::Value, output: &str, failed: bool) -> Option<Self> {
        if name.to_ascii_lowercase().contains("screenshot") {
            let path = ["filePath", "file_path", "path", "savePath"]
                .iter()
                .find_map(|key| input.get(key).and_then(|path| path.as_str()))?;
            return (!failed).then(|| Self::Capture {
                path: path.to_owned(),
            });
        }
        let Activity::Running { command, .. } = Activity::of(name, input) else {
            return None;
        };
        if failed {
            return None;
        }
        let words: Vec<&str> = command.split_whitespace().collect();
        if let Some(commit) = commit_of(&words, output) {
            return Some(commit);
        }
        if words.windows(2).any(|pair| pair == ["gh", "pr"]) {
            let url = output
                .split_whitespace()
                .find(|word| word.starts_with("https://") && word.contains("/pull/"))?;
            let state = if words.contains(&"merge") {
                "merged"
            } else {
                "open"
            };
            return Some(Self::PullRequest {
                url: url.trim_end_matches(['.', ',']).to_owned(),
                state: state.to_owned(),
            });
        }
        verifies(&words).then(|| Self::Check {
            command: command.clone(),
            exit_code: 0,
            excerpt: excerpt(output),
        })
    }

    /// A word for the kind of proof, then what identifies it: `commit 1a2b3c4`.
    pub fn label(&self) -> String {
        match self {
            Self::Commit { sha, .. } => format!("commit {}", &sha[..sha.len().min(7)]),
            Self::Check {
                command, exit_code, ..
            } => format!("{command} → {exit_code}"),
            Self::PullRequest { url, state } => format!("PR {state} {url}"),
            Self::Capture { path } => format!("capture {path}"),
        }
    }
}

/// The commit a `git commit` printed: `[main 1a2b3c4] message`.
fn commit_of(words: &[&str], output: &str) -> Option<Proof> {
    let at = words.iter().position(|word| *word == "git")?;
    if !words[at..].contains(&"commit") {
        return None;
    }
    let sha = output.lines().find_map(|line| {
        let inside = line.trim().strip_prefix('[')?.split(']').next()?;
        let sha = inside.split_whitespace().last()?;
        (sha.len() >= 7 && sha.chars().all(|c| c.is_ascii_hexdigit())).then(|| sha.to_owned())
    })?;
    let repo = words
        .windows(2)
        .find(|pair| pair[0] == "-C" || pair[0] == "cd")
        .map(|pair| pair[1].trim_end_matches(['&', ';']).to_owned());
    Some(Proof::Commit { sha, repo })
}

/// Whether the command runs tests, a check, a build or a linter.
fn verifies(words: &[&str]) -> bool {
    const ALONE: &[&str] = &[
        "pytest", "tsc", "jest", "vitest", "eslint", "rspec", "phpunit", "ctest",
    ];
    const TOOLS: &[&str] = &[
        "cargo", "npm", "pnpm", "yarn", "bun", "go", "make", "just", "mvn", "gradle", "dotnet",
        "deno", "mix", "swift",
    ];
    const VERBS: &[&str] = &[
        "test",
        "check",
        "build",
        "clippy",
        "lint",
        "vet",
        "typecheck",
        "nextest",
        "verify",
    ];
    words.iter().enumerate().any(|(at, word)| {
        let word = word.rsplit('/').next().unwrap_or(word);
        ALONE.contains(&word)
            || (TOOLS.contains(&word)
                && words[at + 1..]
                    .iter()
                    .take(3)
                    .any(|verb| VERBS.iter().any(|known| verb.starts_with(known))))
    })
}

/// The end of the output of a verification, where its verdict is.
fn excerpt(output: &str) -> String {
    let output = output.trim_end();
    match output.char_indices().rev().nth(EXCERPT_CHARS - 1) {
        Some((at, _)) => format!("…{}", &output[at..]),
        None => output.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn bash(command: &str, output: &str, failed: bool) -> Option<Proof> {
        Proof::of("Bash", &json!({ "command": command }), output, failed)
    }

    #[test]
    fn a_commit_is_proved_by_the_sha_git_printed() {
        assert_eq!(
            bash(
                "git add -A && git commit -m 'fix: x'",
                "[main 1a2b3c4] fix: x\n 1 file changed",
                false
            ),
            Some(Proof::Commit {
                sha: "1a2b3c4".into(),
                repo: None
            })
        );
        assert_eq!(
            bash(
                "git -C /src/app commit -m x",
                "[detached HEAD 0f0f0f0f] x",
                false
            ),
            Some(Proof::Commit {
                sha: "0f0f0f0f".into(),
                repo: Some("/src/app".into())
            })
        );
        assert_eq!(bash("git commit -m x", "nothing to commit", false), None);
    }

    #[test]
    fn a_green_verification_proves_and_a_red_one_does_not() {
        let green = bash(
            "nice -n 19 cargo test -p tmrw-core",
            "test result: ok. 3 passed",
            false,
        );
        assert!(
            matches!(green, Some(Proof::Check { exit_code: 0, ref excerpt, .. }) if excerpt.contains("3 passed"))
        );
        assert_eq!(bash("cargo test", "Exit code 101\nfailed", true), None);
        assert_eq!(bash("ls -la", "total 0", false), None);
        assert!(bash("pnpm -C web/app check", "ok", false).is_some());
    }

    #[test]
    fn a_pull_request_and_a_capture_are_proofs() {
        assert_eq!(
            bash(
                "gh pr create --fill",
                "https://github.com/a/b/pull/12\n",
                false
            ),
            Some(Proof::PullRequest {
                url: "https://github.com/a/b/pull/12".into(),
                state: "open".into()
            })
        );
        assert_eq!(
            Proof::of(
                "mcp__chrome-devtools__take_screenshot",
                &json!({"filePath": "/tmp/a.png"}),
                "",
                false
            ),
            Some(Proof::Capture {
                path: "/tmp/a.png".into()
            })
        );
    }
}

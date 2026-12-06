//! The Code page of the web: the files of one project read from disk, its search and its git
//! state, and the two writes the page sends (`SaveFile`, `Commit`).

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use tmrw_web_types::{
    FileContent, FileHits, FilePreview, GitChange, GitMark, GitState, SearchHit, TreeEntry,
    Worktree,
};

/// What the tree and the search never show.
const HIDDEN: [&str; 5] = [".git", "target", "node_modules", "dist", ".DS_Store"];
/// A file larger than this does not open on the page.
const OPEN_MAX: u64 = 2_000_000;
/// The most files the quick open and the search walk through.
const FILES_MAX: usize = 4000;
/// The most files the search returns, and hits per file.
const SEARCH_FILES: usize = 30;
const SEARCH_HITS: usize = 8;
/// The lines a preview shows around what changed.
const PREVIEW_MARGIN: u32 = 8;

/// The most of a commit the page shows as a proof.
const PROOF_MAX: usize = 200_000;

/// One project's folder, as the Code page reads it.
pub struct Code {
    root: PathBuf,
}

impl Code {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// `path` inside the project, refused when it climbs out of it.
    fn inside(&self, path: &str) -> Result<PathBuf, String> {
        let relative = Path::new(path);
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(format!("not a path inside the project: {path}"));
        }
        Ok(self.root.join(relative))
    }

    /// The entries of `dir`, folders first, each with what git says of it.
    pub fn tree(&self, dir: &str) -> Result<Vec<TreeEntry>, String> {
        let base = self.inside(dir)?;
        let marks = self.marks();
        let mut entries: Vec<TreeEntry> = std::fs::read_dir(&base)
            .map_err(|error| error.to_string())?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                if HIDDEN.contains(&name.as_str()) {
                    return None;
                }
                let dir_entry = entry.file_type().ok()?.is_dir();
                let path = if dir.is_empty() {
                    name.clone()
                } else {
                    format!("{dir}/{name}")
                };
                let git = if dir_entry {
                    let prefix = format!("{path}/");
                    marks
                        .keys()
                        .any(|changed| changed.starts_with(&prefix))
                        .then_some(GitMark::Modified)
                } else {
                    marks.get(&path).copied()
                };
                Some(TreeEntry {
                    name,
                    path,
                    dir: dir_entry,
                    git,
                    session: None,
                })
            })
            .collect();
        entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.cmp(&b.name)));
        Ok(entries)
    }

    /// What `git show` says of the commit `sha` (a proof of work done), cut to 200 kB.
    pub fn show_commit(&self, sha: &str) -> Result<String, String> {
        if sha.len() < 7 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("not a commit: {sha}"));
        }
        let mut text = self.git(&["show", "--no-color", "--stat", "--patch", sha, "--"])?;
        if text.len() > PROOF_MAX {
            let cut = (0..=PROOF_MAX)
                .rev()
                .find(|at| text.is_char_boundary(*at))
                .unwrap_or(0);
            text.truncate(cut);
            text.push_str("\n…");
        }
        Ok(text)
    }

    /// The image of a capture (a proof of work done), when it lies in the project.
    pub fn capture(&self, path: &str) -> Result<(&'static str, Vec<u8>), String> {
        let relative = Path::new(path)
            .strip_prefix(&self.root)
            .map(|inside| inside.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_owned());
        let kind = match Path::new(&relative).extension().and_then(|e| e.to_str()) {
            Some("png") => "image/png",
            Some("jpg" | "jpeg") => "image/jpeg",
            Some("webp") => "image/webp",
            Some("gif") => "image/gif",
            _ => return Err(format!("not a capture: {path}")),
        };
        let full = self.inside(&relative)?;
        std::fs::read(full)
            .map(|bytes| (kind, bytes))
            .map_err(|error| error.to_string())
    }

    pub fn file(&self, path: &str) -> Result<FileContent, String> {
        let full = self.inside(path)?;
        let meta = std::fs::metadata(&full).map_err(|error| error.to_string())?;
        if meta.is_dir() {
            return Err(format!("{path} is a folder"));
        }
        let text = if meta.len() > OPEN_MAX {
            "// File too large to open here.".to_owned()
        } else {
            String::from_utf8_lossy(&std::fs::read(&full).map_err(|error| error.to_string())?)
                .into_owned()
        };
        Ok(FileContent {
            path: path.to_owned(),
            text,
            language: language(path).unwrap_or("text").to_owned(),
        })
    }

    /// A window around what git says changed in the file; the top of the file when nothing did.
    pub fn preview(&self, path: &str) -> Result<FilePreview, String> {
        let text = self.file(path)?.text;
        let lines: Vec<&str> = text.split('\n').collect();
        let changed: Vec<u32> = self
            .git(&["diff", "-U0", "HEAD", "--", path])
            .map(|diff| hunks(&diff))
            .unwrap_or_default();
        let last = lines.len() as u32;
        let (start, end) = match (changed.first(), changed.last()) {
            (Some(first), Some(end)) => (
                first.saturating_sub(PREVIEW_MARGIN).max(1),
                (end + PREVIEW_MARGIN).min(last),
            ),
            _ => (1, (2 * PREVIEW_MARGIN + 1).min(last)),
        };
        Ok(FilePreview {
            path: path.to_owned(),
            start,
            lines: lines
                .get(start as usize - 1..end as usize)
                .unwrap_or_default()
                .iter()
                .map(|line| (*line).to_owned())
                .collect(),
            changed,
        })
    }

    /// The files of the project, as git lists them (ignored ones left out), or as found on disk.
    pub fn files(&self) -> Vec<String> {
        let listed = self.git(&["ls-files", "--cached", "--others", "--exclude-standard"]);
        let mut files: Vec<String> = match listed {
            Ok(out) => out
                .lines()
                .filter(|path| !path.split('/').any(|part| HIDDEN.contains(&part)))
                .map(str::to_owned)
                .collect(),
            Err(_) => {
                let mut found = Vec::new();
                self.walk("", &mut found);
                found
            }
        };
        files.truncate(FILES_MAX);
        files
    }

    fn walk(&self, dir: &str, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(self.root.join(dir)) else {
            return;
        };
        for entry in entries.flatten() {
            if out.len() >= FILES_MAX {
                return;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if HIDDEN.contains(&name.as_str()) {
                continue;
            }
            let path = if dir.is_empty() {
                name
            } else {
                format!("{dir}/{name}")
            };
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                self.walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }

    /// The lines that hold `query`, ignoring case, in the text files of the project.
    pub fn search(&self, query: &str) -> Vec<FileHits> {
        if query.chars().count() < 2 {
            return Vec::new();
        }
        let needle = query.to_lowercase();
        let mut results = Vec::new();
        for path in self.files() {
            if language(&path).is_none() && !path.ends_with("CLAUDE.md") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(self.root.join(&path)) else {
                continue;
            };
            let hits: Vec<SearchHit> = text
                .lines()
                .enumerate()
                .filter(|(_, line)| line.to_lowercase().contains(&needle))
                .take(SEARCH_HITS)
                .map(|(index, line)| SearchHit {
                    line: index as u32 + 1,
                    text: line.trim().chars().take(160).collect(),
                })
                .collect();
            if !hits.is_empty() {
                results.push(FileHits { path, hits });
                if results.len() >= SEARCH_FILES {
                    break;
                }
            }
        }
        results
    }

    /// The branch, how far it is ahead of its upstream, the changed files, and `worktrees`.
    pub fn git_state(&self, worktrees: Vec<Worktree>) -> GitState {
        let branch = self
            .git(&["branch", "--show-current"])
            .map(|out| out.trim().to_owned())
            .ok()
            .filter(|branch| !branch.is_empty())
            .unwrap_or_else(|| "HEAD".to_owned());
        let ahead = self
            .git(&["rev-list", "--count", "@{upstream}..HEAD"])
            .ok()
            .and_then(|out| out.trim().parse().ok())
            .unwrap_or(0);
        let mut changes: Vec<GitChange> = self
            .marks()
            .into_iter()
            .map(|(path, mark)| GitChange {
                mark,
                path,
                note: None,
            })
            .collect();
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        changes.truncate(200);
        GitState {
            branch,
            ahead,
            changes,
            worktrees,
        }
    }

    /// `SaveFile`: the text the editor sent, written over the file.
    pub fn save(&self, path: &str, text: &str) -> Result<(), String> {
        let full = self.inside(path)?;
        if path.is_empty() || full.is_dir() {
            return Err(format!("{path} is not a file"));
        }
        std::fs::write(full, text).map_err(|error| error.to_string())
    }

    /// `Commit`: every change of the working tree, in one commit.
    pub fn commit(&self, message: &str) -> Result<(), String> {
        if message.trim().is_empty() {
            return Err("the commit has no message".to_owned());
        }
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "--message", message])
            .map(drop)
    }

    /// What `git status` says of each changed file, by path from the root.
    fn marks(&self) -> HashMap<String, GitMark> {
        let Ok(out) = self.git(&["status", "--porcelain=v1", "-uall"]) else {
            return HashMap::new();
        };
        out.lines()
            .filter(|line| line.len() > 3)
            .map(|line| {
                let code = &line[..2];
                let mark = if code.contains('D') {
                    GitMark::Deleted
                } else if code == "??" {
                    GitMark::Untracked
                } else if code.contains('A') {
                    GitMark::Added
                } else {
                    GitMark::Modified
                };
                let path = &line[3..];
                let path = path.rsplit_once(" -> ").map_or(path, |(_, to)| to);
                (path.trim_matches('"').to_owned(), mark)
            })
            .collect()
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(&self.root)
            .output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }
}

/// The highlighting of a file by its extension; `None` for one the page does not color.
fn language(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_str()?;
    Some(match extension {
        "rs" => "rust",
        "ts" | "tsx" | "js" | "mjs" => "typescript",
        "json" => "json",
        "md" => "markdown",
        "toml" => "toml",
        "sh" => "shell",
        "css" | "html" => "text",
        _ => return None,
    })
}

/// The new-side lines a `-U0` diff touches.
fn hunks(diff: &str) -> Vec<u32> {
    diff.lines()
        .filter_map(|line| line.strip_prefix("@@ -")?.split_once(" +"))
        .filter_map(|(_, rest)| rest.split_once(" @@").map(|(range, _)| range))
        .flat_map(|range| {
            let (start, count) = range.split_once(',').unwrap_or((range, "1"));
            let start: u32 = start.parse().unwrap_or(0);
            let count: u32 = count.parse().unwrap_or(0);
            start..start + count.max(u32::from(start > 0 && count == 0))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn the_page_reads_searches_saves_and_commits_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "--quiet", "--initial-branch=main"]);
        git(root, &["config", "user.name", "t"]);
        git(root, &["config", "user.email", "t@t"]);
        std::fs::create_dir(root.join("src")).unwrap();
        let body: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        std::fs::write(root.join("src/main.rs"), &body).unwrap();
        std::fs::create_dir(root.join("target")).unwrap();
        std::fs::write(root.join("target/out"), "x").unwrap();
        git(root, &["add", "--all"]);
        git(root, &["commit", "--quiet", "-m", "first"]);
        let code = Code::new(root.to_path_buf());

        let top = code.tree("").unwrap();
        assert_eq!(top.len(), 1, "target stays hidden: {top:?}");
        assert!(top[0].dir && top[0].git.is_none());

        code.save("src/main.rs", &body.replace("line 20\n", "changed\n"))
            .unwrap();
        assert_eq!(code.tree("").unwrap()[0].git, Some(GitMark::Modified));
        assert_eq!(code.tree("src").unwrap()[0].git, Some(GitMark::Modified));
        let preview = code.preview("src/main.rs").unwrap();
        assert_eq!(preview.changed, vec![20]);
        assert_eq!(preview.start, 12);
        assert_eq!(preview.lines.len(), 17);
        assert_eq!(code.file("src/main.rs").unwrap().language, "rust");

        let hits = code.search("CHANGED");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].hits[0].line, 20);
        assert!(code.files().contains(&"src/main.rs".to_owned()));

        let state = code.git_state(Vec::new());
        assert_eq!(state.branch, "main");
        assert_eq!(state.changes.len(), 1);
        code.commit("change line 20").unwrap();
        assert!(code.git_state(Vec::new()).changes.is_empty());

        assert!(code.file("../escape").is_err());
        assert!(code.save("/etc/passwd", "no").is_err());
        assert!(code.commit("  ").is_err());

        let head = code.git(&["rev-parse", "HEAD"]).unwrap();
        let shown = code.show_commit(head.trim()).unwrap();
        assert!(
            shown.contains("change line 20") && shown.contains("+changed"),
            "{shown}"
        );
        assert!(code.show_commit("--output=/tmp/x").is_err());
        std::fs::write(root.join("shot.png"), b"png").unwrap();
        let shot = root.join("shot.png").display().to_string();
        assert_eq!(code.capture(&shot).unwrap(), ("image/png", b"png".to_vec()));
        assert!(code.capture("/etc/passwd").is_err());
    }
}

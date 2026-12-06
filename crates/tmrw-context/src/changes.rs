//! The instruction files that change while a session runs. The context message keeps its bytes
//! (ADR 0015): what changed goes after the next prompt, the shorter of a unified diff and the new
//! content for each file, with the header of Claude Code 2.1.330. The index of the auto memory
//! stays as the session found it.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use similar::TextDiff;

use crate::instructions::{
    InstructionFile, Instructions, NO_LONGER_PRESENT, Reader, Scope, Sources, heading,
    project_dirs, render_file, sections,
};
use crate::nested::deliveries;

/// Opens the notice, after Claude Code, whose copies replace the earlier ones.
const HEADER: &str = "These instruction files changed — each change applies to its earlier \
copy, and the instructions preamble above still applies:";

/// The instruction files of the session as the model last read them, and where to read them
/// again.
#[derive(Debug, Clone)]
pub struct Changes {
    managed: Option<PathBuf>,
    user_dirs: Vec<PathBuf>,
    home: Option<PathBuf>,
    cwd: PathBuf,
    additional: Vec<PathBuf>,
    excludes: Vec<String>,
    known: Vec<InstructionFile>,
    /// The files known and the directories a new file would appear in, with their [`Stamp`] when
    /// the files were last read: while they hold, nothing is read again.
    watched: Vec<(PathBuf, Stamp)>,
    /// The files delivered on demand (a subdirectory's, a rule with `paths:`), as the model
    /// last read them, with their [`Stamp`] then.
    delivered: Vec<(InstructionFile, Stamp)>,
    /// Whether `known` came from the journal of a resumed conversation, not from the disk: the
    /// files are read again whatever the stamps say.
    recalled: bool,
}

/// The modification time and the size of a path, if it exists.
type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl Changes {
    /// Follows the files of `instructions`, read from `sources`.
    pub fn new(sources: &Sources<'_>, instructions: &Instructions) -> Self {
        let mut changes = Self {
            managed: sources.managed.map(Path::to_path_buf),
            user_dirs: sources
                .user_dirs
                .iter()
                .map(|dir| dir.to_path_buf())
                .collect(),
            home: sources.home.map(Path::to_path_buf),
            cwd: sources.cwd.to_path_buf(),
            additional: sources
                .additional
                .iter()
                .map(|dir| dir.to_path_buf())
                .collect(),
            excludes: sources.excludes.to_vec(),
            known: instructions
                .files()
                .iter()
                .filter(|file| file.scope != Scope::AutoMem)
                .cloned()
                .collect(),
            watched: Vec::new(),
            delivered: Vec::new(),
            recalled: false,
        };
        changes.watch();
        changes
    }

    /// Stamps the known files and the directories a new one would appear in.
    fn watch(&mut self) {
        let mut paths = self
            .known
            .iter()
            .flat_map(|file| {
                [
                    Some(file.path.clone()),
                    file.path.parent().map(Path::to_path_buf),
                ]
            })
            .flatten()
            .collect::<Vec<_>>();
        for dir in project_dirs(&self.cwd) {
            paths.extend([
                dir.to_path_buf(),
                dir.join(".claude"),
                dir.join(".claude/rules"),
            ]);
        }
        for dir in &self.additional {
            paths.extend([dir.clone(), dir.join(".claude"), dir.join(".claude/rules")]);
        }
        for dir in &self.user_dirs {
            paths.extend([dir.clone(), dir.join("rules")]);
        }
        if let Some(dir) = &self.managed {
            paths.extend([dir.clone(), dir.join(".claude/rules")]);
        }
        paths.sort();
        paths.dedup();
        self.watched = paths
            .into_iter()
            .map(|path| {
                let stamp = stamp(&path);
                (path, stamp)
            })
            .collect();
    }

    /// Reads the files again and says what changed since the model last read them, if anything.
    pub fn check(&mut self) -> Option<String> {
        let recalled = std::mem::take(&mut self.recalled);
        let mut pieces = self.check_context(recalled);
        pieces.extend(self.check_delivered(recalled));
        (!pieces.is_empty()).then(|| format!("{HEADER}\n\n{}", pieces.join("\n\n")))
    }

    /// What changed among the files of the context message.
    fn check_context(&mut self, recalled: bool) -> Vec<String> {
        if !recalled && self.watched.iter().all(|(path, was)| stamp(path) == *was) {
            return Vec::new();
        }
        let now = self.with_sources(|sources| Instructions::load(sources).into_files());
        if now == self.known {
            self.watch();
            return Vec::new();
        }
        let mut pieces = Vec::new();
        for file in &now {
            match self.known.iter().find(|old| old.path == file.path) {
                Some(old) if old.content == file.content => {}
                Some(old) => pieces.push(change(old, file)),
                None => pieces.push(whole(file)),
            }
        }
        for old in &self.known {
            if !now.iter().any(|file| file.path == old.path) {
                pieces.push(format!("{NO_LONGER_PRESENT}{}", old.path.display()));
            }
        }
        self.known = now;
        self.watch();
        pieces
    }

    /// What changed among the files delivered on demand, as Claude Code 2.1.330 tells them.
    fn check_delivered(&mut self, recalled: bool) -> Vec<String> {
        let mut pieces = Vec::new();
        let mut kept = Vec::new();
        for (old, was) in std::mem::take(&mut self.delivered) {
            let now = stamp(&old.path);
            if !recalled && now == was {
                kept.push((old, was));
                continue;
            }
            let Some(new) = self.reread(&old) else {
                pieces.push(format!("{NO_LONGER_PRESENT}{}", old.path.display()));
                continue;
            };
            // A copy recalled from the journal may run into another reminder of its notice.
            let same = old.content == new.content
                || old
                    .content
                    .strip_prefix(&new.content)
                    .is_some_and(|rest| rest.starts_with("\n\n"));
            if !same {
                pieces.push(change(&old, &new));
            }
            kept.push((new, now));
        }
        self.delivered = kept;
        pieces
    }

    /// `file` as the disk holds it now, imports aside; `None` if it is gone.
    fn reread(&self, file: &InstructionFile) -> Option<InstructionFile> {
        self.with_sources(|sources| {
            let mut reader = Reader::new(sources);
            reader.read(&file.path, file.scope, 0);
            reader
                .take_files()
                .into_iter()
                .find(|read| read.path == file.path)
        })
    }

    /// `run` with the sources the files are read from, without the auto memory.
    fn with_sources<R>(&self, run: impl FnOnce(&Sources<'_>) -> R) -> R {
        let user_dirs = self
            .user_dirs
            .iter()
            .map(PathBuf::as_path)
            .collect::<Vec<_>>();
        let additional = self
            .additional
            .iter()
            .map(PathBuf::as_path)
            .collect::<Vec<_>>();
        run(&Sources {
            managed: self.managed.as_deref(),
            user_dirs: &user_dirs,
            home: self.home.as_deref(),
            cwd: &self.cwd,
            additional: &additional,
            excludes: &self.excludes,
            memory: None,
            group: None,
        })
    }

    /// Follows the files `notice` delivered on demand, as the session read others: a change to
    /// one is told after the next prompt.
    pub fn follow(&mut self, notice: &str) {
        for (path, content) in deliveries(notice)
            .map(|(_, copies)| copies)
            .unwrap_or_default()
        {
            let stamp = stamp(&path);
            self.deliver(path, content, stamp);
        }
    }

    /// The files followed that were delivered on demand.
    pub fn delivered_paths(&self) -> impl Iterator<Item = &Path> {
        self.delivered.iter().map(|(file, _)| file.path.as_path())
    }

    fn deliver(&mut self, path: PathBuf, content: String, stamp: Stamp) {
        let scope = self.scope_of(&path);
        self.delivered.retain(|(file, _)| file.path != path);
        self.delivered.push((
            InstructionFile {
                path,
                scope,
                content,
                parent: None,
            },
            stamp,
        ));
    }

    /// Whose instructions a file delivered on demand holds, from where it is.
    fn scope_of(&self, path: &Path) -> Scope {
        if path
            .file_name()
            .is_some_and(|name| name == "CLAUDE.local.md")
        {
            Scope::Local
        } else if self
            .managed
            .as_ref()
            .is_some_and(|dir| path.starts_with(dir))
        {
            Scope::Managed
        } else if self.user_dirs.iter().any(|dir| path.starts_with(dir)) {
            Scope::User
        } else {
            Scope::Project
        }
    }
}

impl Changes {
    /// Takes up `notice`, what a resumed conversation told the model apart from the prompts: its
    /// context message gives the files as the model first read them, and each notice of a change
    /// since, as they became. A file changed between the two sessions is then told after the
    /// next prompt. Any other notice changes nothing.
    pub fn recall(&mut self, notice: &str) {
        // The files delivered on demand come after what the same notice said of the others.
        let notice = match deliveries(notice) {
            Some((at, copies)) => {
                for (path, content) in copies {
                    self.deliver(path, content, None);
                }
                self.recalled = true;
                notice[..at].trim_end()
            }
            None => notice,
        };
        if let Some(files) = Instructions::shown(notice) {
            self.known = files
                .into_iter()
                .filter(|file| file.scope != Scope::AutoMem)
                .collect();
        } else if let Some(pieces) = notice.strip_prefix(HEADER) {
            for piece in sections(pieces) {
                self.take_up(piece);
            }
        } else {
            return;
        }
        self.recalled = true;
    }

    /// One piece of a notice of a change: a file in full, its diff, or its name if it is gone.
    fn take_up(&mut self, piece: &str) {
        if let Some(gone) = piece.strip_prefix(NO_LONGER_PRESENT) {
            self.known.retain(|file| file.path != Path::new(gone));
            self.delivered
                .retain(|(file, _)| file.path != Path::new(gone));
            return;
        }
        let Some((line, body)) = piece.split_once("\n\n") else {
            return;
        };
        if let Some((path, scope)) = heading(line, "Contents of ") {
            if let Some((file, _)) = self
                .delivered
                .iter_mut()
                .find(|(file, _)| file.path == path)
            {
                file.content = body.to_owned();
                return;
            }
            match self.known.iter_mut().find(|file| file.path == path) {
                Some(file) => {
                    file.scope = scope;
                    file.content = body.to_owned();
                }
                None => self.known.push(InstructionFile {
                    path: path.to_path_buf(),
                    scope,
                    content: body.to_owned(),
                    parent: None,
                }),
            }
        } else if let Some((path, _)) = heading(line, "Changes to ")
            && let Some(diff) = body
                .strip_prefix("```diff\n")
                .and_then(|diff| diff.strip_suffix("```"))
            && let Some(file) = self
                .known
                .iter_mut()
                .chain(self.delivered.iter_mut().map(|(file, _)| file))
                .find(|file| file.path == path)
            && let Some(content) = patched(&file.content, diff)
        {
            file.content = content;
        }
    }
}

/// `old` with the unified `diff` that [`change`] wrote applied; `None` if they do not match.
fn patched(old: &str, diff: &str) -> Option<String> {
    let lines = old.split_inclusive('\n').collect::<Vec<_>>();
    let mut out = String::new();
    let mut at = 0;
    let mut in_hunk = false;
    let mut added = false;
    for line in diff.lines() {
        if let Some(range) = line.strip_prefix("@@ -") {
            let range = range.split(' ').next()?;
            let (start, count) = range.split_once(',').unwrap_or((range, "1"));
            let start = start.parse::<usize>().ok()?;
            // An empty range names the line before it.
            let before = if count == "0" {
                start
            } else {
                start.saturating_sub(1)
            };
            out.push_str(&lines.get(at..before)?.concat());
            at = before;
            in_hunk = true;
            added = false;
            continue;
        }
        if !in_hunk {
            continue;
        }
        let was_added = std::mem::replace(&mut added, false);
        match line.split_at_checked(1) {
            Some(("+", text)) => {
                out.push_str(text);
                out.push('\n');
                added = true;
            }
            Some(("-", _)) => at += 1,
            Some((" ", _)) => {
                out.push_str(lines.get(at)?);
                at += 1;
            }
            // `\ No newline at end of file` after an added line: that line ends the text.
            Some(("\\", _)) if was_added => {
                out.pop();
            }
            _ => {}
        }
    }
    out.push_str(&lines.get(at..)?.concat());
    Some(out)
}

/// The new content of `file`, as the context message shows a file.
fn whole(file: &InstructionFile) -> String {
    let mut text = String::new();
    render_file(&mut text, file);
    text
}

/// The shorter of a unified diff from `old` to `new` and the new content.
fn change(old: &InstructionFile, new: &InstructionFile) -> String {
    let path = new.path.display().to_string();
    let diff = TextDiff::from_lines(&old.content, &new.content)
        .unified_diff()
        .context_radius(3)
        .header(&path, &path)
        .to_string();
    let diff = format!(
        "Changes to {path} ({}):\n\n```diff\n{diff}```",
        new.scope.description()
    );
    let whole = whole(new);
    if diff.len() < whole.len() {
        diff
    } else {
        whole
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn open(root: &Path) -> Changes {
        let sources = Sources {
            managed: None,
            user_dirs: &[],
            home: None,
            cwd: root,
            additional: &[],
            excludes: &[],
            memory: None,
            group: None,
        };
        Changes::new(&sources, &Instructions::load(&sources))
    }

    #[test]
    fn nothing_changed_says_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("CLAUDE.md"), "one").unwrap();
        assert_eq!(open(dir.path()).check(), None);
    }

    #[test]
    fn a_changed_file_comes_as_the_shorter_of_its_diff_and_its_content_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("CLAUDE.md");
        let long = (1..=40).map(|n| format!("line {n}\n")).collect::<String>();
        fs::write(&file, &long).unwrap();
        let mut changes = open(dir.path());
        fs::write(&file, long.replace("line 20\n", "line twenty\n")).unwrap();
        let text = changes.check().unwrap();
        assert!(text.starts_with(HEADER), "{text}");
        assert!(text.contains("-line 20\n+line twenty\n"), "{text}");
        assert!(!text.contains("line 1\n"), "{text}");
        assert_eq!(changes.check(), None);

        fs::write(&file, "short").unwrap();
        let text = changes.check().unwrap();
        assert!(
            text.ends_with(&format!(
                "Contents of {} (project instructions, checked into the codebase):\n\nshort",
                file.display()
            )),
            "{text}"
        );
    }

    #[test]
    fn a_new_and_a_removed_file_are_told() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("CLAUDE.md");
        fs::write(&file, "one").unwrap();
        let mut changes = open(dir.path());
        fs::remove_file(&file).unwrap();
        fs::write(dir.path().join("CLAUDE.local.md"), "mine").unwrap();
        let text = changes.check().unwrap();
        assert!(text.contains("CLAUDE.local.md (user's private project instructions"));
        assert!(text.ends_with(&format!(
            "Instructions no longer present: {}",
            file.display()
        )));
    }

    /// A resumed session: the context message of the first, and the notices it told after.
    fn resumed(root: &Path, told: &[String]) -> Changes {
        let mut changes = open(root);
        for notice in told {
            changes.recall(notice);
        }
        changes
    }

    fn context(root: &Path) -> String {
        let sources = Sources {
            managed: None,
            user_dirs: &[],
            home: None,
            cwd: root,
            additional: &[],
            excludes: &[],
            memory: None,
            group: None,
        };
        let text = Instructions::load(&sources).render().unwrap();
        text.strip_prefix("<system-reminder>\n")
            .and_then(|text| text.strip_suffix("\n</system-reminder>"))
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_file_changed_between_two_sessions_is_told_at_the_resume_and_once() {
        let dir = tempfile::tempdir().unwrap();
        let (file, local) = (
            dir.path().join("CLAUDE.md"),
            dir.path().join("CLAUDE.local.md"),
        );
        let long = (1..=40).map(|n| format!("line {n}\n")).collect::<String>();
        fs::write(&file, &long).unwrap();
        fs::write(
            &local,
            "mine\n\nContents of nothing (not a heading):\n\nstill mine",
        )
        .unwrap();
        let first = context(dir.path());
        assert_eq!(
            resumed(dir.path(), std::slice::from_ref(&first)).check(),
            None
        );

        // Told in the first session: a diff, then a file in full.
        let mut changes = open(dir.path());
        fs::write(&file, long.replace("line 20\n", "line twenty\n")).unwrap();
        let diff = changes.check().unwrap();
        assert!(diff.contains("```diff"), "{diff}");
        fs::write(&local, "short").unwrap();
        let whole = changes.check().unwrap();
        let told = [first.clone(), diff, whole];
        assert_eq!(resumed(dir.path(), &told).check(), None);

        // Changed while no session ran: told after the first prompt of the resume, once.
        fs::write(&file, long.replace("line 40\n", "line forty")).unwrap();
        fs::remove_file(&local).unwrap();
        let mut changes = resumed(dir.path(), &told);
        let text = changes.check().unwrap();
        assert!(text.contains("-line twenty\n+line 20\n"), "{text}");
        assert!(
            text.contains("-line 40\n") && text.contains("+line forty"),
            "{text}"
        );
        assert!(text.ends_with(&format!(
            "Instructions no longer present: {}",
            local.display()
        )));
        assert_eq!(changes.check(), None);
    }

    #[test]
    fn a_diff_applies_to_the_text_it_was_made_from() {
        let old = (1..=12).map(|n| format!("l{n}\n")).collect::<String>();
        for new in [
            old.replace("l1\n", "first\n"),
            old.replace("l12\n", "last"),
            format!("{old}more"),
            old.replace("l6\nl7\n", ""),
            old.trim_end().to_owned(),
        ] {
            let diff = TextDiff::from_lines(&old, &new)
                .unified_diff()
                .context_radius(3)
                .header("a", "a")
                .to_string();
            assert_eq!(
                patched(&old, &diff).as_deref(),
                Some(new.as_str()),
                "{diff}"
            );
        }
    }
}

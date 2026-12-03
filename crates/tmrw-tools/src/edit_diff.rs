//! The files a Bash command changed, as Claude Code's `bashEditDiff` (`bashEditDiffEnabled`): the
//! tree of the project before the command and after it, compared in the shadow git. The host
//! shows it and `PostToolUse` hooks read it in `tool_response`; it never reaches the model.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::shadow::{ShadowRepo, ShadowTree};

/// The files shown with their hunks, at most: the others are counted in `moreFiles`.
const SHOWN_FILES: usize = 5;
/// A file whose hunks hold this many lines or more is counted, not shown.
const MAX_FILE_LINES: usize = 400;
/// The paths listed in `changedFiles`, at most.
const MAX_CHANGED_FILES: usize = 200;

/// What a Bash command changed in the files of the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashEditDiff {
    files: Vec<FileDiff>,
    /// The changed files not in `files`.
    more_files: usize,
    /// The absolute paths of the changed files, shown or not, [`MAX_CHANGED_FILES`] at most.
    changed_files: Vec<String>,
}

impl BashEditDiff {
    /// Reads `patch`, git's unified diff of the work tree `root` without renames; `None` when it
    /// holds no file.
    fn read(root: &Path, patch: &str) -> Option<Self> {
        let parsed = Parsed::read(patch).into_files();
        if parsed.is_empty() {
            return None;
        }
        let total = parsed.len();
        let absolute = |path: &str| root.join(path).to_string_lossy().into_owned();
        let changed_files = parsed
            .iter()
            .take(MAX_CHANGED_FILES)
            .map(|file| absolute(&file.path))
            .collect();
        // As Claude Code: the empty files created or deleted first, then those with hunks.
        let (empty, rest): (Vec<_>, Vec<_>) = parsed
            .into_iter()
            .filter(|file| !file.binary)
            .partition(|file| file.hunks.is_empty() && file.status != Status::Modified);
        let shown = rest
            .into_iter()
            .filter(|file| {
                !file.hunks.is_empty()
                    && file
                        .hunks
                        .iter()
                        .map(|hunk| hunk.lines.len())
                        .sum::<usize>()
                        < MAX_FILE_LINES
            })
            .collect::<Vec<_>>();
        let files = empty
            .into_iter()
            .chain(shown)
            .take(SHOWN_FILES)
            .map(|file| FileDiff {
                file_path: absolute(&file.path),
                created: file.created(),
                deleted: file.deleted(),
                hunks: file.hunks,
            })
            .collect::<Vec<_>>();
        Some(Self {
            more_files: total - files.len(),
            files,
            changed_files,
        })
    }

    /// The files shown with their hunks.
    pub fn files(&self) -> &[FileDiff] {
        &self.files
    }

    /// The changed files not shown.
    pub fn more_files(&self) -> usize {
        self.more_files
    }

    /// The absolute paths of the changed files, shown or not.
    pub fn changed_files(&self) -> &[String] {
        &self.changed_files
    }
}

/// One changed file and its hunks; a binary file has none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    file_path: String,
    hunks: Vec<Hunk>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    created: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    deleted: bool,
}

impl FileDiff {
    pub fn path(&self) -> &str {
        &self.file_path
    }

    pub fn hunks(&self) -> &[Hunk] {
        &self.hunks
    }

    pub fn created(&self) -> bool {
        self.created
    }

    pub fn deleted(&self) -> bool {
        self.deleted
    }
}

/// A hunk as Claude Code structures it: where it starts on each side, how many lines it spans,
/// and its lines with their ` `, `-` or `+` mark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hunk {
    old_start: u32,
    old_lines: u32,
    new_start: u32,
    new_lines: u32,
    lines: Vec<String>,
}

impl Hunk {
    /// Reads the header `@@ -a,b +c,d @@`; a count left out is 1.
    fn header(line: &str) -> Option<Self> {
        let mut ranges = line.strip_prefix("@@ -")?.split(' ');
        let (old_start, old_lines) = range(ranges.next()?)?;
        let (new_start, new_lines) = range(ranges.next()?.strip_prefix('+')?)?;
        Some(Self {
            old_start,
            old_lines,
            new_start,
            new_lines,
            lines: Vec::new(),
        })
    }

    /// The first line on the old side.
    pub fn old_start(&self) -> u32 {
        self.old_start
    }

    pub fn old_lines(&self) -> u32 {
        self.old_lines
    }

    /// The first line on the new side.
    pub fn new_start(&self) -> u32 {
        self.new_start
    }

    pub fn new_lines(&self) -> u32 {
        self.new_lines
    }

    /// The lines, each with its mark.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// The hunk as a patch holds it: its header, then its lines.
    pub(crate) fn patch(&self) -> String {
        let mut patch = format!(
            "@@ -{},{} +{},{} @@\n",
            self.old_start, self.old_lines, self.new_start, self.new_lines
        );
        for line in &self.lines {
            patch.push_str(line);
            patch.push('\n');
        }
        patch
    }

    /// The lines it adds and removes.
    pub fn counts(&self) -> (usize, usize) {
        self.lines.iter().fold((0, 0), |(added, removed), line| {
            match line.as_bytes().first() {
                Some(b'+') => (added + 1, removed),
                Some(b'-') => (added, removed + 1),
                _ => (added, removed),
            }
        })
    }
}

fn range(text: &str) -> Option<(u32, u32)> {
    match text.split_once(',') {
        Some((start, lines)) => Some((start.parse().ok()?, lines.parse().ok()?)),
        None => Some((text.parse().ok()?, 1)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Created,
    Deleted,
    Modified,
}

/// One file of a patch as git wrote it.
pub(crate) struct PatchFile {
    path: String,
    status: Status,
    binary: bool,
    hunks: Vec<Hunk>,
}

impl PatchFile {
    /// The path from the root of the work tree.
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn created(&self) -> bool {
        self.status == Status::Created
    }

    pub(crate) fn deleted(&self) -> bool {
        self.status == Status::Deleted
    }

    pub(crate) fn binary(&self) -> bool {
        self.binary
    }

    /// Its hunks, in the order of the file.
    pub(crate) fn into_hunks(self) -> Vec<Hunk> {
        self.hunks
    }
}

/// The files of a patch, in its order.
pub(crate) struct Parsed(Vec<PatchFile>);

impl Parsed {
    /// Its files, in its order.
    pub(crate) fn into_files(self) -> Vec<PatchFile> {
        self.0
    }

    pub(crate) fn read(patch: &str) -> Self {
        let mut files: Vec<PatchFile> = Vec::new();
        for line in patch.lines() {
            if let Some(names) = line.strip_prefix("diff --git ") {
                files.push(PatchFile {
                    path: path_of(names),
                    status: Status::Modified,
                    binary: false,
                    hunks: Vec::new(),
                });
                continue;
            }
            let Some(file) = files.last_mut() else {
                continue;
            };
            match file.hunks.last_mut() {
                // In a hunk until the next file: a line there is never a header.
                Some(hunk) if !line.starts_with("@@ ") => hunk.lines.push(line.to_owned()),
                _ if line.starts_with("@@ ") => file.hunks.extend(Hunk::header(line)),
                _ if line.starts_with("new file mode") => file.status = Status::Created,
                _ if line.starts_with("deleted file mode") => file.status = Status::Deleted,
                _ if line.starts_with("Binary files ") => file.binary = true,
                _ => {}
            }
        }
        Self(files)
    }
}

/// The path of `a/<path> b/<path>`, the same on both sides without renames; git quotes a path
/// with a control character or a quote, C style.
fn path_of(names: &str) -> String {
    if names.starts_with('"') {
        let end = closing_quote(names).unwrap_or(names.len());
        let quoted = &names[1..end.max(1)];
        let unquoted = unquote(quoted);
        return unquoted.strip_prefix("a/").unwrap_or(&unquoted).to_owned();
    }
    // `a/` + path + ` b/` + path.
    let len = names.len().saturating_sub(5) / 2;
    names.get(2..2 + len).unwrap_or(names).to_owned()
}

fn closing_quote(text: &str) -> Option<usize> {
    let mut escaped = false;
    for (at, ch) in text.char_indices().skip(1) {
        match ch {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(at),
            _ => {}
        }
    }
    None
}

/// Undoes git's C-style quoting: `\t`, `\n`, `\"`, `\\` and octal bytes.
fn unquote(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut chars = text.bytes().peekable();
    while let Some(byte) = chars.next() {
        if byte != b'\\' {
            bytes.push(byte);
            continue;
        }
        match chars.next() {
            Some(b't') => bytes.push(b'\t'),
            Some(b'n') => bytes.push(b'\n'),
            Some(b'r') => bytes.push(b'\r'),
            Some(digit @ b'0'..=b'7') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    match chars.peek() {
                        Some(next @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(next - b'0');
                            chars.next();
                        }
                        _ => break,
                    }
                }
                bytes.push(u8::try_from(value).unwrap_or(b'?'));
            }
            Some(other) => bytes.push(other),
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Takes the tree of the project before a command, and compares it with the tree after.
#[derive(Clone)]
pub(crate) struct EditWatch {
    repo: Arc<ShadowRepo>,
}

impl EditWatch {
    pub(crate) fn new(repo: ShadowRepo) -> Self {
        Self {
            repo: Arc::new(repo),
        }
    }

    /// The tree before the command; `None` when git cannot take it, and there is no diff.
    pub(crate) async fn before(&self) -> Option<ShadowTree> {
        let repo = self.repo.clone();
        tokio::task::spawn_blocking(move || repo.tree().ok())
            .await
            .ok()
            .flatten()
    }

    /// What changed since `before`; `None` when nothing did, or git could not tell.
    pub(crate) async fn since(&self, before: ShadowTree) -> Option<BashEditDiff> {
        let repo = self.repo.clone();
        tokio::task::spawn_blocking(move || {
            let after = repo.tree().ok()?;
            if after == before {
                return None;
            }
            let patch = repo.patch(&before, &after).ok()?;
            BashEditDiff::read(repo.work_tree(), &patch)
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn a() {}
-fn b() {}
+fn c() {}
 fn d() {}
@@ -10 +10,2 @@
-x
+y
+z
diff --git a/empty.txt b/empty.txt
new file mode 100644
index 0000000..e69de29
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 3333333..0000000
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/logo.png b/logo.png
index 4444444..5555555 100644
Binary files a/logo.png and b/logo.png differ
";

    #[test]
    fn a_patch_gives_its_files_hunks_and_paths() {
        let diff = BashEditDiff::read(Path::new("/p"), PATCH).unwrap();
        let shown = diff
            .files()
            .iter()
            .map(|file| (file.path(), file.created(), file.deleted()))
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            [
                ("/p/empty.txt", true, false),
                ("/p/src/lib.rs", false, false),
                ("/p/gone.txt", false, true),
            ]
        );
        assert_eq!(diff.more_files(), 1, "the binary file is counted");
        assert_eq!(diff.changed_files().len(), 4);
        let hunks = diff.files()[1].hunks();
        assert_eq!(hunks.len(), 2);
        assert_eq!(
            (hunks[1].old_start(), hunks[1].old_lines()),
            (10, 1),
            "a count left out is 1"
        );
        assert_eq!((hunks[1].new_start(), hunks[1].new_lines()), (10, 2));
        assert_eq!(
            hunks[0].lines(),
            [" fn a() {}", "-fn b() {}", "+fn c() {}", " fn d() {}"]
        );
    }

    #[test]
    fn it_serializes_with_the_fields_of_claude_code() {
        let diff = BashEditDiff::read(Path::new("/p"), PATCH).unwrap();
        let value = serde_json::to_value(&diff).unwrap();
        assert_eq!(value["moreFiles"], 1);
        assert_eq!(value["changedFiles"][0], "/p/src/lib.rs");
        assert_eq!(value["files"][0]["filePath"], "/p/empty.txt");
        assert_eq!(value["files"][0]["created"], true);
        assert!(value["files"][1].get("created").is_none());
        assert_eq!(value["files"][1]["hunks"][0]["oldStart"], 1);
        assert_eq!(value["files"][1]["hunks"][0]["newLines"], 3);
    }

    #[test]
    fn many_files_or_a_long_one_are_counted_not_shown() {
        let mut patch = String::new();
        for n in 0..7 {
            patch.push_str(&format!(
                "diff --git a/f{n} b/f{n}\n--- a/f{n}\n+++ b/f{n}\n@@ -1 +1 @@\n-a\n+b\n"
            ));
        }
        patch.push_str("diff --git a/long b/long\n@@ -1,0 +1,400 @@\n");
        patch.push_str(&"+x\n".repeat(400));
        let diff = BashEditDiff::read(Path::new("/p"), &patch).unwrap();
        assert_eq!(diff.files().len(), SHOWN_FILES);
        assert_eq!(diff.more_files(), 3);
        assert!(BashEditDiff::read(Path::new("/p"), "").is_none());
    }

    #[test]
    fn a_quoted_path_is_read_back() {
        assert_eq!(path_of("a/sp ace b/sp ace"), "sp ace");
        assert_eq!(path_of("\"a/t\\tab\" \"b/t\\tab\""), "t\tab");
        assert_eq!(path_of("\"a/\\303\\251t\\303\\251\" \"b/x\""), "été");
    }
}

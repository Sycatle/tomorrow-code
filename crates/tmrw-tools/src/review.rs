//! The review of a turn: what it changed, file by file and hunk by hunk, with the hunks the user
//! took back since.

use serde::{Deserialize, Serialize};

use crate::edit_diff::{Hunk, Parsed, Status};

/// What a turn that changed files changed, file by file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnReview {
    files: Vec<ReviewedFile>,
    /// A later turn changed files since: this one is not the last.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    earlier: bool,
}

/// A file of the review and its hunks, in the order of the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedFile {
    path: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    created: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    deleted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    binary: bool,
    /// The lines its kept hunks add and remove.
    added: usize,
    removed: usize,
    hunks: Vec<ReviewedHunk>,
}

/// A hunk of the review: kept, or taken back by the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedHunk {
    hunk: Hunk,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    undone: bool,
}

/// A hunk the user took back, kept to be shown as such.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UndoneHunk {
    pub(crate) path: String,
    pub(crate) created: bool,
    pub(crate) deleted: bool,
    pub(crate) hunk: Hunk,
}

impl TurnReview {
    /// The review of `patch`, the hunks of `undone` put back in their files as taken back, or
    /// marked so when the patch still holds them.
    pub(crate) fn read(patch: &str, undone: &[UndoneHunk]) -> Self {
        let mut files = Parsed::read(patch)
            .0
            .into_iter()
            .map(|file| ReviewedFile {
                path: file.path,
                created: file.status == Status::Created,
                deleted: file.status == Status::Deleted,
                binary: file.binary,
                added: 0,
                removed: 0,
                hunks: file
                    .hunks
                    .into_iter()
                    .map(|hunk| ReviewedHunk {
                        hunk,
                        undone: false,
                    })
                    .collect(),
            })
            .collect::<Vec<_>>();
        for taken in undone {
            let at = match files.iter().position(|file| file.path == taken.path) {
                Some(at) => at,
                None => {
                    files.push(ReviewedFile {
                        path: taken.path.clone(),
                        created: taken.created,
                        deleted: taken.deleted,
                        binary: false,
                        added: 0,
                        removed: 0,
                        hunks: Vec::new(),
                    });
                    files.len() - 1
                }
            };
            // A turn before the last still shows the hunk it wrote: it is marked, not added.
            match files[at]
                .hunks
                .iter_mut()
                .find(|hunk| !hunk.undone && hunk.hunk == taken.hunk)
            {
                Some(shown) => shown.undone = true,
                None => files[at].hunks.push(ReviewedHunk {
                    hunk: taken.hunk.clone(),
                    undone: true,
                }),
            }
        }
        for file in &mut files {
            file.hunks.sort_by_key(|hunk| hunk.hunk.old_start());
            (file.added, file.removed) = file
                .hunks
                .iter()
                .filter(|hunk| !hunk.undone)
                .map(|hunk| hunk.hunk.counts())
                .fold((0, 0), |(a, r), (added, removed)| (a + added, r + removed));
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Self {
            files,
            earlier: false,
        }
    }

    pub fn files(&self) -> &[ReviewedFile] {
        &self.files
    }

    /// The file `path`, as the review read it.
    pub(crate) fn file(&self, path: &str) -> Option<&ReviewedFile> {
        self.files.iter().find(|file| file.path == path)
    }

    /// No file changed, and none was taken back.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The lines the kept hunks of every file add.
    pub fn added(&self) -> usize {
        self.files.iter().map(ReviewedFile::added).sum()
    }

    /// The lines the kept hunks of every file remove.
    pub fn removed(&self) -> usize {
        self.files.iter().map(ReviewedFile::removed).sum()
    }

    /// Whether a later turn changed files since: the review is not of the last such turn.
    pub fn earlier(&self) -> bool {
        self.earlier
    }

    /// The review of a turn a later one followed.
    pub(crate) fn of_earlier(mut self, earlier: bool) -> Self {
        self.earlier = earlier;
        self
    }

    /// The hunks the user took back.
    pub fn undone(&self) -> usize {
        self.files
            .iter()
            .flat_map(ReviewedFile::hunks)
            .filter(|hunk| hunk.undone)
            .count()
    }
}

impl ReviewedFile {
    /// The path from the root of the project.
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn created(&self) -> bool {
        self.created
    }

    pub fn deleted(&self) -> bool {
        self.deleted
    }

    pub fn binary(&self) -> bool {
        self.binary
    }

    /// The lines its kept hunks add.
    pub fn added(&self) -> usize {
        self.added
    }

    /// The lines its kept hunks remove.
    pub fn removed(&self) -> usize {
        self.removed
    }

    pub fn hunks(&self) -> &[ReviewedHunk] {
        &self.hunks
    }

    /// Every hunk was taken back.
    pub fn undone(&self) -> bool {
        !self.hunks.is_empty() && self.hunks.iter().all(ReviewedHunk::undone)
    }

    /// The kept hunks, taken back, for the record.
    pub(crate) fn kept(&self) -> impl Iterator<Item = UndoneHunk> + '_ {
        self.hunks
            .iter()
            .filter(|hunk| !hunk.undone)
            .map(|hunk| self.taken(&hunk.hunk))
    }

    /// The kept hunk that starts at `old_start` on the side of the snapshot.
    pub(crate) fn kept_hunk(&self, old_start: u32) -> Option<&Hunk> {
        self.hunks
            .iter()
            .find(|hunk| !hunk.undone && hunk.hunk.old_start() == old_start)
            .map(|hunk| &hunk.hunk)
    }

    /// The hunks of this file still kept, as one patch: an empty one when none is.
    pub(crate) fn patch_of_kept(&self) -> String {
        let hunks: String = self
            .hunks
            .iter()
            .filter(|hunk| !hunk.undone)
            .map(|hunk| hunk.hunk.patch())
            .collect();
        match hunks.is_empty() {
            true => hunks,
            false => self.patch_with(&hunks),
        }
    }

    /// `hunk` of this file as a patch of its own.
    pub(crate) fn patch_of(&self, hunk: &Hunk) -> String {
        self.patch_with(&hunk.patch())
    }

    fn patch_with(&self, hunks: &str) -> String {
        let path = &self.path;
        format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n{hunks}")
    }

    pub(crate) fn taken(&self, hunk: &Hunk) -> UndoneHunk {
        UndoneHunk {
            path: self.path.clone(),
            created: self.created,
            deleted: self.deleted,
            hunk: hunk.clone(),
        }
    }
}

impl ReviewedHunk {
    pub fn hunk(&self) -> &Hunk {
        &self.hunk
    }

    /// The user took it back.
    pub fn undone(&self) -> bool {
        self.undone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/b.rs b/b.rs\nindex 1..2 100644\n--- a/b.rs\n+++ b/b.rs\n\
        @@ -1,2 +1,2 @@\n-old\n+new\n same\n@@ -10 +10,2 @@\n x\n+y\n\
        diff --git a/a.rs b/a.rs\nnew file mode 100644\n--- /dev/null\n+++ b/a.rs\n@@ -0,0 +1 @@\n+a\n";

    #[test]
    fn the_review_reads_the_files_their_hunks_and_their_counts() {
        let review = TurnReview::read(PATCH, &[]);

        let paths: Vec<&str> = review.files().iter().map(ReviewedFile::path).collect();
        assert_eq!(paths, ["a.rs", "b.rs"]);
        let a = &review.files()[0];
        assert!(a.created() && !a.deleted());
        let b = &review.files()[1];
        assert_eq!((b.added(), b.removed()), (2, 1));
        assert_eq!(b.hunks().len(), 2);
        assert_eq!(
            b.patch_of(b.kept_hunk(10).unwrap()),
            "diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -10,1 +10,2 @@\n x\n+y\n"
        );
    }

    #[test]
    fn a_hunk_taken_back_stays_in_its_file_as_undone_and_leaves_the_counts() {
        let first = TurnReview::read(PATCH, &[]);
        let b = first.file("b.rs").unwrap();
        let undone = [b.taken(b.kept_hunk(1).unwrap())];
        // What the files hold once the first hunk of b.rs is taken back.
        let rest = "diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -10 +10,2 @@\n x\n+y\n";

        let review = TurnReview::read(rest, &undone);

        let b = review.file("b.rs").unwrap();
        let undone: Vec<bool> = b.hunks().iter().map(ReviewedHunk::undone).collect();
        assert_eq!(undone, [true, false], "in the order of the file");
        assert_eq!((b.added(), b.removed()), (1, 0));
        assert!(!b.undone());
        assert_eq!(
            (review.added(), review.removed(), review.undone()),
            (1, 0, 1)
        );
        assert!(b.kept_hunk(1).is_none());
    }
}

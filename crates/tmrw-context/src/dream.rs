//! The consolidation of the auto memory (auto-dream) and the extraction of memories in the
//! background, as Claude Code 2.1.330 does them: a fork of the conversation is sent off with one
//! of these prompts. The time of the last consolidation is the modification time of a lock file in
//! the memory folder.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The lock file of the memory folder: its modification time is the last consolidation.
const LOCK: &str = ".consolidate-lock";
/// A consolidation is due when the last one is older than this.
const INTERVAL: Duration = Duration::from_secs(24 * 3600);
/// A consolidation that began less than this ago is still running.
const RUNNING: Duration = Duration::from_secs(10 * 60);
/// Turns between two extractions.
pub const EXTRACT_EVERY: usize = 4;

/// The consolidation of one memory folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dream {
    dir: PathBuf,
}

impl Dream {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn lock(&self) -> PathBuf {
        self.dir.join(LOCK)
    }

    /// When the last consolidation began, `None` if there was none.
    pub fn last_ran(&self) -> Option<SystemTime> {
        std::fs::metadata(self.lock()).ok()?.modified().ok()
    }

    /// `running`, `never` or `last ran 3 days ago`, as the `/memory` dialog shows it.
    pub fn status(&self, now: SystemTime) -> String {
        let Some(at) = self.last_ran() else {
            return "never".to_owned();
        };
        let age = now.duration_since(at).unwrap_or_default();
        if age < RUNNING {
            return "running".to_owned();
        }
        let (count, unit) = match age.as_secs() {
            s if s < 3600 => (s / 60, "minute"),
            s if s < 86_400 => (s / 3600, "hour"),
            s => (s / 86_400, "day"),
        };
        let plural = if count == 1 { "" } else { "s" };
        format!("last ran {count} {unit}{plural} ago")
    }

    /// Whether a consolidation is due: none yet, or the last one is a day old.
    pub fn due(&self, now: SystemTime) -> bool {
        self.last_ran()
            .is_none_or(|at| now.duration_since(at).unwrap_or_default() >= INTERVAL)
    }

    /// Marks a consolidation as begun now.
    ///
    /// # Errors
    /// The lock file cannot be written.
    pub fn begin(&self) -> std::io::Result<()> {
        std::fs::write(self.lock(), std::process::id().to_string())
    }

    /// The prompt of the consolidation, with the folder of the session transcripts.
    pub fn prompt(&self, transcripts: &Path) -> String {
        format!(
            "# Dream: Memory Consolidation\n\n\
             You are performing a dream: a reflective pass over your memory files. Synthesize \
             what you have learned recently into durable, well-organized memories so that future \
             sessions can orient quickly.\n\n\
             Memory directory: `{memory}`\n\
             This directory already exists: write to it directly with the Write tool.\n\n\
             Session transcripts: `{transcripts}` (large files: grep narrowly, do not read whole \
             files)\n\n\
             ---\n\n\
             ## Phase 1: Orient\n\n\
             - `ls` the memory directory to see what already exists\n\
             - Read `MEMORY.md` to understand the current index\n\
             - Skim the existing topic files so you improve them rather than creating duplicates\n\n\
             ## Phase 2: Gather recent signal\n\n\
             Look for new information worth persisting, in this order:\n\n\
             1. Memories that drifted: facts that contradict what the code or the files show now\n\
             2. Recent sessions: grep the transcripts narrowly for what the person corrected, \
             confirmed or decided\n\n\
             ## Phase 3: Consolidate\n\n\
             For each thing worth remembering, write or update a memory file in the memory \
             directory. Merge new signal into existing files rather than creating near-duplicates, \
             turn relative dates into absolute ones, and delete facts that turned out wrong.\n\n\
             ## Phase 4: Prune and index\n\n\
             Update `MEMORY.md` so it stays under 200 lines and under 25 KB. It is an index, not a \
             dump: one line per memory, under about 150 characters, `- [Title](file.md): one-line \
             hook`. Remove pointers to memories that are stale, wrong or superseded, and resolve \
             contradictions between files.\n\n\
             ---\n\n\
             Return a brief summary of what you consolidated, updated or pruned. If nothing \
             changed, say so.",
            memory = self.dir.display(),
            transcripts = transcripts.display(),
        )
    }

    /// The prompt of the extraction of the memories of the last turns.
    pub fn extraction_prompt(&self) -> String {
        format!(
            "Review the last few turns of this conversation and save what is worth remembering \
             in the memory directory `{}`: who the person is, what they corrected or confirmed, \
             decisions and their reasons, and where things live outside the code. Update an \
             existing memory file instead of adding a near-duplicate, keep `MEMORY.md` an index \
             of one line per memory, and save nothing the code or the git history already says. \
             If nothing is worth saving, change nothing and say so in one line.",
            self.dir.display()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dream_is_never_run_then_running_then_due_a_day_later() {
        let dir = tempfile::tempdir().unwrap();
        let dream = Dream::new(dir.path().to_owned());
        let now = SystemTime::now();
        assert_eq!(dream.status(now), "never");
        assert!(dream.due(now));
        dream.begin().unwrap();
        assert_eq!(dream.status(now), "running");
        assert!(!dream.due(now));
        let later = now + Duration::from_secs(3 * 86_400);
        assert_eq!(dream.status(later), "last ran 3 days ago");
        assert!(dream.due(later));
    }
}

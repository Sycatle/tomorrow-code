//! The prompts the person typed, for ↑ and Ctrl+R: tmrw's own in the journal, then Claude Code's
//! `history.jsonl`, read and never written, so that nothing typed in Claude Code is lost on the
//! way to tmrw. And the draft of the input, kept beside the journal across a crash or a switch.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tmrw_store::Journal;
use tmrw_tui::PastPrompt;

use crate::model_settings::ModelSettings;

const DAY_MS: i64 = 86_400_000;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |at| i64::try_from(at.as_millis()).unwrap_or(i64::MAX))
}

/// Prompts read from each source.
const READ: usize = 1000;

pub(super) struct PromptHistory {
    journal: PathBuf,
    cwd: String,
    /// Claude Code's configuration directory, where its `history.jsonl` is.
    claude_dir: Option<PathBuf>,
}

impl PromptHistory {
    pub(super) fn new(journal: PathBuf, cwd: String, claude_dir: Option<PathBuf>) -> Self {
        Self {
            journal,
            cwd,
            claude_dir,
        }
    }

    pub(super) fn remember(&self, session: &str, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        if let Ok(journal) = Journal::open(&self.journal)
            && let Err(error) = journal.record_typed_prompt(&self.cwd, session, text)
        {
            tracing::warn!("the prompt was not kept for the history: {error}");
        }
    }

    /// The prompts of this directory, or of all when `everywhere`, newest first: tmrw's and
    /// Claude Code's mixed by time, a prompt typed twice in a row once.
    pub(super) fn prompts(&self, everywhere: bool) -> Vec<PastPrompt> {
        let cwd = (!everywhere).then_some(self.cwd.as_str());
        let mut found: Vec<(i64, PastPrompt)> = Journal::open(&self.journal)
            .and_then(|journal| journal.typed_prompts(cwd, READ))
            .unwrap_or_default()
            .into_iter()
            .map(|prompt| {
                (
                    prompt.at_ms,
                    PastPrompt {
                        text: prompt.text,
                        project: prompt.cwd,
                        from_claude_code: false,
                    },
                )
            })
            .collect();
        if let Some(dir) = &self.claude_dir {
            found.extend(claude_code(&dir.join("history.jsonl"), cwd));
        }
        if let Some(dir) = &self.claude_dir {
            let days = ModelSettings::read(Path::new(&self.cwd), dir).cleanup_days();
            let oldest = now_ms().saturating_sub(
                i64::try_from(days)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(DAY_MS),
            );
            found.retain(|(at, _)| *at >= oldest);
        }
        found.sort_by_key(|found| std::cmp::Reverse(found.0));
        let mut prompts: Vec<PastPrompt> = Vec::new();
        for (_, prompt) in found {
            if prompts.last().is_none_or(|last| last.text != prompt.text) {
                prompts.push(prompt);
            }
        }
        prompts
    }

    /// The input left unsent in this directory, if any.
    pub(super) fn draft(&self) -> Option<String> {
        std::fs::read_to_string(self.draft_path()?)
            .ok()
            .filter(|text| !text.is_empty())
    }

    /// Keeps `text` as the draft of this directory; an empty one forgets it.
    pub(super) fn save_draft(&self, text: &str) {
        let Some(path) = self.draft_path() else {
            return;
        };
        let _ = match text.is_empty() {
            true => std::fs::remove_file(&path),
            false => path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&path, text)),
        };
    }

    fn draft_path(&self) -> Option<PathBuf> {
        let digest = Sha256::digest(self.cwd.as_bytes());
        let name: String = digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Some(self.journal.parent()?.join("drafts").join(name))
    }
}

/// The prompts of Claude Code's `history.jsonl`, of `cwd` only when given: `display`, `project`
/// and `timestamp` of each line.
fn claude_code(path: &Path, cwd: Option<&str>) -> Vec<(i64, PastPrompt)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut prompts: Vec<(i64, PastPrompt)> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|line| {
            let text = line["display"].as_str()?.to_owned();
            let project = line["project"].as_str().unwrap_or_default().to_owned();
            if cwd.is_some_and(|cwd| cwd != project) || text.trim().is_empty() {
                return None;
            }
            Some((
                line["timestamp"].as_i64().unwrap_or_default(),
                PastPrompt {
                    text,
                    project,
                    from_claude_code: true,
                },
            ))
        })
        .collect();
    let skip = prompts.len().saturating_sub(READ);
    prompts.drain(..skip);
    prompts
}

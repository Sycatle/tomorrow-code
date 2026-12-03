//! `Command::Title` and `Command::History`: the title and the prompts, read from the journal.

use std::path::PathBuf;

use tmrw_store::{Journal, TitleKind};

use super::prompt_history::PromptHistory;

/// The journal the titles and the prompts are read from.
pub(crate) struct JournalRecall {
    journal: PathBuf,
    prompts: PromptHistory,
}

impl JournalRecall {
    pub(crate) fn new(journal: PathBuf, cwd: String, claude_dir: Option<PathBuf>) -> Self {
        Self {
            prompts: PromptHistory::new(journal.clone(), cwd, claude_dir),
            journal,
        }
    }
}

impl tmrw_core::Recall for JournalRecall {
    fn title(&self, session: &str) -> Option<String> {
        let journal = Journal::open(&self.journal).ok()?;
        [TitleKind::Custom, TitleKind::Ai]
            .into_iter()
            .find_map(|kind| journal.title(session, kind).ok().flatten())
    }

    fn prompts(&self, everywhere: bool) -> Vec<String> {
        self.prompts
            .prompts(everywhere)
            .into_iter()
            .map(|prompt| prompt.text)
            .collect()
    }
}

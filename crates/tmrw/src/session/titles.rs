//! The title of a session: the name the person gave it, else the one the small model drew from its
//! first prompt, else the first prompt, else the start of its id (Claude Code's order).

use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt;
use tmrw_provider::{ContentBlock, Message, Provider, Request, Role, StreamEvent};
use tmrw_store::{Journal, TitleKind};

use super::switcher::ActiveModel;

const SYSTEM: &str = "Generate a concise, sentence-case title (3-7 words) that captures the main \
topic or goal of this coding session, from the user's first message. Answer with the title only: \
no quotes, no punctuation at the end.";
/// The longest answer of the small model: a title.
const MAX_TOKENS: u32 = 40;
const FACETS_SYSTEM: &str = "Each line below is the title of a coding session, as `n: title`. \
Name what kind of work each one is in one to three lowercase words (bug fix, feature, refactor, \
question, docs, chore…). Answer with one line `n: kind` per session, nothing else.";
/// The sessions one request of facets holds, and the longest answer to it.
const FACETED: usize = 60;
const FACETS_TOKENS: u32 = 600;
/// Characters of the prompt the model reads.
const PROMPT: usize = 2000;
/// Characters of a title.
const TITLE: usize = 80;

/// Keeps the `sessionTitle` a hook gives a session, as a name the person would give it.
pub(super) struct HookTitles {
    journal: PathBuf,
    cwd: String,
}

impl HookTitles {
    pub(super) fn new(journal: PathBuf, cwd: String) -> Self {
        Self { journal, cwd }
    }
}

impl tmrw_hooks::SessionTitles for HookTitles {
    fn retitle(&self, session: &str, title: &str) {
        let title = title.chars().take(TITLE).collect::<String>();
        let kept = Journal::open(&self.journal).and_then(|journal| {
            journal.open_session(session, &self.cwd)?;
            journal.record_title(session, TitleKind::Custom, &title)
        });
        if let Err(error) = kept {
            tracing::debug!("no hook title for session {session}: {error}");
        }
    }
}

/// Titles the sessions of one journal with the small model of the model in use.
pub(super) struct Titler {
    provider: Arc<dyn Provider>,
    active: ActiveModel,
    journal: PathBuf,
}

impl Titler {
    pub(super) fn new(provider: Arc<dyn Provider>, active: ActiveModel, journal: PathBuf) -> Self {
        Self {
            provider,
            active,
            journal,
        }
    }

    /// Gives the session `id` a title drawn from `prompt`, in the background, unless it has one.
    pub(super) fn title_from(self: &Arc<Self>, id: &str, prompt: &str) {
        let Ok(journal) = Journal::open(&self.journal) else {
            return;
        };
        let titled = [TitleKind::Custom, TitleKind::Ai]
            .iter()
            .any(|kind| journal.title(id, *kind).ok().flatten().is_some());
        if titled || prompt.trim().is_empty() || prompt.trim_start().starts_with('/') {
            return;
        }
        let this = self.clone();
        let id = id.to_owned();
        let prompt: String = prompt.chars().take(PROMPT).collect();
        tokio::spawn(async move {
            match this.ask(&prompt).await {
                Ok(title) => {
                    if let Ok(journal) = Journal::open(&this.journal) {
                        let _ = journal.record_title(&id, TitleKind::Ai, &title);
                    }
                }
                Err(error) => tracing::debug!("no title for session {id}: {error}"),
            }
        });
    }

    /// The kind of work of each of `titled` (`(id, title)`), asked of the small model in one
    /// request; those it does not answer for are left out.
    pub(super) async fn facets(
        &self,
        titled: &[(String, String)],
    ) -> std::collections::HashMap<String, String> {
        let titled = &titled[..titled.len().min(FACETED)];
        let listing: String = titled
            .iter()
            .enumerate()
            .map(|(n, (_, title))| format!("{n}: {title}\n"))
            .collect();
        let active = self.active.current();
        let model = active
            .profile
            .fetch_model()
            .map_or(active.model, str::to_owned);
        let request = Request {
            model,
            system: FACETS_SYSTEM.to_owned().into(),
            messages: vec![
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::text(listing)],
                }
                .into(),
            ]
            .into(),
            max_tokens: FACETS_TOKENS,
            ..Request::default()
        };
        let mut stream = self.provider.stream(request);
        while let Some(Ok(event)) = stream.next().await {
            if let StreamEvent::MessageDone { message, .. } = event {
                let text: String = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                return text
                    .lines()
                    .filter_map(|line| {
                        let (n, kind) = line.split_once(':')?;
                        let (id, _) = titled.get(n.trim().parse::<usize>().ok()?)?;
                        let kind = kind.trim().to_lowercase();
                        (!kind.is_empty()).then(|| (id.clone(), kind.chars().take(24).collect()))
                    })
                    .collect();
            }
        }
        std::collections::HashMap::new()
    }

    async fn ask(&self, prompt: &str) -> Result<String, String> {
        let active = self.active.current();
        let model = active
            .profile
            .fetch_model()
            .map_or(active.model, str::to_owned);
        let request = Request {
            model,
            system: SYSTEM.to_owned().into(),
            messages: vec![
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::text(prompt.to_owned())],
                }
                .into(),
            ]
            .into(),
            max_tokens: MAX_TOKENS,
            ..Request::default()
        };
        let mut stream = self.provider.stream(request);
        while let Some(event) = stream.next().await {
            let event = event.map_err(|error| error.to_string())?;
            if let StreamEvent::MessageDone { message, .. } = event {
                let text: String = message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                return clean(&text).ok_or_else(|| "an empty title".to_owned());
            }
        }
        Err("the model stopped before answering".to_owned())
    }
}

/// The first line of the answer, without quotes, cut to a line of the picker.
fn clean(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line = line.trim_matches(|ch| matches!(ch, '"' | '\'' | '`' | '*' | '#' | ' '));
    let line = line.trim_end_matches('.');
    (!line.is_empty()).then(|| line.chars().take(TITLE).collect())
}

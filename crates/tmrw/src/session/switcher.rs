//! What the terminal client asks of the session it runs: the models to choose from, the past
//! sessions of the project, and another session or model from the next turn on. Each opens a new
//! session on the core the harness built, so a resumed or model-switched conversation is read
//! from the journal as `--resume` reads it.

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use tmrw_context::Instructions;
use tmrw_core::{AgentConfig, Core, SessionId, ToolFactory};
use tmrw_provider::{
    ANTHROPIC, COMPAT, ContentBlock, Effort, GEMINI, OPENAI, Provider, route, split_endpoint,
};
use tmrw_store::{Journal, SessionSummary};
use tmrw_tui::{Header, Opened, SessionEntry, SessionHost, Switch};

use super::plan::SessionPlan;

/// Sessions the selector lists.
const LISTED: usize = 50;
/// Characters of a title.
const TITLE: usize = 80;

/// What every session of the harness is made of: only the model changes from one to the next.
pub(super) struct Template {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolFactory,
    pub system: Arc<str>,
    pub context: Option<String>,
    pub effort: Option<Effort>,
    pub journal: Arc<dyn tmrw_core::Journal>,
    pub max_turns: Option<u32>,
}

impl Template {
    pub fn core(&self, model: &str) -> Core {
        Core::new(AgentConfig {
            provider: self.provider.clone(),
            tools: self.tools.clone(),
            model: model.to_owned(),
            system: self.system.clone(),
            context: self.context.clone(),
            allowed_tools: None,
            effort: self.effort,
            journal: Some(self.journal.clone()),
            max_turns: self.max_turns,
        })
    }
}

/// Where the screen is: the session it shows and the model that answers.
struct Current {
    id: String,
    model: String,
}

struct Inner {
    template: Template,
    journal: PathBuf,
    cwd: String,
    account: Option<String>,
    permission_mode: String,
    /// The provider that serves the session.
    provider: &'static str,
    /// `--provider` named it: any model name goes to it.
    chosen: bool,
    current: Mutex<Current>,
}

/// The [`SessionHost`] of a harness.
#[derive(Clone)]
pub struct Switcher {
    inner: Arc<Inner>,
}

/// What the harness gives a switcher.
pub(super) struct Setup {
    pub template: Template,
    pub journal: PathBuf,
    pub cwd: String,
    pub account: Option<String>,
    pub permission_mode: String,
    pub provider: &'static str,
    pub chosen: bool,
    pub session: String,
    pub model: String,
}

impl Switcher {
    pub(super) fn new(setup: Setup) -> Self {
        Self {
            inner: Arc::new(Inner {
                template: setup.template,
                journal: setup.journal,
                cwd: setup.cwd,
                account: setup.account,
                permission_mode: setup.permission_mode,
                provider: setup.provider,
                chosen: setup.chosen,
                current: Mutex::new(Current {
                    id: setup.session,
                    model: setup.model,
                }),
            }),
        }
    }

    /// The core of the session the client starts on.
    pub(super) fn core(&self, model: &str) -> Core {
        self.inner.template.core(model)
    }
}

impl fmt::Debug for Switcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Switcher")
            .field("provider", &self.inner.provider)
            .finish_non_exhaustive()
    }
}

/// The models of a provider that `/model` offers, newest first. An endpoint of the user's own
/// has no list: the model in use is all there is, and `/model name` names another.
fn catalog(provider: &str) -> &'static [&'static str] {
    match provider {
        ANTHROPIC => &[
            "claude-opus-4-5",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "claude-opus-4-1",
        ],
        OPENAI => &[
            "gpt-5.2",
            "gpt-5.2-codex",
            "gpt-5.1-codex",
            "gpt-5",
            "gpt-5-mini",
            "gpt-4.1",
            "o3",
            "o4-mini",
        ],
        GEMINI => &[
            "gemini-3-pro",
            "gemini-3-flash",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
        _ => &[],
    }
}

/// A session read from the journal, ready to open.
struct Prepared {
    id: String,
    model: String,
    history: tmrw_core::ResumedHistory,
    past: Vec<tmrw_provider::Message>,
}

impl Inner {
    fn current(&self) -> std::sync::MutexGuard<'_, Current> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the provider of the session serves `model`.
    fn check(&self, model: &str) -> Result<(), String> {
        if self.chosen {
            return Ok(());
        }
        let wanted = route(model);
        if wanted != self.provider {
            return Err(format!(
                "{model} is served by {wanted}, and this session talks to {}: start tmrw with \
                 --model {model} for it.",
                self.provider
            ));
        }
        if wanted == COMPAT {
            let endpoint =
                |name: &str| split_endpoint(name).map(|(endpoint, _)| endpoint.to_owned());
            if endpoint(model) != endpoint(&self.current().model) {
                return Err(format!(
                    "{model} is on another endpoint than this session's: start tmrw with \
                     --model {model} for it."
                ));
            }
        }
        Ok(())
    }

    /// Reads what `switch` leads to from the journal and records the session in it. Blocking.
    fn prepare(&self, switch: Switch) -> Result<Prepared, String> {
        let (here, model) = {
            let current = self.current();
            (current.id.clone(), current.model.clone())
        };
        let (model, id) = match &switch {
            Switch::New => (model, None),
            Switch::Resume(id) => (model, Some(id.clone())),
            Switch::Model(name) => {
                let name = name.trim();
                if name.is_empty() {
                    return Err("Usage: /model <name>".to_owned());
                }
                self.check(name)?;
                (name.to_owned(), Some(here))
            }
        };
        let plan = SessionPlan::for_switch(&self.journal, &self.cwd, id.as_deref())?;
        // A conversation that goes on shows what it already shows.
        let past = if matches!(switch, Switch::Model(_)) {
            Vec::new()
        } else {
            plan.past()
        };
        let (id, history) = plan.begin(self.account.as_deref())?;
        Ok(Prepared {
            id,
            model,
            history,
            past,
        })
    }
}

impl SessionHost for Switcher {
    fn models(&self) -> Vec<String> {
        catalog(self.inner.provider)
            .iter()
            .map(|name| (*name).to_owned())
            .collect()
    }

    fn sessions(&self) -> Result<Vec<SessionEntry>, String> {
        let journal = Journal::open(&self.inner.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        let sessions = journal
            .recent_sessions(&self.inner.cwd, LISTED)
            .map_err(|error| format!("cannot read the journal: {error}"))?;
        Ok(sessions.iter().map(entry).collect())
    }

    fn open(&self, switch: Switch) -> BoxFuture<'static, Result<Opened, String>> {
        let inner = self.inner.clone();
        Box::pin(async move {
            let prepared = {
                let inner = inner.clone();
                tokio::task::spawn_blocking(move || inner.prepare(switch))
                    .await
                    .map_err(|error| format!("cannot read the journal: {error}"))??
            };
            let Prepared {
                id,
                model,
                history,
                past,
            } = prepared;
            let (commands, events) = inner
                .template
                .core(&model)
                .open(SessionId(id.clone()), history);
            *inner.current() = Current {
                id: id.clone(),
                model: model.clone(),
            };
            Ok(Opened {
                header: Header {
                    model,
                    session_id: id,
                    permission_mode: inner.permission_mode.clone(),
                    cwd: inner.cwd.clone(),
                },
                past,
                commands,
                events,
            })
        })
    }
}

fn entry(summary: &SessionSummary) -> SessionEntry {
    SessionEntry {
        id: summary.id.clone(),
        title: title(&summary.opening),
        last_active_ms: summary.last_message_ms,
    }
}

/// What the user first asked: the first line of the first message that is not the project context
/// nor a note of the client, cut to a line of the selector.
fn title(opening: &[String]) -> String {
    opening
        .iter()
        .filter_map(|json| serde_json::from_str::<Vec<ContentBlock>>(json).ok())
        .flatten()
        .find_map(|block| match block {
            ContentBlock::Text { text } if !Instructions::is_context(&text) => text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with("[tmrw]"))
                .map(str::to_owned),
            _ => None,
        })
        .map_or_else(
            || "(no text)".to_owned(),
            |line| {
                let mut chars = line.chars();
                let head: String = chars.by_ref().take(TITLE).collect();
                if chars.next().is_some() {
                    format!("{head}…")
                } else {
                    head
                }
            },
        )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn text(text: &str) -> String {
        json!([{ "type": "text", "text": text }]).to_string()
    }

    #[test]
    fn the_title_is_the_first_prompt_without_the_context_nor_the_notes() {
        let context = "<system-reminder>\nAs you answer the user's questions, you can use the \
                       following context:\n# claudeMd\nproject rules";
        assert!(Instructions::is_context(context));
        let opening = [
            text(context),
            text("[tmrw] The user ran /undo.\n\n  fix the build\nthen more"),
        ];

        assert_eq!(title(&opening), "fix the build");
        assert_eq!(title(&[]), "(no text)");
        assert_eq!(title(&["not json".to_owned()]), "(no text)");
    }

    #[test]
    fn a_long_title_is_cut() {
        let long = "x".repeat(200);

        let title = title(&[text(&long)]);

        assert_eq!(title.chars().count(), TITLE + 1);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn the_models_offered_are_the_ones_of_the_provider() {
        assert!(
            catalog(ANTHROPIC)
                .iter()
                .all(|name| route(name) == ANTHROPIC)
        );
        assert!(catalog(OPENAI).iter().all(|name| route(name) == OPENAI));
        assert!(catalog(GEMINI).iter().all(|name| route(name) == GEMINI));
        assert!(catalog(COMPAT).is_empty());
    }
}

//! Plan B of the OAuth credit: when a provider refuses the subscription for this client, every
//! session that runs on it stops where it is (its turn ends, the journal is whole, the worktrees
//! stay) and one decision, with the ways out, waits in the inbox. Its answer wakes each parked
//! session. Nothing is chosen alone: money and provider are not undone.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

use crate::inbox::{Inbox, InboxEntry, InboxKind, Parked};
use crate::{Command, SessionId};

/// A provider other than the refused one, with the room its windows leave.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderChoice {
    pub name: String,
    /// The part of its tightest window already used, in percent; `None` when it is not known.
    pub used_pct: Option<u8>,
}

/// What can be offered now: only what exists.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Choices {
    /// An API-key account is registered; without it the choice opens `tmrw login --api-key`.
    pub api_key: bool,
    pub providers: Vec<ProviderChoice>,
}

impl Choices {
    /// The options of the decision, the recommended one first: the API key when there is one,
    /// else the provider with the most room.
    fn options(&self) -> Vec<Value> {
        let key = match self.api_key {
            true => json!({ "choice": "api_key" }),
            false => json!({ "choice": "login_api_key", "command": "tmrw login --api-key" }),
        };
        let mut options = vec![key];
        let mut providers = self.providers.clone();
        providers.sort_by_key(|provider| provider.used_pct.unwrap_or(100));
        options.extend(providers.into_iter().map(|provider| {
            json!({
                "choice": "provider",
                "provider": provider.name,
                "used_pct": provider.used_pct,
                "handoff": "compacted",
            })
        }));
        options.push(json!({ "choice": "retry_later" }));
        if !self.api_key
            && let Some(best) = options.iter().position(|o| o["choice"] == "provider")
        {
            options.swap(0, best);
        }
        options
    }
}

type Offer = Arc<dyn Fn() -> Choices + Send + Sync>;

#[derive(Default)]
struct Parkings {
    decision: Option<String>,
    sessions: Vec<(SessionId, mpsc::WeakSender<Command>)>,
}

/// The decision of a refused credit, shared by the sessions that run on it.
#[derive(Clone)]
pub struct PlanB {
    inbox: Inbox,
    offer: Offer,
    parked: Arc<Mutex<Parkings>>,
}

impl PlanB {
    pub fn new(inbox: Inbox, offer: impl Fn() -> Choices + Send + Sync + 'static) -> Self {
        Self {
            inbox,
            offer: Arc::new(offer),
            parked: Arc::default(),
        }
    }

    /// Parks `session`; the first refusal since the last answer also parks the decision, which
    /// is returned for the host to announce. Later ones join the same decision.
    pub(crate) async fn refuse(
        &self,
        session: &SessionId,
        project: &str,
        commands: mpsc::WeakSender<Command>,
        detail: &str,
    ) -> Option<InboxEntry> {
        let mut parked = self.parked.lock().await;
        if !parked.sessions.iter().any(|(id, _)| id == session) {
            parked.sessions.push((session.clone(), commands));
        }
        if parked.decision.is_some() {
            return None;
        }
        let options = (self.offer)().options();
        let recommendation = options.first().cloned();
        let entry = self
            .inbox
            .park(Parked {
                session: session.clone(),
                project: project.to_owned(),
                kind: InboxKind::PlanB,
                question: json!({ "reason": detail, "options": options }),
                recommendation,
                reversible: false,
            })
            .await
            .ok()?;
        parked.decision = Some(entry.id.clone());
        Some(entry)
    }

    /// Wakes the parked sessions with the answer of the settled decision.
    pub(crate) fn deliver(&self, settled: InboxEntry) {
        if settled.kind != InboxKind::PlanB {
            return;
        }
        let plan = self.clone();
        tokio::spawn(async move {
            let sessions = {
                let mut parked = plan.parked.lock().await;
                if parked.decision.as_deref() != Some(settled.id.as_str()) {
                    return;
                }
                parked.decision = None;
                std::mem::take(&mut parked.sessions)
            };
            let text = notice(&settled.id, settled.answer.as_ref());
            for (_, commands) in sessions {
                let Some(commands) = commands.upgrade() else {
                    continue;
                };
                let queued = Command::Enqueue {
                    text: text.clone(),
                    images: Vec::new(),
                    after_turn: false,
                    prepared: None,
                    now: false,
                };
                let _ = commands.send(queued).await;
            }
            let _ = plan.inbox.applied(&settled.id).await;
        });
    }
}

/// What a session parked on the decision `id` is told of its answer.
pub fn notice(id: &str, answer: Option<&Value>) -> String {
    format!(
        "<system-notification>Decision {id}: {}</system-notification>",
        answer_text(answer)
    )
}

fn answer_text(answer: Option<&Value>) -> String {
    let choice = answer.and_then(|a| a["choice"].as_str());
    match choice {
        Some("api_key") => "the person chose to bill the Anthropic API key; go on.".into(),
        Some("provider") => format!(
            "the person chose the provider {}; the conversation goes on there from a compacted summary.",
            answer.and_then(|a| a["provider"].as_str()).unwrap_or("?")
        ),
        Some("login_api_key") => {
            "the person is registering an API key with `tmrw login --api-key`; go on once done."
                .into()
        }
        _ => "the subscription was refused for this client; the person chose to try again.".into(),
    }
}

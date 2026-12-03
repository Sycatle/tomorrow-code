//! The ladder a stuck session climbs (decision « escalade-barreau-3 » of P3-5): first the effort
//! rises, then a bounded brief goes to a strong subagent in a fresh context, then the person
//! decides in the inbox. Each rung has a ceiling of attempts, and every rung is journaled.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::inbox::{Inbox, InboxKind, Parked};
use crate::{SessionId, Stuck};

/// The strong model the brief goes to.
const STRONG: &str = "opus";
/// The attempts each rung gets before the next one: effort, brief.
const CEILINGS: [u32; 2] = [2, 1];
/// What the brief keeps of the earlier attempts.
const BRIEF_ATTEMPTS: usize = 6;

/// A rung of the ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rung {
    /// The effort rises and the model replans.
    Effort,
    /// A bounded brief goes to a strong subagent, which answers or fixes.
    Brief,
    /// A new session on the strong model, a decision of the person.
    Handoff,
}

impl Rung {
    pub fn as_str(self) -> &'static str {
        match self {
            Rung::Effort => "effort",
            Rung::Brief => "brief",
            Rung::Handoff => "handoff",
        }
    }
}

/// Where the last rung parks its decision.
pub(crate) struct Escalating {
    pub(crate) inbox: Inbox,
    pub(crate) project: String,
}

/// The climb of one session.
pub(crate) struct Escalation {
    attempts: [u32; 2],
    seen: Vec<Stuck>,
    ticket: Option<String>,
    inbox: Option<Escalating>,
    handed: bool,
}

impl Escalation {
    pub(crate) fn new(inbox: Option<Escalating>, ticket: Option<String>) -> Self {
        Self {
            attempts: [0; 2],
            seen: Vec::new(),
            ticket,
            inbox,
            handed: false,
        }
    }

    /// `stuck` is the next stagnation: the rung it climbs to, or `None` once the inbox has the
    /// last word.
    pub(crate) fn climb(&mut self, stuck: &Stuck) -> Option<Rung> {
        self.seen.push(stuck.clone());
        for (rung, (attempts, ceiling)) in [Rung::Effort, Rung::Brief]
            .into_iter()
            .zip(self.attempts.iter_mut().zip(CEILINGS))
        {
            if *attempts < ceiling {
                *attempts += 1;
                return Some(rung);
            }
        }
        match std::mem::replace(&mut self.handed, true) {
            true => None,
            false => Some(Rung::Handoff),
        }
    }

    /// The brief of the second rung: the state, the attempts and the proofs that fail, bounded.
    pub(crate) fn brief(&self) -> String {
        let attempts: Vec<String> = self
            .seen
            .iter()
            .rev()
            .take(BRIEF_ATTEMPTS)
            .rev()
            .map(Stuck::reason)
            .collect();
        let failing: Vec<String> = self
            .seen
            .iter()
            .filter(|stuck| matches!(stuck.signal, crate::StagnationSignal::TestsFailing))
            .map(Stuck::reason)
            .collect();
        let mut brief = format!(
            "State: the session is stuck, {}.\nEarlier attempts that did not work: {}.\n",
            self.seen.last().map(Stuck::reason).unwrap_or_default(),
            attempts.join("; ")
        );
        if !failing.is_empty() {
            brief.push_str(&format!("Proofs still failing: {}.\n", failing.join("; ")));
        }
        brief
    }

    /// What the model is told for the second rung.
    pub(crate) fn delegation(&self) -> String {
        format!(
            "You are still stuck after raising the effort. Call the Task tool once, with \
             model \"{STRONG}\", a short description and a self-contained prompt made of the brief \
             below, asking for the cause and a fix. Then go on with its answer.\n\nBrief:\n{}",
            self.brief()
        )
    }

    /// What the journal keeps of a rung.
    pub(crate) fn calculation(&self, rung: Rung, stuck: &Stuck) -> Value {
        json!({
            "escalation": {
                "rung": rung,
                "stuck": stuck,
                "attempts": self.attempts,
                "ticket": self.ticket,
            }
        })
    }

    /// The third rung parks a decision: a new session on the strong model, with a compacted
    /// handoff. Applies to nothing by itself. A ticket's next session reads the same entry.
    pub(crate) async fn hand_off(&self, session: &SessionId) {
        let Some(escalating) = &self.inbox else {
            return;
        };
        let parked = Parked {
            session: session.clone(),
            project: escalating.project.clone(),
            kind: InboxKind::Escalation,
            question: json!({
                "rung": Rung::Handoff,
                "model": STRONG,
                "ticket": self.ticket,
                "brief": self.brief(),
            }),
            recommendation: Some(json!({ "model": STRONG, "handoff": true })),
            reversible: false,
        };
        let _ = escalating.inbox.park(parked).await;
    }
}

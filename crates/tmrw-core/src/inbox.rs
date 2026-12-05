//! The decisions a session waits for when nobody answers at once (ADR 0009): questions,
//! permissions, framing, budgets, the OAuth plan B.
//!
//! The [`Inbox`] parks a decision, settles it, lists what waits and what is due, and cancels what
//! a session that ends leaves behind. It keeps nothing in memory: each change is a new version of
//! the entry, written through an [`InboxStore`], so that a host that restarts finds every decision
//! where it was. What a decision asks is kept as it was sent, whatever its kind, for the budgets
//! and the plan B to park theirs without the inbox knowing them.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{SessionId, uuid};

/// How long a recommendation waits before it applies by itself (`inbox.delay`): the 1 h of the
/// cache the waiting session keeps warm.
pub const DEFAULT_DELAY: Duration = Duration::from_secs(3600);

/// Entries read per query: what a host holds of the inbox stays bounded by the page.
pub const INBOX_PAGE: usize = 256;

/// What a decision is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxKind {
    /// A question of the model (`AskUserQuestion`).
    Question,
    /// A permission a tool call asks for.
    Permission,
    /// A framing question, on a product, design or architecture choice.
    Framing,
    /// A budget that reached its threshold.
    Budget,
    /// What to do when the OAuth credit of a provider is refused.
    PlanB,
    /// A stuck session that climbed the ladder: a new session on the strong model.
    Escalation,
    /// A notice of the model (`PushNotification`, `SendUserFile`): nothing to decide.
    Notice,
    /// A merge the rules leave to a person: a delivery, never applied by itself.
    Merge,
}

impl InboxKind {
    pub fn as_str(self) -> &'static str {
        match self {
            InboxKind::Question => "question",
            InboxKind::Permission => "permission",
            InboxKind::Framing => "framing",
            InboxKind::Budget => "budget",
            InboxKind::PlanB => "plan_b",
            InboxKind::Escalation => "escalation",
            InboxKind::Notice => "notice",
            InboxKind::Merge => "merge",
        }
    }
}

/// Where a decision stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxState {
    /// It waits for an answer.
    Pending,
    /// It has its answer, which the session has not taken yet.
    Settled,
    /// The session took its answer.
    Applied,
    /// The session ended before it was answered.
    Cancelled,
}

impl InboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            InboxState::Pending => "pending",
            InboxState::Settled => "settled",
            InboxState::Applied => "applied",
            InboxState::Cancelled => "cancelled",
        }
    }
}

/// Who settled a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettledBy {
    /// A person answered.
    Person,
    /// The delay ran out and the recommendation applied.
    Delay,
}

impl SettledBy {
    pub fn as_str(self) -> &'static str {
        match self {
            SettledBy::Person => "person",
            SettledBy::Delay => "delay",
        }
    }
}

/// What a session parks: the inbox gives it its id, its time and its due date.
#[derive(Debug, Clone, PartialEq)]
pub struct Parked {
    pub session: SessionId,
    /// The directory of the project the session works in.
    pub project: String,
    pub kind: InboxKind,
    /// What is asked, serialized as the asker sent it.
    pub question: Value,
    /// The answer the asker recommends, in the shape of an answer.
    pub recommendation: Option<Value>,
    /// Whether applying the recommendation can be undone: only then does it apply by itself.
    pub reversible: bool,
}

/// One decision, as its last version stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxEntry {
    pub id: String,
    pub session: SessionId,
    pub project: String,
    pub kind: InboxKind,
    pub question: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<Value>,
    pub reversible: bool,
    /// When the recommendation applies by itself, in milliseconds since the epoch; `None` when it
    /// never does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<i64>,
    pub state: InboxState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_by: Option<SettledBy>,
    /// When it was parked, in milliseconds since the epoch.
    pub created_at: i64,
    /// When this version was written.
    pub updated_at: i64,
}

impl InboxEntry {
    /// Whether the recommendation applies by itself at `now`.
    pub fn is_due(&self, now: i64) -> bool {
        self.state == InboxState::Pending && self.due_at.is_some_and(|at| at <= now)
    }

    /// This entry moved to `state` at `now`.
    fn moved(&self, state: InboxState, now: i64) -> Self {
        Self {
            state,
            updated_at: now,
            ..self.clone()
        }
    }
}

/// A page of the decisions that wait, oldest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InboxPage {
    pub entries: Vec<InboxEntry>,
    /// What reads the next page; `None` after the last.
    pub next: Option<u64>,
}

/// Where the inbox keeps its entries: each write is a new version of an entry, the last of which
/// is what it stands at. The writes go through the thread that writes the journal (ADR 0003); the
/// reads see what is committed.
pub trait InboxStore: Send + Sync {
    /// Resolves once the version is committed.
    fn record(&self, entry: &InboxEntry) -> BoxFuture<'static, Result<(), String>>;
    /// The entry `id` as it stands.
    fn entry(&self, id: &str) -> BoxFuture<'static, Result<Option<InboxEntry>, String>>;
    /// At most `limit` entries that wait, oldest first, from the cursor `after` (0 from the
    /// first).
    fn pending(&self, after: u64, limit: usize) -> BoxFuture<'static, Result<InboxPage, String>>;
    /// The entries of `session` that wait.
    fn pending_of(
        &self,
        session: &SessionId,
    ) -> BoxFuture<'static, Result<Vec<InboxEntry>, String>>;
    /// At most `limit` entries that wait and whose due date is `now` or before.
    fn due(&self, now: i64, limit: usize) -> BoxFuture<'static, Result<Vec<InboxEntry>, String>>;
}

/// The decisions of every session that wait for somebody, durable.
#[derive(Clone)]
pub struct Inbox {
    store: Arc<dyn InboxStore>,
    delay: Duration,
}

impl Inbox {
    pub fn new(store: Arc<dyn InboxStore>) -> Self {
        Self {
            store,
            delay: DEFAULT_DELAY,
        }
    }

    /// How long a recommendation waits before it applies by itself.
    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Parks `parked` and returns the entry it became. A recommendation applies by itself after
    /// the delay only when it is reversible.
    pub async fn park(&self, parked: Parked) -> Result<InboxEntry, String> {
        let now = now_ms();
        let due_at = (parked.reversible && parked.recommendation.is_some())
            .then(|| now.saturating_add(i64::try_from(self.delay.as_millis()).unwrap_or(i64::MAX)));
        let entry = InboxEntry {
            id: uuid().to_string(),
            session: parked.session,
            project: parked.project,
            kind: parked.kind,
            question: parked.question,
            recommendation: parked.recommendation,
            reversible: parked.reversible,
            due_at,
            state: InboxState::Pending,
            answer: None,
            settled_by: None,
            created_at: now,
            updated_at: now,
        };
        self.store.record(&entry).await?;
        Ok(entry)
    }

    /// Settles `id` with `answer`. `None` when no decision by that id waits: it was settled or
    /// cancelled already.
    pub async fn settle(
        &self,
        id: &str,
        answer: Value,
        by: SettledBy,
    ) -> Result<Option<InboxEntry>, String> {
        let Some(entry) = self.waiting(id).await? else {
            return Ok(None);
        };
        let mut settled = entry.moved(InboxState::Settled, now_ms());
        settled.answer = Some(answer);
        settled.settled_by = Some(by);
        self.store.record(&settled).await?;
        Ok(Some(settled))
    }

    /// Settles every decision due at `now` with its recommendation: what a host that restarts
    /// catches up on once, and what its timer does after.
    pub async fn settle_due(&self, now: i64) -> Result<Vec<InboxEntry>, String> {
        let mut settled = Vec::new();
        for entry in self.store.due(now, INBOX_PAGE).await? {
            let Some(answer) = entry.recommendation.clone() else {
                continue;
            };
            settled.extend(self.settle(&entry.id, answer, SettledBy::Delay).await?);
        }
        Ok(settled)
    }

    /// The session took the answer of `id`. `None` when it had none to take.
    pub async fn applied(&self, id: &str) -> Result<Option<InboxEntry>, String> {
        let Some(entry) = self.store.entry(id).await? else {
            return Ok(None);
        };
        if entry.state != InboxState::Settled {
            return Ok(None);
        }
        let applied = entry.moved(InboxState::Applied, now_ms());
        self.store.record(&applied).await?;
        Ok(Some(applied))
    }

    /// A page of what waits, oldest first, from the cursor `after` (0 from the first).
    pub async fn pending(&self, after: u64) -> Result<InboxPage, String> {
        self.store.pending(after, INBOX_PAGE).await
    }

    /// What `session` leaves waiting.
    pub async fn pending_of(&self, session: &SessionId) -> Result<Vec<InboxEntry>, String> {
        self.store.pending_of(session).await
    }

    /// The decisions due at `now`, not settled yet.
    pub async fn due(&self, now: i64) -> Result<Vec<InboxEntry>, String> {
        self.store.due(now, INBOX_PAGE).await
    }

    /// Cancels what `session` leaves waiting as it ends, and returns it.
    pub async fn cancel_session(&self, session: &SessionId) -> Result<Vec<InboxEntry>, String> {
        let now = now_ms();
        let mut cancelled = Vec::new();
        for entry in self.store.pending_of(session).await? {
            let entry = entry.moved(InboxState::Cancelled, now);
            self.store.record(&entry).await?;
            cancelled.push(entry);
        }
        Ok(cancelled)
    }

    /// The entry `id` if it still waits.
    async fn waiting(&self, id: &str) -> Result<Option<InboxEntry>, String> {
        Ok(self
            .store
            .entry(id)
            .await?
            .filter(|entry| entry.state == InboxState::Pending))
    }
}

/// Milliseconds since the epoch: entries outlive the process, so they keep the time of the wall.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    /// Versions in memory, in the order they were written.
    #[derive(Default)]
    struct Memory(Mutex<Vec<InboxEntry>>);

    impl Memory {
        fn latest(&self) -> Vec<(u64, InboxEntry)> {
            let versions = self.0.lock().unwrap();
            let mut last = BTreeMap::new();
            for (seq, entry) in versions.iter().enumerate() {
                last.insert(entry.id.clone(), (seq as u64 + 1, entry.clone()));
            }
            let mut latest: Vec<_> = last.into_values().collect();
            latest.sort_by_key(|(seq, _)| *seq);
            latest
        }
    }

    impl InboxStore for Memory {
        fn record(&self, entry: &InboxEntry) -> BoxFuture<'static, Result<(), String>> {
            self.0.lock().unwrap().push(entry.clone());
            Box::pin(async { Ok(()) })
        }

        fn entry(&self, id: &str) -> BoxFuture<'static, Result<Option<InboxEntry>, String>> {
            let found = self
                .latest()
                .into_iter()
                .map(|(_, entry)| entry)
                .find(|entry| entry.id == id);
            Box::pin(async { Ok(found) })
        }

        fn pending(
            &self,
            after: u64,
            limit: usize,
        ) -> BoxFuture<'static, Result<InboxPage, String>> {
            let waiting: Vec<_> = self
                .latest()
                .into_iter()
                .filter(|(seq, entry)| *seq > after && entry.state == InboxState::Pending)
                .take(limit)
                .collect();
            let next = (waiting.len() == limit).then(|| waiting.last().map(|(seq, _)| *seq));
            let page = InboxPage {
                entries: waiting.into_iter().map(|(_, entry)| entry).collect(),
                next: next.flatten(),
            };
            Box::pin(async { Ok(page) })
        }

        fn pending_of(
            &self,
            session: &SessionId,
        ) -> BoxFuture<'static, Result<Vec<InboxEntry>, String>> {
            let of: Vec<_> = self
                .latest()
                .into_iter()
                .map(|(_, entry)| entry)
                .filter(|entry| entry.state == InboxState::Pending && entry.session == *session)
                .collect();
            Box::pin(async { Ok(of) })
        }

        fn due(
            &self,
            now: i64,
            limit: usize,
        ) -> BoxFuture<'static, Result<Vec<InboxEntry>, String>> {
            let due: Vec<_> = self
                .latest()
                .into_iter()
                .map(|(_, entry)| entry)
                .filter(|entry| entry.is_due(now))
                .take(limit)
                .collect();
            Box::pin(async { Ok(due) })
        }
    }

    fn question(session: &str, recommendation: Option<Value>, reversible: bool) -> Parked {
        Parked {
            session: SessionId(session.into()),
            project: "/work".into(),
            kind: InboxKind::Question,
            question: json!({"question": "Which?", "options": ["A (Recommended)", "B"]}),
            recommendation,
            reversible,
        }
    }

    #[tokio::test]
    async fn a_reversible_recommendation_is_due_after_the_delay() {
        let inbox = Inbox::new(Arc::new(Memory::default())).with_delay(Duration::from_secs(60));
        let entry = inbox
            .park(question("s1", Some(json!("A")), true))
            .await
            .unwrap();
        assert_eq!(entry.due_at, Some(entry.created_at + 60_000));
        assert!(inbox.due(entry.created_at).await.unwrap().is_empty());
        let settled = inbox.settle_due(entry.created_at + 60_000).await.unwrap();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].answer, Some(json!("A")));
        assert_eq!(settled[0].settled_by, Some(SettledBy::Delay));
        assert!(inbox.pending(0).await.unwrap().entries.is_empty());
    }

    #[tokio::test]
    async fn what_is_not_reversible_waits_for_a_person() {
        let inbox = Inbox::new(Arc::new(Memory::default()));
        let mut parked = question("s1", Some(json!("allow")), false);
        parked.kind = InboxKind::Permission;
        let entry = inbox.park(parked).await.unwrap();
        assert_eq!(entry.due_at, None);
        assert!(inbox.settle_due(i64::MAX).await.unwrap().is_empty());
        let settled = inbox
            .settle(&entry.id, json!("deny"), SettledBy::Person)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settled.state, InboxState::Settled);
        assert_eq!(settled.settled_by, Some(SettledBy::Person));
        assert!(
            inbox
                .settle(&entry.id, json!("allow"), SettledBy::Person)
                .await
                .unwrap()
                .is_none()
        );
        let applied = inbox.applied(&entry.id).await.unwrap().unwrap();
        assert_eq!(applied.state, InboxState::Applied);
        assert!(inbox.applied(&entry.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_session_that_ends_cancels_what_it_leaves_waiting() {
        let inbox = Inbox::new(Arc::new(Memory::default()));
        inbox.park(question("s1", None, true)).await.unwrap();
        let other = inbox.park(question("s2", None, true)).await.unwrap();
        let cancelled = inbox.cancel_session(&SessionId("s1".into())).await.unwrap();
        assert_eq!(cancelled.len(), 1);
        assert_eq!(cancelled[0].state, InboxState::Cancelled);
        let waiting = inbox.pending(0).await.unwrap();
        assert_eq!(waiting.entries, vec![other]);
        assert_eq!(waiting.next, None);
    }
}

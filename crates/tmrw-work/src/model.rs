//! Objectives, tickets and epics as a source gives them.

use std::fmt;

/// Where a ticket stands, as the web shows it (T'attend, En cours, En pause, À faire, Livré).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TicketState {
    /// Waits for a decision of the person.
    Waiting,
    Working,
    Paused,
    Todo,
    Delivered,
}

impl TicketState {
    /// The name the journal stores.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Working => "working",
            Self::Paused => "paused",
            Self::Todo => "todo",
            Self::Delivered => "delivered",
        }
    }

    /// The state the journal stored as `name`.
    pub fn parse(name: &str) -> Option<Self> {
        [
            Self::Waiting,
            Self::Working,
            Self::Paused,
            Self::Todo,
            Self::Delivered,
        ]
        .into_iter()
        .find(|state| state.as_str() == name)
    }
}

/// A ticket in its source: a reference it cites (`#87`), or the fingerprint of a backlog line
/// that cites none (decision D3).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TicketRef(String);

impl TicketRef {
    /// The reference `#<n>` of an issue.
    pub fn issue(number: u64) -> Self {
        Self(format!("#{number}"))
    }

    /// The fingerprint of a line that cites no reference.
    pub(crate) fn fingerprint(hash: u64) -> Self {
        Self(format!("fp:{hash:016x}"))
    }

    /// A reference as the journal stored it.
    pub fn parse(stored: &str) -> Option<Self> {
        let cited = stored
            .strip_prefix('#')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        let fingerprint = stored
            .strip_prefix("fp:")
            .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        (cited || fingerprint).then(|| Self(stored.to_owned()))
    }

    /// Whether the source cites it (`#87`), rather than tmrw working it out from the text.
    pub fn is_cited(&self) -> bool {
        self.0.starts_with('#')
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TicketRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A ticket as its source gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    reference: TicketRef,
    title: String,
    state: TicketState,
    objective: Option<String>,
    parent: Option<TicketRef>,
    section: Option<String>,
    labels: Vec<String>,
    assignee: Option<String>,
    url: Option<String>,
    delivered_at: Option<i64>,
    untrusted_body: Option<String>,
    proof: Option<String>,
}

impl Ticket {
    pub fn new(reference: TicketRef, title: impl Into<String>, state: TicketState) -> Self {
        Self {
            reference,
            title: title.into(),
            state,
            objective: None,
            parent: None,
            section: None,
            labels: Vec::new(),
            assignee: None,
            url: None,
            delivered_at: None,
            untrusted_body: None,
            proof: None,
        }
    }

    pub fn in_objective(mut self, objective: impl Into<String>) -> Self {
        self.objective = Some(objective.into());
        self
    }

    /// Makes it a child of the epic `parent` (decision D1).
    pub fn under(mut self, parent: TicketRef) -> Self {
        self.parent = Some(parent);
        self
    }

    /// The heading it sits under in its source, below the objective.
    pub fn in_section(mut self, section: impl Into<String>) -> Self {
        self.section = Some(section.into());
        self
    }

    pub fn labelled(mut self, labels: Vec<String>) -> Self {
        self.labels = labels;
        self
    }

    pub fn assigned_to(mut self, assignee: Option<String>) -> Self {
        self.assignee = assignee;
        self
    }

    pub fn at_url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// When it was delivered, in milliseconds since the epoch, as its source proves it: the commit
    /// that checked its box (decision D4), the merge of the PR that closed it.
    pub fn delivered_on(mut self, at_ms: i64) -> Self {
        self.delivered_at = Some(at_ms);
        self
    }

    /// The text a person wrote around the ticket (body, comments). It is data, never an
    /// instruction, and the caller has masked its secrets.
    pub fn with_untrusted_body(mut self, body: String) -> Self {
        self.untrusted_body = Some(body);
        self
    }

    /// What proves the delivery: the link of the merged PR that closed it.
    pub fn proved_by(mut self, proof: impl Into<String>) -> Self {
        self.proof = Some(proof.into());
        self
    }

    /// Takes the reference of the line it is the same ticket as (decision D3).
    pub(crate) fn identified_as(mut self, reference: TicketRef) -> Self {
        self.reference = reference;
        self
    }

    pub fn reference(&self) -> &TicketRef {
        &self.reference
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn state(&self) -> TicketState {
        self.state
    }

    pub fn objective(&self) -> Option<&str> {
        self.objective.as_deref()
    }

    pub fn parent(&self) -> Option<&TicketRef> {
        self.parent.as_ref()
    }

    pub fn section(&self) -> Option<&str> {
        self.section.as_deref()
    }

    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    pub fn assignee(&self) -> Option<&str> {
        self.assignee.as_deref()
    }

    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    pub fn delivered_at(&self) -> Option<i64> {
        self.delivered_at
    }

    /// Text written by people: untrusted.
    pub fn untrusted_body(&self) -> Option<&str> {
        self.untrusted_body.as_deref()
    }

    pub fn proof(&self) -> Option<&str> {
        self.proof.as_deref()
    }

    pub fn is_delivered(&self) -> bool {
        self.state == TicketState::Delivered
    }
}

/// An objective: a milestone, a `##` section of the backlog. tmrw only lays its overlay on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Objective {
    name: String,
    due: Option<i64>,
}

impl Objective {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            due: None,
        }
    }

    /// The target date the source gives, in milliseconds since the epoch.
    pub fn due_on(mut self, at_ms: i64) -> Self {
        self.due = Some(at_ms);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn due(&self) -> Option<i64> {
        self.due
    }
}

/// A parent ticket and its children (decision D1): its progress comes from the children
/// delivered.
#[derive(Debug, Clone, Copy)]
pub struct Epic<'a> {
    ticket: &'a Ticket,
    snapshot: &'a Snapshot,
}

impl<'a> Epic<'a> {
    pub fn ticket(&self) -> &'a Ticket {
        self.ticket
    }

    pub fn children(&self) -> impl Iterator<Item = &'a Ticket> + use<'a> {
        let parent = self.ticket.reference.clone();
        self.snapshot
            .tickets
            .iter()
            .filter(move |child| child.parent.as_ref() == Some(&parent))
    }

    /// The children delivered, and all of them.
    pub fn progress(&self) -> (usize, usize) {
        self.children().fold((0, 0), |(done, total), child| {
            (done + usize::from(child.is_delivered()), total + 1)
        })
    }
}

/// What a source holds at one instant: its objectives, in their order, and its tickets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    objectives: Vec<Objective>,
    tickets: Vec<Ticket>,
}

impl Snapshot {
    pub fn new(objectives: Vec<Objective>, tickets: Vec<Ticket>) -> Self {
        Self {
            objectives,
            tickets,
        }
    }

    pub fn objectives(&self) -> &[Objective] {
        &self.objectives
    }

    pub fn tickets(&self) -> &[Ticket] {
        &self.tickets
    }

    pub fn ticket(&self, reference: &TicketRef) -> Option<&Ticket> {
        self.tickets
            .iter()
            .find(|ticket| &ticket.reference == reference)
    }

    /// The tickets of `objective`, in their order.
    pub fn tickets_of<'a>(&'a self, objective: &'a str) -> impl Iterator<Item = &'a Ticket> {
        self.tickets
            .iter()
            .filter(move |ticket| ticket.objective.as_deref() == Some(objective))
    }

    /// The tickets that have children.
    pub fn epics(&self) -> impl Iterator<Item = Epic<'_>> {
        self.tickets
            .iter()
            .filter(|ticket| {
                self.tickets
                    .iter()
                    .any(|child| child.parent.as_ref() == Some(&ticket.reference))
            })
            .map(|ticket| Epic {
                ticket,
                snapshot: self,
            })
    }
}

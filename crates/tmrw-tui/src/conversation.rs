//! What the conversation shows: the entries the core's events and the journal's messages make,
//! one after the other. The model of the screen, with no knowledge of the terminal.

use std::time::{Duration, Instant};

use serde_json::Value;
use tmrw_core::{
    Activity, Autocompact, Change, ContextChange, Delivery, DiffLine, EditDiff, Event, Findings,
    Interruption, Plan, Proof, Proposal, Refusal, TestReport, ToolTitle, TurnRecap,
};
use tmrw_provider::{ContentBlock, Message, Role, ToolContent, Usage};

use crate::editor::Place as EditorPlace;
use crate::shell::ShellOutput;

/// What the turn that holds an entry changed in the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnChanges<'a> {
    /// The entry is in no turn.
    Outside,
    /// The turn took no snapshot: it changed no file.
    Nothing,
    /// The turn changed files from the snapshot it took first.
    Since(&'a str),
}

/// How a tool call stands. A call the turn left behind (interrupted, failed) is `Cancelled`, never
/// left running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolState {
    Running,
    /// Holds the one-line summary of the result.
    Done(String),
    /// Holds the first line of the error.
    Failed(String),
    /// The policy refused the call. A replayed journal does not record the refusal, so it shows
    /// there as `Failed`.
    Denied(Box<Denial>),
    Cancelled,
}

/// A refusal of a call: what refused it, and what the model was told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    reason: String,
    by: Refusal,
}

impl Denial {
    /// The refusal as the model received it.
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// What refused the call, as the core said: a rule and its file, a hook, the sandbox.
    pub fn by(&self) -> &Refusal {
        &self.by
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    id: String,
    name: String,
    summary: String,
    state: ToolState,
    activity: Activity,
    /// What the story calls the call: the description the model wrote, else words of the tool.
    title: ToolTitle,
    /// What the call asks to change, for an edit.
    diff: Option<EditDiff>,
    /// The lines a Bash command added and removed in the files, when `bashEditDiffEnabled`.
    changed: Vec<DiffLine>,
    /// What its output says of a test run, once it ended.
    tests: Option<TestReport>,
    /// What an edit proposes to write, which the person may rewrite: only while it runs.
    proposal: Option<Box<Proposal>>,
    /// Why the judge let the call run by itself, which only Ctrl+O shows.
    judged: Option<Box<str>>,
    /// When the screen learned of the call: the counter of its line runs from there.
    started: Started,
    /// The colour of the agent it launches, when its definition names one.
    color: Option<ratatui::style::Color>,
    /// The last lines a running command printed.
    tail: Vec<String>,
}

/// An instant that two calls never differ by: equal calls are equal whenever they began.
#[derive(Debug, Clone, Copy)]
struct Started(Instant);

impl PartialEq for Started {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Started {}

impl ToolCall {
    fn new(id: &str, name: &str, input: &Value) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            summary: summarize_input(name, input),
            state: ToolState::Running,
            activity: Activity::of(name, input),
            title: ToolTitle::of(name, input),
            diff: EditDiff::of_in(
                name,
                input,
                input
                    .get("file_path")
                    .and_then(Value::as_str)
                    .map(|path| std::fs::read_to_string(path).unwrap_or_default())
                    .as_deref(),
            ),
            changed: Vec::new(),
            tests: None,
            proposal: Proposal::of(name, input).map(Box::new),
            judged: None,
            started: Started(Instant::now()),
            color: None,
            tail: Vec::new(),
        }
    }

    /// The last lines the command printed, while it runs.
    pub fn tail(&self) -> &[String] {
        match self.state {
            ToolState::Running => &self.tail,
            _ => &[],
        }
    }

    /// The colour of the agent the call launches, when its definition names one.
    pub fn color(&self) -> Option<ratatui::style::Color> {
        self.color
    }

    /// How long the call has run, while it runs.
    pub fn running_for(&self) -> Option<Duration> {
        (self.state == ToolState::Running).then(|| self.started.0.elapsed())
    }

    /// Why the judge let the call run by itself.
    pub fn judged(&self) -> Option<&str> {
        self.judged.as_deref()
    }

    /// What the edit proposes to write while it waits to run, with the lines it would change.
    pub fn proposal(&self) -> Option<(&Proposal, Option<&EditDiff>)> {
        self.proposal
            .as_deref()
            .filter(|_| self.state == ToolState::Running)
            .map(|proposal| (proposal, self.diff.as_ref()))
    }

    pub fn activity(&self) -> &Activity {
        &self.activity
    }

    pub fn title(&self) -> &ToolTitle {
        &self.title
    }

    /// The lines the edit changed, once it succeeded.
    /// The lines the command changed in the project's files.
    pub fn changed(&self) -> &[DiffLine] {
        &self.changed
    }

    pub fn diff(&self) -> Option<&EditDiff> {
        self.diff
            .as_ref()
            .filter(|_| matches!(self.state, ToolState::Done(_)))
    }

    /// What the test run the call made proved.
    pub fn tests(&self) -> Option<&TestReport> {
        self.tests.as_ref()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The main argument of the call on one line: the command, the path, the pattern.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn state(&self) -> &ToolState {
        &self.state
    }

    fn finish(&mut self, text: &str, is_error: bool, refusal: Option<&Refusal>) {
        self.proposal = None;
        if matches!(self.activity, Activity::Running { .. }) && refusal.is_none() {
            self.tests = TestReport::read(text);
        }
        self.state = match (is_error, refusal) {
            (true, Some(by)) => ToolState::Denied(Box::new(Denial {
                reason: text.trim().to_owned(),
                by: by.clone(),
            })),
            (true, None) => ToolState::Failed(first_line(text)),
            (false, _) => ToolState::Done(summarize_output(text)),
        };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

/// What a turn used, shown when it ends.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnSummary {
    pub usage: Usage,
    pub cost: Option<f64>,
    pub elapsed: Option<Duration>,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Done,
    Interrupted,
    /// An error or a stopped prompt: the turn stays open, to be read.
    Failed,
}

/// A prompt and what answered it, up to the entry that closed it.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    /// The entry of the prompt; `None` for a turn nobody prompted (a report of the background).
    head: Option<usize>,
    /// One past the entry that closed it, once closed.
    end: Option<usize>,
    /// When it began, in Unix seconds, as the core told.
    at: Option<u64>,
    recap: TurnRecap,
    outcome: Outcome,
    summary: Option<TurnSummary>,
    /// The snapshot it took before its first change, as the core named it.
    snapshot: Option<String>,
    /// Its entries after the prompt were dropped: the journal still holds them.
    evicted: bool,
}

impl Turn {
    fn new(head: Option<usize>) -> Self {
        Self {
            head,
            end: None,
            at: None,
            recap: TurnRecap::default(),
            outcome: Outcome::Running,
            summary: None,
            snapshot: None,
            evicted: false,
        }
    }

    /// It began at `at`, in Unix seconds.
    fn begin(&mut self, at: u64) {
        self.at = Some(at);
    }

    /// It ended as `outcome`, its closing entry before `end`.
    fn close(&mut self, end: usize, outcome: Outcome) {
        self.end = Some(end);
        self.outcome = outcome;
    }

    /// It ended well, having used what `summary` says.
    fn finish(&mut self, end: usize, summary: TurnSummary) {
        self.close(end, Outcome::Done);
        self.summary = Some(summary);
    }

    pub fn at(&self) -> Option<u64> {
        self.at
    }

    pub fn recap(&self) -> &TurnRecap {
        &self.recap
    }

    pub fn outcome(&self) -> Outcome {
        self.outcome
    }

    /// What it used, once it ended with its summary.
    pub fn summary(&self) -> Option<&TurnSummary> {
        self.summary.as_ref()
    }
}

/// What a session did and left open, as its turns tell it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionRecap<'a> {
    /// The first line of its first prompt.
    pub(crate) title: &'a str,
    /// The turns the user prompted.
    pub(crate) turns: usize,
    /// The files its turns changed.
    pub(crate) files: usize,
    /// Passed and failed, of the last test run.
    pub(crate) tests: Option<(u32, u32)>,
    /// The steps of the plan left to do.
    pub(crate) open_steps: usize,
    /// The subagents still at work.
    pub(crate) agents: Vec<&'a str>,
}

/// How an entry shows, as the turns fold and the reads group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Own,
    /// The prompt of turn `.0`, open.
    Heads(usize),
    /// The prompt of turn `.0`, folded: one line for the whole turn.
    Folds(usize),
    /// Leads the reads and searches in a row that go on to entry `.0`.
    Explores(usize),
    /// Inside a group of reads: nothing of its own.
    Inside,
}

/// What the view draws for an entry.
#[derive(Debug, Clone, Copy)]
pub enum Shown<'a> {
    Entry(&'a Entry),
    /// The prompt of a turn that shows whole.
    Prompt(&'a str, &'a Turn),
    /// The prompt of a finished turn whose steps show as lines.
    Folded(&'a str, &'a Turn),
    /// A call of a folded turn: its line alone, without its output.
    Step(&'a Entry),
    /// Reads and searches in a row, the calls between `Thinking` entries.
    Explored(&'a [Entry]),
    /// In Ctrl+O, a call the judge let run, with its reason.
    Judged(&'a Entry, &'a str),
    /// The end of a turn that shows whole.
    Ended(&'a Turn),
    Hidden,
}

/// What the agent is doing, for the line that explains the wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing<'a> {
    Tool(&'a ToolTitle),
    Thinking,
    Writing,
    /// Waits for the model to answer.
    Waiting,
    /// `/compact` runs.
    Compacting,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    User(String),
    Assistant(String),
    /// Folded: the thought is not kept, only its size.
    Thinking {
        chars: usize,
        /// The summary, kept only with `showThinkingSummaries`.
        text: String,
    },
    Tool(Box<ToolCall>),
    Notice {
        level: Level,
        text: String,
    },
    /// Dropped from a folded turn far behind; the journal re-reads it on unfolding.
    Evicted,
    /// Closes turn `.0`, which holds its summary.
    TurnEnd(usize),
    /// The conversation goes on from a summary prepared while the person was away (ADR 0018):
    /// chapter `chapter` begins. `opaque`: the provider wrote it, and nobody can read it.
    Chapter {
        chapter: u32,
        tokens_before: u64,
        tokens_after: u64,
        opaque: bool,
    },
    /// The conversation was replaced by a summary, at `at` (Unix seconds): by `/compact` when
    /// `manual`, and what the summary carried over.
    Compacted {
        at: u64,
        manual: bool,
        tokens_before: u64,
        tokens_after: u64,
        kept: Vec<&'static str>,
    },
    /// A turn was cut short: what it kept and what still runs, as the core told, and the calls
    /// it cut by their summary.
    Interrupted {
        interruption: Interruption,
        cut: Vec<String>,
    },
    /// A `!` command the user ran; `output` is `None` while it runs.
    Command {
        command: String,
        output: Option<ShellOutput>,
    },
    /// The findings of a code review, most severe first, as deep as Enter in Ctrl+O opened them.
    Findings {
        findings: Box<Findings>,
        zoom: FindingsZoom,
    },
    /// The state the session pushed: done, running, next. It folds with its turn.
    Progress(Box<tmrw_core::Progress>),
    /// What a call proved, which only Ctrl+O shows; `opened` holds what Enter opened in place:
    /// the diff of a commit, the output of a verification.
    Proof {
        proof: Box<Proof>,
        opened: Option<String>,
    },
}

/// What Enter in Ctrl+O opens outside the terminal: a pull request, a capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProofTarget {
    Url(String),
    Path(String),
}

/// The most lines of a commit diff opened in place.
const DIFF_LINES: usize = 400;

/// How much of each finding shows: a line, then its summary, then its failure scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FindingsZoom {
    #[default]
    Lines,
    Summaries,
    Scenarios,
}

impl FindingsZoom {
    /// One step deeper, back to the lines after the scenarios.
    fn next(self) -> Self {
        match self {
            Self::Lines => Self::Summaries,
            Self::Summaries => Self::Scenarios,
            Self::Scenarios => Self::Lines,
        }
    }
}

/// The entry the next delta continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    Nothing,
    Text,
    Thinking,
}

#[derive(Debug)]
pub struct Conversation {
    model: String,
    entries: Vec<Entry>,
    /// One per entry: how many times it changed, so a view can tell what it drew is stale.
    revisions: Vec<u64>,
    /// One per entry: how it shows.
    places: Vec<Place>,
    /// One per entry: inside a folded turn, it shows nothing of its own. Kept apart from
    /// `places`, so a turn unfolds with its groups of reads as they were.
    hidden: Vec<bool>,
    /// One per entry: a call inside a folded turn, reduced to its line.
    stepped: Vec<bool>,
    turns: Vec<Turn>,
    /// The turns before this one are folded, or stay open for good.
    folded: usize,
    /// `showThinkingSummaries`: the thoughts keep their text, shown in place of their size.
    summaries: bool,
    /// The `verbose` setting, or `--verbose`: a turn that ended stays open.
    verbose: bool,
    /// The first and the last call of the reads and searches in a row so far.
    exploring: Option<(usize, usize)>,
    /// The plan the model wrote last, while steps of it are left.
    plan: Option<Plan>,
    open: Open,
    /// The message being received came as deltas: its complete form adds nothing.
    streamed: bool,
    /// Ctrl+O is open: what only it shows is shown.
    detailed: bool,
    /// `/focus`: the prompts, the answers and the recaps of the turns, nothing of the work.
    focus: bool,
    /// `/raw`: the answers drawn as written, without gutter or wrapping.
    raw: bool,
    /// The colours the agents' definitions name, by agent.
    colors: std::collections::HashMap<String, ratatui::style::Color>,
    /// `/compact` was asked and its answer has not come yet.
    compacting: bool,
    /// The host can re-read a turn from the journal: old folded turns give up their entries.
    evicting: bool,
    /// The turns before this one were looked at for eviction.
    evicted_to: usize,
}

/// The folded turns kept whole behind the last one, as a margin for the window.
const KEPT_TURNS: usize = 24;

impl Conversation {
    /// `model` prices the turns.
    pub fn new(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            entries: Vec::new(),
            revisions: Vec::new(),
            places: Vec::new(),
            hidden: Vec::new(),
            stepped: Vec::new(),
            turns: Vec::new(),
            folded: 0,
            summaries: false,
            verbose: false,
            exploring: None,
            plan: None,
            open: Open::Nothing,
            streamed: false,
            detailed: false,
            focus: false,
            raw: false,
            colors: std::collections::HashMap::new(),
            compacting: false,
            evicting: false,
            evicted_to: 0,
        }
    }

    /// `/compact` was asked of the core: the spinner says so until its answer.
    pub fn compacting(&mut self) {
        self.compacting = true;
    }

    /// Whether a `/compact` waits for its answer.
    pub fn is_compacting(&self) -> bool {
        self.compacting
    }

    /// The `color` of each agent's definition, by agent: their names show in it.
    pub fn set_agent_colors(&mut self, colors: &[(String, String)]) {
        self.colors = colors
            .iter()
            .filter_map(|(agent, color)| Some((agent.clone(), crate::theme::agent_color(color)?)))
            .collect();
    }

    /// The colour of `agent`, when its definition names one.
    pub fn agent_color(&self, agent: &str) -> Option<ratatui::style::Color> {
        self.colors.get(agent).copied()
    }

    /// What the entry `at` shows as.
    pub fn shown(&self, at: usize) -> Shown<'_> {
        let entry = &self.entries[at];
        if self.hidden[at] {
            return Shown::Hidden;
        }
        let work = matches!(
            entry,
            Entry::Tool(_) | Entry::Thinking { .. } | Entry::Command { .. }
        );
        if self.focus && !self.detailed && work {
            return Shown::Hidden;
        }
        if !self.detailed && matches!(entry, Entry::Proof { .. }) {
            return Shown::Hidden;
        }
        match (self.places[at], entry) {
            (Place::Inside, _) => Shown::Hidden,
            (Place::Explores(last), _) => Shown::Explored(&self.entries[at..=last]),
            (Place::Heads(turn), Entry::User(text)) => Shown::Prompt(text, &self.turns[turn]),
            (Place::Folds(turn), Entry::User(text)) => Shown::Folded(text, &self.turns[turn]),
            (_, Entry::Tool(_) | Entry::Command { .. }) if self.stepped[at] => Shown::Step(entry),
            (_, Entry::TurnEnd(turn)) => Shown::Ended(&self.turns[*turn]),
            (_, Entry::Tool(call)) if self.detailed => match call.judged() {
                Some(reason) => Shown::Judged(entry, reason),
                None => Shown::Entry(entry),
            },
            _ => Shown::Entry(entry),
        }
    }

    /// The plan the model wrote last, while steps of it are left.
    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }

    /// The subagents of the turn that runs, at work: their kind and their task.
    pub fn team(&self) -> impl Iterator<Item = (&str, &str)> {
        let from = match self.turns.last() {
            Some(turn) if turn.end.is_none() => turn.head.unwrap_or(self.entries.len()),
            _ => self.entries.len(),
        };
        self.entries[from..].iter().filter_map(|entry| match entry {
            Entry::Tool(call) if call.state == ToolState::Running => match &call.activity {
                Activity::Delegating { agent, task } => Some((agent.as_str(), task.as_str())),
                _ => None,
            },
            _ => None,
        })
    }

    /// What the agent is doing now: the call that runs last, else what the model streams.
    pub fn doing(&self) -> Doing<'_> {
        let running = self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Tool(call) if call.state == ToolState::Running => Some(call.title()),
            _ => None,
        });
        match (running, self.open) {
            (None, _) if self.compacting => Doing::Compacting,
            (Some(title), _) => Doing::Tool(title),
            (None, Open::Thinking) => Doing::Thinking,
            (None, Open::Text) => Doing::Writing,
            (None, Open::Nothing) => Doing::Waiting,
        }
    }

    /// The turns from now on are priced for `model`.
    pub fn use_model(&mut self, model: &str) {
        model.clone_into(&mut self.model);
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// How many times the entry `at` changed since it was added.
    pub fn revision(&self, at: usize) -> u64 {
        // A call that runs shows its counter: its line is drawn again each second.
        let seconds = match &self.entries[at] {
            Entry::Tool(call) => call.running_for().map_or(0, |ran| ran.as_secs()),
            _ => 0,
        };
        self.revisions[at].wrapping_add(seconds << 32)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// What the user typed: a turn begins, and the turns before it that ended fold.
    pub fn say(&mut self, text: String) {
        if let Some(turn) = self.turns.last_mut()
            && turn.end.is_none()
        {
            // A replayed turn has no end: the next prompt closes it.
            turn.close(self.entries.len(), Outcome::Done);
        }
        self.fold();
        let at = self.entries.len();
        self.turns.push(Turn::new(Some(at)));
        self.push(Entry::User(text));
        self.places[at] = Place::Heads(self.turns.len() - 1);
    }

    /// Keeps the turns that end open, as the `verbose` setting of Claude Code does.
    pub fn set_summaries(&mut self, on: bool) {
        self.summaries = on;
    }

    pub fn set_verbose(&mut self, verbose: bool) {
        self.verbose = verbose;
    }

    /// Folds the turns that ended, but for one that failed, unless the session is verbose.
    fn fold(&mut self) {
        while let Some(turn) = self.turns.get(self.folded) {
            let (Some(head), Some(end)) = (turn.head, turn.end) else {
                if turn.end.is_none() {
                    return;
                }
                self.folded += 1;
                continue;
            };
            if turn.outcome != Outcome::Failed && !self.verbose {
                self.set_folded(self.folded, head, end, true);
            }
            self.folded += 1;
        }
        self.evict();
    }

    /// The folded turns can drop their entries, as the host re-reads them from the journal.
    /// Drops the turn of the `back`-th prompt from the last (1 is the last) and all after it, as a
    /// `/rewind` of the conversation does; `false`, leaving it whole, when there are fewer.
    pub fn cut_before_prompt(&mut self, back: usize) -> bool {
        let prompted: Vec<usize> = self
            .turns
            .iter()
            .enumerate()
            .filter(|(_, turn)| {
                turn.head
                    .is_some_and(|head| matches!(self.entries.get(head), Some(Entry::User(_))))
            })
            .map(|(at, _)| at)
            .collect();
        let Some(turn) = back
            .checked_sub(1)
            .and_then(|back| prompted.len().checked_sub(back + 1))
            .map(|at| prompted[at])
        else {
            return false;
        };
        let Some(head) = self.turns[turn].head else {
            return false;
        };
        self.entries.truncate(head);
        self.revisions.truncate(head);
        self.places.truncate(head);
        self.hidden.truncate(head);
        self.stepped.truncate(head);
        self.turns.truncate(turn);
        self.folded = self.folded.min(turn);
        self.evicted_to = self.evicted_to.min(turn);
        self.exploring = None;
        self.plan = None;
        self.open = Open::Nothing;
        self.streamed = false;
        true
    }

    pub fn set_evicting(&mut self, on: bool) {
        self.evicting = on;
    }

    /// Drops the entries of the folded turns more than `KEPT_TURNS` behind the last one.
    fn evict(&mut self) {
        if !self.evicting {
            return;
        }
        let limit = self.turns.len().saturating_sub(KEPT_TURNS).min(self.folded);
        while self.evicted_to < limit {
            let turn = self.evicted_to;
            self.evicted_to += 1;
            let (Some(head), Some(end)) = (self.turns[turn].head, self.turns[turn].end) else {
                continue;
            };
            if !matches!(self.places[head], Place::Folds(_)) || end <= head + 1 {
                continue;
            }
            let answer = self.answer(head, end);
            for at in (head + 1..end).filter(|at| Some(*at) != answer) {
                self.entries[at] = Entry::Evicted;
                self.places[at] = Place::Own;
                self.revisions[at] += 1;
            }
            self.turns[turn].evicted = true;
        }
    }

    /// Which prompt of the session the evicted turn headed by entry `at` is, to re-read it.
    pub fn evicted(&self, at: usize) -> Option<usize> {
        let turn = match self.places.get(at)? {
            Place::Folds(turn) if self.turns[*turn].evicted => *turn,
            _ => return None,
        };
        Some(
            self.turns[..turn]
                .iter()
                .filter(|t| t.head.is_some())
                .count(),
        )
    }

    /// Puts back the entries of the evicted turn headed by `at` from its `messages` (the prompt
    /// first); `false` when they no longer fit the room the turn kept.
    pub fn restore(&mut self, at: usize, messages: &[Message]) -> bool {
        let Some(Place::Folds(turn)) = self.places.get(at).copied() else {
            return false;
        };
        let Some(end) = self.turns[turn].end else {
            return false;
        };
        let mut scratch = Conversation::new(&self.model);
        scratch.summaries = self.summaries;
        scratch.replay(messages);
        if scratch.entries.len() <= 1 || scratch.entries.len() - 1 > end - at - 1 {
            return false;
        }
        let entries = scratch.entries.drain(1..).collect::<Vec<_>>();
        let places = scratch.places.drain(1..).collect::<Vec<_>>();
        for (i, slot) in (at + 1..end).enumerate() {
            let (entry, place) = match (entries.get(i), places.get(i)) {
                (Some(entry), Some(place)) => (entry.clone(), *place),
                _ => (Entry::Evicted, Place::Own),
            };
            self.entries[slot] = entry;
            self.places[slot] = match place {
                Place::Explores(to) => Place::Explores(to + at),
                other => other,
            };
            self.revisions[slot] += 1;
        }
        self.turns[turn].evicted = false;
        true
    }

    /// The final answer of the turn whose prompt is `head` and whose end is before `end`.
    fn answer(&self, head: usize, end: usize) -> Option<usize> {
        (head + 1..end)
            .rev()
            .find(|at| matches!(self.entries[*at], Entry::Assistant(_)))
    }

    /// Folds turn `turn`, its prompt at `head` and its end before `end`, or unfolds it: folded,
    /// the prompt and the final answer stay whole, the calls shrink to their line and the
    /// thoughts and the words between them hide.
    fn set_folded(&mut self, turn: usize, head: usize, end: usize, folded: bool) {
        self.places[head] = match folded {
            true => Place::Folds(turn),
            false => Place::Heads(turn),
        };
        self.revisions[head] += 1;
        let answer = self.answer(head, end);
        for at in head + 1..end {
            let between = match &self.entries[at] {
                Entry::Thinking { .. } | Entry::Progress(_) => true,
                Entry::Assistant(_) => Some(at) != answer,
                _ => false,
            };
            self.hidden[at] = folded && between;
            self.stepped[at] = folded;
            self.revisions[at] += 1;
        }
    }

    /// Folds or unfolds the finished turn whose prompt is entry `at`; `false` when `at` is not
    /// the prompt of a finished turn. A turn unfolded this way stays open.
    pub fn toggle_turn(&mut self, at: usize) -> bool {
        let turn = match self.places.get(at) {
            Some(Place::Heads(turn) | Place::Folds(turn)) => *turn,
            _ => return false,
        };
        let Some(end) = self.turns[turn].end else {
            return false;
        };
        if self.turns[turn].evicted {
            return false;
        }
        let folded = matches!(self.places[at], Place::Heads(_));
        self.set_folded(turn, at, end, folded);
        true
    }

    /// Shows the findings of entry `at` one step deeper; false when it holds none.
    pub fn zoom(&mut self, at: usize) -> bool {
        let Some(Entry::Findings { zoom, .. }) = self.entries.get_mut(at) else {
            return false;
        };
        *zoom = zoom.next();
        self.touch(at);
        true
    }

    /// Enter in Ctrl+O on a proof: the diff of a commit or the output of a verification opens
    /// in place (or closes); a pull request or a capture is given back to open outside.
    pub fn open_proof(&mut self, at: usize) -> Option<Option<ProofTarget>> {
        let Some(Entry::Proof { proof, opened }) = self.entries.get_mut(at) else {
            return None;
        };
        let target = match (proof.as_ref(), opened.is_some()) {
            (_, true) => {
                *opened = None;
                None
            }
            (Proof::Commit { sha, repo }, false) => {
                *opened = Some(commit_diff(sha, repo.as_deref()));
                None
            }
            (
                Proof::Check {
                    command,
                    exit_code,
                    excerpt,
                },
                false,
            ) => {
                *opened = Some(format!("$ {command}  → {exit_code}\n{excerpt}"));
                None
            }
            (Proof::PullRequest { url, .. }, false) => Some(ProofTarget::Url(url.clone())),
            (Proof::Capture { path }, false) => Some(ProofTarget::Path(path.clone())),
        };
        self.touch(at);
        Some(target)
    }

    /// Unfolds every finished turn, for Ctrl+O; returns the prompts of the turns it unfolded,
    /// for [`Conversation::refold`].
    pub fn unfold_all(&mut self) -> Vec<usize> {
        let folded = (0..self.places.len())
            .filter(|at| matches!(self.places[*at], Place::Folds(_)))
            .collect::<Vec<_>>();
        for &at in &folded {
            self.toggle_turn(at);
        }
        folded
    }

    /// `/focus`: shows only the prompts, the answers and the recaps, or everything again.
    pub(crate) fn set_focus(&mut self, focus: bool) {
        if self.focus == focus {
            return;
        }
        self.focus = focus;
        for at in 0..self.entries.len() {
            self.touch(at);
        }
    }

    pub(crate) fn focused(&self) -> bool {
        self.focus
    }

    /// `/raw`: draws the answers as written, or as usual again.
    pub(crate) fn set_raw(&mut self, raw: bool) {
        if self.raw == raw {
            return;
        }
        self.raw = raw;
        for at in 0..self.entries.len() {
            self.touch(at);
        }
    }

    pub(crate) fn raw(&self) -> bool {
        self.raw
    }

    /// The call entry `at` shows: its id and the line that names it.
    pub(crate) fn call_at(&self, at: usize) -> Option<(&str, String)> {
        match self.entries.get(at)? {
            Entry::Tool(call) => Some((&call.id, format!("{} {}", call.name, call.summary))),
            _ => None,
        }
    }

    /// Shows what only Ctrl+O shows (the accords of the judge), or hides it again.
    pub fn detail(&mut self, shown: bool) {
        if self.detailed == shown {
            return;
        }
        self.detailed = shown;
        let judged = (0..self.entries.len())
            .filter(|at| match &self.entries[*at] {
                Entry::Tool(call) => call.judged.is_some(),
                Entry::Proof { .. } => true,
                _ => false,
            })
            .collect::<Vec<_>>();
        for at in judged {
            self.touch(at);
        }
    }

    /// Folds again the turns of `prompts` that are still open: back from Ctrl+O.
    pub fn refold(&mut self, prompts: &[usize]) {
        for &at in prompts {
            if matches!(self.places.get(at), Some(Place::Heads(_))) {
                self.toggle_turn(at);
            }
        }
    }

    /// Whether entry `at` is the prompt of a turn.
    pub fn heads_turn(&self, at: usize) -> bool {
        matches!(self.places[at], Place::Heads(_) | Place::Folds(_))
    }

    /// Whether entry `at` shows a failure: a call or a command that failed, tests that failed,
    /// an error, a turn that failed.
    pub fn fails(&self, at: usize) -> bool {
        match (&self.entries[at], self.places[at]) {
            (_, Place::Heads(turn) | Place::Folds(turn)) => {
                self.turns[turn].outcome == Outcome::Failed
            }
            (Entry::Tool(call), _) => {
                matches!(call.state, ToolState::Failed(_))
                    || call.tests.as_ref().is_some_and(|tests| tests.failed() > 0)
            }
            (Entry::Notice { level, .. }, _) => *level == Level::Error,
            (Entry::Command { output, .. }, _) => output.as_ref().is_some_and(|output| !output.ok),
            _ => false,
        }
    }

    /// The file of entry `at` and its line, for the editor: where its tests first failed, the
    /// line an edit wrote, the file a call read or edited; `None` for an entry with no file.
    pub(crate) fn place(&self, at: usize) -> Option<EditorPlace> {
        let Entry::Tool(call) = self.entries.get(at)? else {
            return None;
        };
        let failed = call.tests.iter().flat_map(TestReport::failures);
        if let Some(place) = failed
            .filter_map(|failure| failure.location.as_deref())
            .find_map(EditorPlace::located)
        {
            return Some(place);
        }
        if let Some(diff) = &call.diff {
            let written = diff
                .lines()
                .iter()
                .find(|line| line.change == Change::Added && !line.text.trim().is_empty());
            return Some(match written {
                Some(line) => EditorPlace::holding(diff.path(), &line.text),
                None => EditorPlace::file(diff.path()),
            });
        }
        match &call.activity {
            Activity::Reading { path } | Activity::Editing { path } => {
                Some(EditorPlace::file(path))
            }
            _ => None,
        }
    }

    /// The files the session changed, by path, with the lines added and removed over its turns.
    pub(crate) fn changed_files(&self) -> std::collections::BTreeMap<&str, (usize, usize)> {
        let mut files = std::collections::BTreeMap::new();
        for (path, change) in self.turns.iter().flat_map(|turn| turn.recap.files()) {
            let entry: &mut (usize, usize) = files.entry(path).or_default();
            entry.0 += change.added;
            entry.1 += change.removed;
        }
        files
    }

    /// What the session did and left open, for the recap when the user leaves; `None` when no
    /// prompt was sent.
    pub(crate) fn recap(&self) -> Option<SessionRecap<'_>> {
        let title = self
            .turns
            .iter()
            .find_map(|turn| match &self.entries[turn.head?] {
                Entry::User(text) => text.lines().map(str::trim).find(|line| !line.is_empty()),
                _ => None,
            })?;
        let files: std::collections::BTreeSet<&str> = self
            .turns
            .iter()
            .flat_map(|turn| turn.recap.files().map(|(path, _)| path))
            .collect();
        Some(SessionRecap {
            title,
            turns: self.turns.iter().filter(|turn| turn.head.is_some()).count(),
            files: files.len(),
            tests: self.turns.iter().rev().find_map(|turn| turn.recap.tests()),
            open_steps: self
                .plan
                .as_ref()
                .map_or(0, |plan| plan.total().saturating_sub(plan.done())),
            agents: self.team().map(|(agent, _)| agent).collect(),
        })
    }

    /// The prompt of the turn entry `at` belongs to, as it was typed; `None` before the first
    /// prompt, and for a turn nobody prompted.
    pub(crate) fn prompt_of(&self, at: usize) -> Option<&str> {
        let head = self.turns.iter().rev().find_map(|turn| {
            let head = turn.head.filter(|head| *head <= at)?;
            turn.end.is_none_or(|end| at < end).then_some(head)
        })?;
        match &self.entries[head] {
            Entry::User(text) => Some(text),
            _ => None,
        }
    }

    /// What the turn that holds entry `at` changed: the snapshot its review is asked by.
    pub(crate) fn changes_of(&self, at: usize) -> TurnChanges<'_> {
        let turn = self.turns.iter().rev().find(|turn| {
            turn.head.is_some_and(|head| head <= at) && turn.end.is_none_or(|end| at < end)
        });
        match turn {
            None => TurnChanges::Outside,
            Some(turn) => match turn.snapshot.as_deref() {
                Some(snapshot) => TurnChanges::Since(snapshot),
                None => TurnChanges::Nothing,
            },
        }
    }

    /// The turn that runs, if one does.
    fn running(&mut self) -> Option<&mut Turn> {
        self.turns.last_mut().filter(|turn| turn.end.is_none())
    }

    /// Ends the turn that runs as `outcome`, after its closing entry.
    fn end_turn(&mut self, outcome: Outcome) {
        let end = self.entries.len();
        if let Some(turn) = self.running() {
            turn.close(end, outcome);
        }
    }

    /// How many turns ended.
    pub(crate) fn turn_count(&self) -> usize {
        self.turns.len()
    }

    /// The warnings and errors told so far, one per line.
    pub fn warnings(&self) -> String {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Notice { level, text } if *level != Level::Info => Some(format!(
                    "{}: {text}",
                    if *level == Level::Error {
                        "error"
                    } else {
                        "warning"
                    }
                )),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.push(Entry::Notice {
            level,
            text: text.into(),
        });
    }

    /// The user runs `command` with `!`.
    pub fn run_command(&mut self, command: &str) {
        self.push(Entry::Command {
            command: command.to_owned(),
            output: None,
        });
    }

    /// The command that runs came to `output`.
    pub fn finish_command(&mut self, output: ShellOutput) {
        let running =
            self.entries
                .iter_mut()
                .enumerate()
                .rev()
                .find_map(|(at, entry)| match entry {
                    Entry::Command { output, .. } if output.is_none() => Some((at, output)),
                    _ => None,
                });
        if let Some((at, slot)) = running {
            *slot = Some(output);
            self.touch(at);
        }
    }

    /// Shows the messages of a journaled session, as they were exchanged. A call whose result
    /// the journal lacks (the process was killed) shows as cancelled.
    pub fn replay(&mut self, messages: &[Message]) {
        for message in messages {
            match message.role {
                Role::User => self.replay_user(&message.content),
                Role::Assistant => self.add_assistant_blocks(&message.content, true),
                // Said to the model, not to the person: nothing to show.
                Role::System => {}
            }
        }
        self.cancel_running();
    }

    fn replay_user(&mut self, blocks: &[ContentBlock]) {
        for block in blocks {
            match block {
                ContentBlock::Text { text, .. } => self.say(text.clone()),
                ContentBlock::Image { source } => self.say(format!("[{}]", source.media_type())),
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => self.finish_tool(tool_use_id, content, *is_error, None),
                _ => {}
            }
        }
    }

    /// Takes one event of the core. `elapsed` is how long the turn ran, for the event that ends it.
    pub fn apply(&mut self, event: &Event, elapsed: Option<Duration>) {
        match event {
            Event::TextDelta { text, .. } => self.stream(Open::Text, text),
            Event::ThinkingDelta { text, .. } => self.stream(Open::Thinking, text),
            Event::AssistantMessage { message, .. } => {
                if !self.streamed {
                    self.add_assistant_blocks(&message.content, false);
                }
                self.open = Open::Nothing;
                self.streamed = false;
            }
            Event::ToolCall {
                id, name, input, ..
            } => {
                if let Some(plan) = Plan::of(name, input) {
                    self.plan = plan;
                }
                let mut call = ToolCall::new(id, name, input);
                if let Activity::Delegating { agent, .. } = &call.activity {
                    call.color = self.agent_color(agent);
                }
                self.push(Entry::Tool(Box::new(call)));
            }
            Event::ToolResult {
                id,
                content,
                is_error,
                refusal,
                ..
            } => self.finish_tool(id, content, *is_error, refusal.as_ref()),
            Event::ToolProgress { id, lines, .. } => self.progress(id, lines),
            Event::Delivered { text, delivery, .. } => match delivery {
                Delivery::Steered => self.push(Entry::User(text.clone())),
                Delivery::Turn => self.say(text.clone()),
            },
            Event::TurnStarted { at, .. } => {
                if self.running().is_none() {
                    // A turn nobody prompted: a report of the background.
                    self.turns.push(Turn::new(None));
                }
                if let Some(turn) = self.running() {
                    turn.begin(*at);
                    if let Some(head) = turn.head {
                        self.touch(head);
                    }
                }
            }
            Event::TurnEnd { usage, .. } => {
                self.close_turn();
                let summary = TurnSummary {
                    usage: *usage,
                    cost: usage.cost_usd(&self.model),
                    elapsed,
                };
                match self.turns.len().checked_sub(1) {
                    Some(turn) if self.turns[turn].end.is_none() => {
                        self.push(Entry::TurnEnd(turn));
                        let end = self.entries.len();
                        self.turns[turn].finish(end, summary);
                    }
                    _ => {}
                }
            }
            Event::BackgroundResult {
                content, is_error, ..
            } => {
                let level = if *is_error {
                    Level::Warning
                } else {
                    Level::Info
                };
                let report = first_line(&content.text());
                self.notice(level, format!("A background agent finished: {report}"));
            }
            Event::ModelFallback { fallback, .. } => self.notice(
                Level::Warning,
                format!(
                    "{} is busy or unavailable: {} answers this request",
                    fallback.from, fallback.to
                ),
            ),
            Event::AccountSwitch { switch, .. } => self.notice(
                Level::Warning,
                format!(
                    "account '{}' of {}: {}; switching to '{}'",
                    switch.from, switch.provider, switch.reason, switch.to
                ),
            ),
            Event::Compacted {
                trigger,
                tokens_before,
                tokens_after,
                ..
            } => {
                self.compacting = false;
                let mut kept = Vec::new();
                if self.plan.is_some() {
                    kept.push("plan");
                }
                if !self.changed_files().is_empty() {
                    kept.push("files");
                }
                if self.entries.iter().any(|entry| {
                    matches!(entry, Entry::Tool(call) if call.tests().is_some_and(|tests| tests.failed() > 0))
                }) {
                    kept.push("failing tests");
                }
                let at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs());
                self.push(Entry::Compacted {
                    at,
                    manual: *trigger == tmrw_core::CompactTrigger::Manual,
                    tokens_before: *tokens_before,
                    tokens_after: *tokens_after,
                    kept,
                });
            }
            Event::Chapter {
                chapter,
                tokens_before,
                tokens_after,
                opaque,
                ..
            } => self.push(Entry::Chapter {
                chapter: *chapter,
                tokens_before: *tokens_before,
                tokens_after: *tokens_after,
                opaque: *opaque,
            }),
            Event::ChapterAbandoned { chapter, .. } => self.notice(
                Level::Info,
                format!(
                    "Back to the full history: chapter {chapter} is undone, the turn is redone."
                ),
            ),
            Event::CompactionFailed { message, .. } => self.notice(
                Level::Warning,
                format!(
                    "The conversation could not be compacted, going on with it as it is: {message}"
                ),
            ),
            // The deltas show the message as it comes, `AssistantMessage` once it is whole.
            Event::MessageStart { .. } | Event::BlockDone { .. } => {}
            // The summary of a turn counts the calls of the conversation, not of its subagents.
            Event::SubagentUsage { .. }
            | Event::SubagentActivity { .. }
            | Event::AgentTranscript { .. }
            | Event::AgentWritten { .. } => {}
            // The state the session pushed: its line stands over the input, its three lines here.
            Event::Progress { progress, .. } => {
                self.push(Entry::Progress(Box::new(progress.clone())));
            }
            // The queue stands over the input, the quota and the cost in the status row.
            Event::Queue { .. }
            | Event::Quota { .. }
            | Event::Cost { .. }
            | Event::Checkout { .. }
            | Event::Waiting { .. }
            | Event::Plan { .. } => {}
            Event::Proof { proof, .. } => {
                if let Some(turn) = self.turns.last_mut() {
                    turn.recap.proved(proof);
                }
                self.push(Entry::Proof {
                    proof: Box::new(proof.clone()),
                    opened: None,
                });
            }
            // The dialog shows it, not the conversation.
            Event::PermissionRequest { .. }
            | Event::PermissionWithdrawn { .. }
            | Event::InboundHeld { .. } => {}
            // The inbox shows them in its own places, not in the conversation.
            Event::DecisionParked { .. } | Event::DecisionSettled { .. } => {}
            // The screen tells them, as the answers of `/undo` and `/diff`.
            Event::Undone { .. }
            | Event::Rewound { .. }
            | Event::Diff { .. }
            | Event::Review { .. } => {}
            Event::TurnSnapshot { snapshot, .. } => {
                if let Some(turn) = self.turns.last_mut() {
                    turn.snapshot = Some(snapshot.clone());
                }
            }
            Event::BashEditDiff { id, diff, .. } => self.bash_changes(id, diff),
            // A refusal of the judge shows with the call, a referral in the question: only an
            // accord is left to tell, in Ctrl+O.
            Event::Security { id, event, .. } => {
                if let Some(reason) = event.accord() {
                    self.allowed_by_judge(id, reason);
                }
            }
            // `/context` shows them, in a pager.
            Event::CacheTurn { .. }
            | Event::ExecutorTurn { .. }
            | Event::Context { .. }
            | Event::ContextDecision { .. } => {}
            Event::FastModeChanged { loss, .. } => {
                if let Some(loss) = loss {
                    self.notice(Level::Warning, loss.words());
                }
            }
            Event::ContextChanged { change, .. } => match change {
                ContextChange::Autocompact { setting, quality } => self.notice(
                    Level::Info,
                    match setting {
                        Autocompact::Off => "Autocompact off: only the ceiling of the window \
                                             compacts."
                            .to_owned(),
                        _ => {
                            format!("Autocompact on: the quality zone starts at {quality} tokens.")
                        }
                    },
                ),
                ContextChange::CompactPreview {
                    total,
                    kept,
                    tokens,
                } => self.notice(
                    Level::Info,
                    format!(
                        "A compaction would keep the last {kept} of {total} messages as they \
                         are and summarize the rest ({tokens} tokens now)."
                    ),
                ),
                ContextChange::Pinned { text } => self.notice(
                    Level::Info,
                    format!(
                        "Pinned, a compaction will carry it over: {}",
                        first_line(text)
                    ),
                ),
            },
            Event::Interrupted { interruption, .. } => {
                let cut = interruption
                    .cut()
                    .iter()
                    .filter_map(|id| self.call(id))
                    .map(|call| match call.summary() {
                        "" => call.title().label(tmrw_config::Lang::En),
                        summary => summary.to_owned(),
                    })
                    .collect();
                self.close_turn();
                self.push(Entry::Interrupted {
                    interruption: interruption.clone(),
                    cut,
                });
                self.end_turn(Outcome::Interrupted);
            }
            Event::BackgroundStopped { .. }
            | Event::WorktreesCleaned { .. }
            | Event::Insights { .. }
            | Event::Title { .. }
            | Event::History { .. }
            | Event::Commands { .. }
            | Event::MissionView { .. } => {}
            Event::TaskCreated { .. }
            | Event::TaskStarted { .. }
            | Event::TaskFinished { .. }
            | Event::TaskParked { .. } => {}
            Event::TaskEstimated {
                announcement,
                over_budget,
                ..
            } => self.notice(
                match over_budget {
                    true => Level::Warning,
                    false => Level::Info,
                },
                announcement.clone(),
            ),
            // The screen tells it in a notice.
            Event::Subtask { .. } => {}
            // The screen shows them over the conversation, out of it.
            Event::RemotePrompt { text, .. } => self.say(text.clone()),
            Event::AsideAnswer { .. } | Event::Recap { .. } => {}
            // The report of a skill the person typed answers in place of the model.
            Event::SkillForked {
                report, is_error, ..
            } => {
                self.close_turn();
                match is_error {
                    true => self.notice(Level::Error, report.clone()),
                    false => self.push(Entry::Assistant(report.clone())),
                }
                self.end_turn(match is_error {
                    true => Outcome::Failed,
                    false => Outcome::Done,
                });
            }
            // The prompt never reached the model: it ends like an error.
            Event::PromptStopped { message, .. } => {
                self.close_turn();
                self.notice(Level::Error, message.clone());
                self.end_turn(Outcome::Failed);
            }
            Event::HookWarning { message, .. } => self.notice(Level::Warning, message.clone()),
            Event::Findings { findings, .. } => self.push(Entry::Findings {
                findings: Box::new(findings.clone()),
                zoom: FindingsZoom::Lines,
            }),
            Event::WorktreeConflict { file, .. } => self.notice(
                Level::Warning,
                format!(
                    "{file} changed by two agents in separate worktrees: expect a merge conflict"
                ),
            ),
            Event::Stagnation { stuck, .. } => self.notice(
                Level::Info,
                format!("stuck: {} · replanning", stuck.reason()),
            ),
            // As Claude Code: no turn was open, the person is told the compaction failed.
            Event::Error { message, .. } if self.compacting => {
                self.compacting = false;
                self.notice(
                    Level::Error,
                    format!("Error compacting conversation: {message}"),
                );
            }
            Event::Error { kind, message, .. } => {
                self.close_turn();
                match wait_reason(*kind) {
                    // A wait of the API or of the quota is no fault: why, and until when, in amber.
                    Some(why) => self.notice(Level::Warning, format!("{why}: {message}")),
                    None => self.notice(Level::Error, format!("{kind:?}: {message}")),
                }
                self.end_turn(Outcome::Failed);
            }
        }
    }

    fn push(&mut self, entry: Entry) {
        self.open = Open::Nothing;
        let at = self.entries.len();
        let explores = matches!(&entry, Entry::Tool(call) if call.activity.explores());
        let thinks = matches!(entry, Entry::Thinking { .. });
        self.entries.push(entry);
        self.revisions.push(0);
        self.places.push(Place::Own);
        self.hidden.push(false);
        self.stepped.push(false);
        match (explores, self.exploring) {
            (true, Some((first, _))) => {
                self.places[first] = Place::Explores(at);
                self.revisions[first] += 1;
                for inside in first + 1..=at {
                    if self.places[inside] != Place::Inside {
                        self.places[inside] = Place::Inside;
                        self.revisions[inside] += 1;
                    }
                }
                self.exploring = Some((first, at));
            }
            (true, None) => self.exploring = Some((at, at)),
            // A thought between two reads is part of the exploring.
            (false, _) if thinks => {}
            (false, _) => self.exploring = None,
        }
    }

    fn touch(&mut self, at: usize) {
        self.revisions[at] += 1;
    }

    fn stream(&mut self, kind: Open, text: &str) {
        self.streamed = true;
        let last = self.entries.len().saturating_sub(1);
        match (self.open == kind, self.entries.last_mut(), kind) {
            (true, Some(Entry::Assistant(shown)), Open::Text) => {
                shown.push_str(text);
                self.touch(last);
            }
            (true, Some(Entry::Thinking { chars, text: kept }), Open::Thinking) => {
                *chars += text.chars().count();
                if self.summaries {
                    kept.push_str(text);
                }
                self.touch(last);
            }
            (_, _, Open::Text) => self.push(Entry::Assistant(text.to_owned())),
            (_, _, _) => {
                let kept = if self.summaries {
                    text.to_owned()
                } else {
                    String::new()
                };
                self.push(Entry::Thinking {
                    chars: text.chars().count(),
                    text: kept,
                });
            }
        }
        self.open = kind;
    }

    fn add_assistant_blocks(&mut self, blocks: &[ContentBlock], with_tool_calls: bool) {
        for block in blocks {
            match block {
                ContentBlock::Text { text, .. } => self.push(Entry::Assistant(text.clone())),
                ContentBlock::Thinking { thinking, .. } => {
                    let text = if self.summaries {
                        thinking.clone()
                    } else {
                        String::new()
                    };
                    self.push(Entry::Thinking {
                        chars: thinking.chars().count(),
                        text,
                    });
                }
                ContentBlock::ToolUse { id, name, input } if with_tool_calls => {
                    self.push(Entry::Tool(Box::new(ToolCall::new(id, name, input))));
                }
                ContentBlock::ServerToolUse { id, name, input } => {
                    let mut call = ToolCall::new(id, name, input);
                    call.state = ToolState::Done("run by the API".into());
                    self.push(Entry::Tool(Box::new(call)));
                }
                _ => {}
            }
        }
    }

    /// The judge let call `id` run, for `reason`.
    fn allowed_by_judge(&mut self, id: &str, reason: &str) {
        let found = self
            .entries
            .iter_mut()
            .enumerate()
            .rev()
            .find_map(|(at, entry)| match entry {
                Entry::Tool(call) if call.id == id => Some((at, call)),
                _ => None,
            });
        if let Some((at, call)) = found {
            call.judged = Some(reason.into());
            self.touch(at);
        }
    }

    /// The live tail of the running call `id`.
    fn bash_changes(&mut self, id: &str, diff: &tmrw_core::BashEditDiff) {
        let changed = diff
            .files()
            .iter()
            .flat_map(|file| file.hunks())
            .flat_map(|hunk| hunk.lines())
            .filter_map(|line| {
                let change = match line.chars().next()? {
                    '+' => Change::Added,
                    '-' => Change::Removed,
                    _ => return None,
                };
                Some(DiffLine {
                    change,
                    text: line[1..].to_owned(),
                    number: None,
                })
            })
            .collect();
        let found = self
            .entries
            .iter_mut()
            .enumerate()
            .rev()
            .find_map(|(at, entry)| match entry {
                Entry::Tool(call) if call.id == id => Some((at, call)),
                _ => None,
            });
        if let Some((at, call)) = found {
            call.changed = changed;
            self.touch(at);
        }
    }

    fn progress(&mut self, id: &str, lines: &[String]) {
        let found = self
            .entries
            .iter_mut()
            .enumerate()
            .rev()
            .find_map(|(at, entry)| match entry {
                Entry::Tool(call) if call.id == id => Some((at, call)),
                _ => None,
            });
        if let Some((at, call)) = found {
            call.tail = lines.to_vec();
            self.touch(at);
        }
    }

    fn finish_tool(
        &mut self,
        id: &str,
        content: &ToolContent,
        is_error: bool,
        refusal: Option<&Refusal>,
    ) {
        let found = self
            .entries
            .iter_mut()
            .enumerate()
            .rev()
            .find_map(|(at, entry)| match entry {
                Entry::Tool(call) if call.id == id => Some((at, call)),
                _ => None,
            });
        let Some((at, call)) = found else {
            return;
        };
        call.finish(&content.text(), is_error, refusal);
        let diff = call.diff().cloned();
        let tests = call.tests().cloned();
        self.touch(at);
        // The leader of a group of reads draws its members.
        if let Some(first) = self.places[..at]
            .iter()
            .rposition(|place| *place != Place::Inside)
            && matches!(self.places[first], Place::Explores(last) if last >= at)
        {
            self.touch(first);
        }
        if let Some(turn) = self.turns.last_mut() {
            if let Some(diff) = &diff {
                turn.recap.edited(diff);
            }
            if let Some(tests) = &tests {
                turn.recap.tested(tests);
            }
        }
    }

    /// The turn is over: nothing it started still runs.
    fn close_turn(&mut self) {
        self.open = Open::Nothing;
        self.streamed = false;
        self.cancel_running();
    }

    /// The call `id`, the last one that has it.
    pub(crate) fn call(&self, id: &str) -> Option<&ToolCall> {
        self.entries.iter().rev().find_map(|entry| match entry {
            Entry::Tool(call) if call.id == id => Some(&**call),
            _ => None,
        })
    }

    fn cancel_running(&mut self) {
        for (at, entry) in self.entries.iter_mut().enumerate() {
            if let Entry::Tool(call) = entry
                && call.state == ToolState::Running
            {
                call.state = ToolState::Cancelled;
                call.proposal = None;
                self.revisions[at] += 1;
            }
        }
    }
}

/// The main argument of a call, on one line.
fn summarize_input(name: &str, input: &Value) -> String {
    let key = match name {
        "Bash" => "command",
        "Read" | "Write" | "Edit" => "file_path",
        "NotebookEdit" => "notebook_path",
        "Grep" | "Glob" => "pattern",
        "WebFetch" => "url",
        "WebSearch" => "query",
        "Task" => "description",
        "Skill" => "skill",
        _ => "",
    };
    let chosen = input.get(key).and_then(Value::as_str).or_else(|| {
        input
            .as_object()?
            .values()
            .find_map(|value| value.as_str().filter(|text| !text.trim().is_empty()))
    });
    chosen.map(first_line).unwrap_or_default()
}

/// The result of a call on one line: the line itself when there is one, else how many.
fn summarize_output(text: &str) -> String {
    match text.lines().filter(|line| !line.trim().is_empty()).count() {
        0 => "no output".to_owned(),
        1 => first_line(text),
        count => format!("{count} lines"),
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Why the API made the turn wait, for the errors that are a wait rather than a fault.
fn wait_reason(kind: tmrw_provider::ErrorKind) -> Option<&'static str> {
    match kind {
        tmrw_provider::ErrorKind::RateLimited => Some("Rate limited"),
        tmrw_provider::ErrorKind::QuotaExhausted => Some("Usage limit reached"),
        tmrw_provider::ErrorKind::Overloaded => Some("The API is overloaded"),
        _ => None,
    }
}

/// What `git show` says of the commit `sha`, in `repo` or the folder of the session, cut to
/// [`DIFF_LINES`] lines.
fn commit_diff(sha: &str, repo: Option<&str>) -> String {
    let mut git = std::process::Command::new("git");
    if let Some(repo) = repo {
        git.arg("-C").arg(repo);
    }
    let output = git
        .args(["show", "--no-color", "--stat", "--patch", sha, "--"])
        .stdin(std::process::Stdio::null())
        .output();
    let text = match output {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).into_owned()
        }
        Ok(output) => String::from_utf8_lossy(&output.stderr).into_owned(),
        Err(error) => error.to_string(),
    };
    let mut lines: Vec<&str> = text.lines().take(DIFF_LINES + 1).collect();
    if lines.len() > DIFF_LINES {
        lines.truncate(DIFF_LINES);
        lines.push("…");
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tmrw_core::{Refusal, SessionId};
    use tmrw_provider::{ErrorKind, StopReason};

    use super::*;

    fn session() -> SessionId {
        SessionId("s".into())
    }

    fn text(text: &str) -> Event {
        Event::TextDelta {
            session_id: session(),
            text: text.into(),
        }
    }

    fn call(id: &str, name: &str, input: Value) -> Event {
        Event::ToolCall {
            session_id: session(),
            id: id.into(),
            name: name.into(),
            input,
        }
    }

    fn result(id: &str, content: &str, is_error: bool) -> Event {
        Event::ToolResult {
            session_id: session(),
            id: id.into(),
            content: content.into(),
            is_error,
            refusal: None,
            masked: 0,
        }
    }

    fn refusal(id: &str, content: &str) -> Event {
        Event::ToolResult {
            session_id: session(),
            id: id.into(),
            content: content.into(),
            is_error: true,
            refusal: Some(Refusal::Person),
            masked: 0,
        }
    }

    fn message(blocks: Vec<ContentBlock>) -> Event {
        Event::AssistantMessage {
            session_id: session(),
            message: Message {
                role: Role::Assistant,
                content: blocks,
            },
            usage: Usage::default(),
            stop_reason: StopReason::EndTurn,
            api_ms: 1,
            effort: None,
        }
    }

    fn tool(conversation: &Conversation, at: usize) -> &ToolCall {
        match &conversation.entries()[at] {
            Entry::Tool(call) => call,
            other => panic!("not a tool call: {other:?}"),
        }
    }

    #[test]
    fn deltas_grow_one_entry_and_a_tool_call_closes_it() {
        let mut conversation = Conversation::new("m");
        for event in [
            text("Hel"),
            text("lo"),
            message(vec![ContentBlock::text("Hello")]),
            call("a", "Bash", json!({"command": "ls -la\nmore"})),
            result("a", "one\ntwo\nthree", false),
            text("Done"),
        ] {
            conversation.apply(&event, None);
        }

        let entries = conversation.entries();
        assert_eq!(entries.len(), 3, "{entries:?}");
        assert_eq!(entries[0], Entry::Assistant("Hello".into()));
        assert_eq!(tool(&conversation, 1).summary(), "ls -la");
        assert_eq!(
            tool(&conversation, 1).state(),
            &ToolState::Done("3 lines".into())
        );
        assert_eq!(entries[2], Entry::Assistant("Done".into()));
    }

    #[test]
    fn a_chapter_is_a_separator_and_its_undoing_a_notice() {
        let mut conversation = Conversation::new("m");
        conversation.apply(
            &Event::Chapter {
                session_id: session(),
                chapter: 2,
                tokens_before: 150_000,
                tokens_after: 9_000,
                opaque: false,
            },
            None,
        );
        conversation.apply(
            &Event::ChapterAbandoned {
                session_id: session(),
                chapter: 2,
            },
            None,
        );
        let entries = conversation.entries();
        assert_eq!(
            entries[0],
            Entry::Chapter {
                chapter: 2,
                tokens_before: 150_000,
                tokens_after: 9_000,
                opaque: false,
            }
        );
        assert!(matches!(
            &entries[1],
            Entry::Notice { level: Level::Info, text } if text.contains("full history")
        ));
    }

    #[test]
    fn a_message_that_was_not_streamed_is_shown_from_its_blocks() {
        let mut conversation = Conversation::new("m");
        conversation.apply(
            &message(vec![
                ContentBlock::Thinking {
                    thinking: "hmm".into(),
                    signature: String::new(),
                },
                ContentBlock::text("Hi"),
                ContentBlock::ToolUse {
                    id: "a".into(),
                    name: "Read".into(),
                    input: json!({}),
                },
            ]),
            None,
        );

        assert_eq!(
            conversation.entries(),
            [
                Entry::Thinking {
                    chars: 3,
                    text: String::new()
                },
                Entry::Assistant("Hi".into())
            ],
            "the tool call comes with its own event"
        );
    }

    #[test]
    fn a_refused_call_is_denied_and_an_error_is_failed() {
        let mut conversation = Conversation::new("m");
        conversation.apply(&call("a", "Bash", json!({"command": "rm x"})), None);
        conversation.apply(&call("b", "Read", json!({"file_path": "/nope"})), None);
        conversation.apply(
            &refusal("a", "Bash needs approval, and tmrw cannot ask."),
            None,
        );
        conversation.apply(&result("b", "No such file\nat all", true), None);

        let ToolState::Denied(denial) = tool(&conversation, 0).state() else {
            panic!("{:?}", tool(&conversation, 0).state());
        };
        assert_eq!(denial.reason(), "Bash needs approval, and tmrw cannot ask.");
        assert_eq!(denial.by(), &Refusal::Person);
        assert_eq!(
            tool(&conversation, 1).state(),
            &ToolState::Failed("No such file".into())
        );
    }

    #[test]
    fn the_end_of_a_turn_carries_the_usage_and_the_cost() {
        let mut conversation = Conversation::new("claude-sonnet-4-5");
        conversation.say("go".into());
        let usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            ..Usage::default()
        };
        conversation.apply(
            &Event::TurnEnd {
                session_id: session(),
                stop_reason: StopReason::EndTurn,
                usage,
            },
            Some(Duration::from_secs(3)),
        );

        let Shown::Ended(turn) = conversation.shown(1) else {
            panic!("no summary")
        };
        let summary = turn.summary().unwrap();
        assert_eq!(summary.usage, usage);
        assert!(summary.cost.is_some_and(|cost| cost > 0.0));
        assert_eq!(summary.elapsed, Some(Duration::from_secs(3)));
    }

    #[test]
    fn an_interrupted_turn_leaves_no_call_running() {
        let mut conversation = Conversation::new("m");
        conversation.apply(&call("a", "Bash", json!({"command": "sleep 9"})), None);
        let interruption = Interruption::new(vec!["a.rs".into()], 2, vec!["a".into()], 1);
        conversation.apply(
            &Event::Interrupted {
                session_id: session(),
                interruption: interruption.clone(),
            },
            None,
        );
        conversation.apply(
            &Event::Error {
                session_id: session(),
                kind: ErrorKind::Network,
                message: "boom".into(),
            },
            None,
        );

        assert_eq!(tool(&conversation, 0).state(), &ToolState::Cancelled);
        assert_eq!(
            conversation.entries()[1],
            Entry::Interrupted {
                interruption,
                cut: vec!["sleep 9".into()],
            }
        );
        assert!(matches!(
            &conversation.entries()[2],
            Entry::Notice { level: Level::Error, text } if text.contains("boom")
        ));
    }

    #[test]
    fn an_entry_changes_its_revision_only_when_it_changes() {
        let mut conversation = Conversation::new("m");
        conversation.apply(&text("Hel"), None);
        conversation.apply(&call("a", "Bash", json!({"command": "ls"})), None);
        let before = (conversation.revision(0), conversation.revision(1));

        conversation.apply(&result("a", "ok", false), None);

        assert_eq!(
            conversation.revision(0),
            before.0,
            "the text did not change"
        );
        assert_ne!(conversation.revision(1), before.1);
        conversation.apply(&text("lo"), None);
        assert_eq!(
            conversation.entries().len(),
            3,
            "a new entry after the call"
        );
        assert_eq!(conversation.revision(2), 0);
    }

    #[test]
    fn a_replayed_session_folds_the_steps_of_every_turn_but_the_last() {
        let user = |text: &str| Message {
            role: Role::User,
            content: vec![ContentBlock::text(text)],
        };
        let answer = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text("ok")],
        };
        let mut conversation = Conversation::new("m");

        conversation.replay(&[user("one"), answer.clone(), user("two"), answer]);

        assert!(matches!(conversation.shown(0), Shown::Folded("one", _)));
        assert!(matches!(
            conversation.shown(1),
            Shown::Entry(Entry::Assistant(_))
        ));
        assert!(matches!(conversation.shown(2), Shown::Prompt("two", _)));
        assert!(matches!(conversation.shown(3), Shown::Entry(_)));
    }

    #[test]
    fn a_replayed_session_pairs_the_calls_with_their_results() {
        let user = |blocks| Message {
            role: Role::User,
            content: blocks,
        };
        let assistant = |blocks| Message {
            role: Role::Assistant,
            content: blocks,
        };
        let use_of = |id: &str| ContentBlock::ToolUse {
            id: id.into(),
            name: "Bash".into(),
            input: json!({"command": id}),
        };
        let mut conversation = Conversation::new("m");

        conversation.replay(&[
            user(vec![ContentBlock::text("go")]),
            assistant(vec![use_of("a"), use_of("b")]),
            user(vec![ContentBlock::ToolResult {
                tool_use_id: "a".into(),
                content: "ok".into(),
                is_error: false,
            }]),
        ]);

        assert_eq!(conversation.entries()[0], Entry::User("go".into()));
        assert_eq!(
            tool(&conversation, 1).state(),
            &ToolState::Done("ok".into())
        );
        assert_eq!(
            tool(&conversation, 2).state(),
            &ToolState::Cancelled,
            "no result in the journal"
        );
    }
}

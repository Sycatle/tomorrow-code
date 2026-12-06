//! The permission dialog: the questions the core asks, one at a time, and what the user chose.
//!
//! The dialog holds the queue and the state of the question in front: which choice is selected, or
//! the instruction being typed. It knows neither the keyboard nor the terminal. [`App`] feeds it
//! what the user does and turns the [`Decision`] it returns into the answer for the core. The
//! questions of the agents (`AskUserQuestion`) gather in one [`Form`] instead, which comes in
//! front in its turn of arrival, and waits announced while the user types.
//!
//! [`App`]: crate::App

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use tmrw_core::{Question, RuleScope, Topic};

use crate::inquiry::{Form, Input, Sent};

/// What the host does with the permissions of the session, outside the core's events.
pub trait PermissionControl: Send + Sync {
    /// Allows `rule` from now on, in `scope`: this session, or its settings file too.
    ///
    /// # Errors
    /// A sentence for the person: the rule is not one, or saving it failed.
    fn remember(&self, rule: &str, scope: RuleScope) -> Result<(), String>;

    /// Moves to the next permission mode, as Shift+Tab does.
    fn cycle_mode(&self) -> Cycle;

    /// The person accepted the auto mode on its screen: the host keeps the accord and goes to it.
    /// Returns the name of the mode in force.
    ///
    /// # Errors
    /// A sentence for the person: the accord could not be saved.
    fn accept_auto(&self) -> Result<String, String> {
        Ok(self.mode())
    }

    /// The fast tier is on or off from now on (`/fast`), which the auto mode depends on.
    fn set_fast(&self, _on: bool) {}

    /// The name of the permission mode in force: a tool call may change it (`EnterPlanMode`, an
    /// approved plan).
    fn mode(&self) -> String;

    /// Goes back to the mode `name` (what `/rewind` restores) and returns the name of the mode in
    /// force. A host that cannot switch keeps its mode.
    fn restore_mode(&self, _name: &str) -> String {
        self.mode()
    }

    /// Whether the file `path`, that the user mentioned with `@`, may travel with the prompt:
    /// not when a deny rule forbids reading it, nor when it is one of the protected files
    /// (`.env`, the settings...). It reads the disk and the rules, so it is asked on a blocking
    /// thread.
    fn may_attach(&self, path: &Path) -> bool;
}

/// Where Shift+Tab went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cycle {
    /// To the mode of this name.
    To(String),
    /// The auto mode was passed by, for `why`: to the mode of this name, the one after it.
    Skipped {
        mode: String,
        why: tmrw_core::AutoUnavailable,
    },
    /// The auto mode comes next and waits for the person's accord: the mode has not changed.
    Consent,
}

/// How long a question that comes up ignores the keys: a key meant for the input that the
/// question took the place of answers nothing.
pub const SETTLE: Duration = Duration::from_millis(500);

/// What the user can choose: the choices of each kind of question are its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Call(CallChoice),
    EnterPlan(EnterChoice),
    ExitPlan(PlanChoice),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallChoice {
    /// Run this call.
    Yes,
    /// Run this call and the ones the rule of the question covers.
    Always,
    /// Refuse, and tell the model what to do instead.
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnterChoice {
    /// Plan before coding.
    Enter,
    /// Start implementing now.
    Decline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanChoice {
    /// Approve the plan, and accept the edits from then on (`acceptEdits`).
    AcceptEdits,
    /// Approve the plan, and approve each edit (`default`).
    Manual,
    /// Keep planning, and tell the model what to change.
    KeepPlanning,
}

impl Choice {
    /// The choices of `topic`, in the order shown. `remembers`: the host can save a rule.
    fn of(topic: &Topic, remembers: bool) -> Vec<Self> {
        match topic {
            Topic::Call { rule, .. } => {
                let mut choices = vec![Self::Call(CallChoice::Yes)];
                if remembers && rule.is_some() {
                    choices.push(Self::Call(CallChoice::Always));
                }
                choices.push(Self::Call(CallChoice::No));
                choices
            }
            Topic::EnterPlan => vec![
                Self::EnterPlan(EnterChoice::Enter),
                Self::EnterPlan(EnterChoice::Decline),
            ],
            Topic::ExitPlan { .. } => vec![
                Self::ExitPlan(PlanChoice::AcceptEdits),
                Self::ExitPlan(PlanChoice::Manual),
                Self::ExitPlan(PlanChoice::KeepPlanning),
            ],
            // The form takes them.
            Topic::Inquiry(_) => Vec::new(),
        }
    }

    /// The no of `topic`, which Escape picks without a word; the form refuses an inquiry.
    fn refusal(topic: &Topic) -> Option<Self> {
        match topic {
            Topic::Call { .. } => Some(Self::Call(CallChoice::No)),
            Topic::EnterPlan => Some(Self::EnterPlan(EnterChoice::Decline)),
            Topic::ExitPlan { .. } => Some(Self::ExitPlan(PlanChoice::KeepPlanning)),
            Topic::Inquiry(_) => None,
        }
    }

    /// The choice opens what the user types for the model.
    fn says(self) -> bool {
        matches!(
            self,
            Self::Call(CallChoice::No) | Self::ExitPlan(PlanChoice::KeepPlanning)
        )
    }
}

/// What the user decided for one question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub id: String,
    pub choice: Choice,
    /// The rule of the question, or the one the user wrote in its place, for
    /// [`CallChoice::Always`].
    pub rule: Option<String>,
    /// Where the user keeps that rule.
    pub scope: RuleScope,
    /// What the user typed for the model, for a choice that says something.
    pub instruction: Option<String>,
}

#[derive(Debug)]
struct Pending {
    id: String,
    question: Question,
    /// The `ToolCall` that asks, as the core named it.
    call: Option<String>,
    /// Its turn of arrival.
    since: u64,
}

#[derive(Debug, Default)]
pub struct Dialog {
    /// Whether a rule can be saved: the host gave a [`PermissionControl`].
    remembers: bool,
    queue: VecDeque<Pending>,
    selected: usize,
    /// What the user types after choosing to say what to do instead.
    instruction: Option<String>,
    /// The questions of the agents, all in one form.
    form: Form,
    /// The turn of arrival of the first question of the form.
    form_since: u64,
    /// The form waits, announced, for the user to open it: it came while they typed.
    held: bool,
    /// The calls of the agents that came while the user typed: announced in the pile over the
    /// input, they open with the form.
    waiting: VecDeque<Pending>,
    /// How many questions came, to keep their order.
    arrivals: u64,
    /// When the question in front came up.
    shown: Option<Instant>,
    /// How far the plan in front is scrolled, in rows.
    scroll: usize,
    /// The allow rule of the question in front as the user edits it (Tab), before it is saved.
    draft: Option<String>,
    /// Where the allow rule of the question in front goes.
    scope: RuleScope,
}

impl Dialog {
    pub fn new(remembers: bool) -> Self {
        Self {
            remembers,
            ..Self::default()
        }
    }

    /// A question of the core, asked by the `ToolCall` `call` when the core named it. One of an
    /// agent that comes while the user `typing` waits, announced, until they open it
    /// ([`Dialog::open_announced`]).
    pub fn push(&mut self, id: String, question: Question, call: Option<String>, typing: bool) {
        let was_open = self.is_open();
        self.arrivals += 1;
        if let Topic::Inquiry(inquiry) = &question.topic {
            if self.form.is_empty() {
                self.form_since = self.arrivals;
                self.held = typing;
            }
            self.form.push(id, question.agent.clone(), inquiry);
        } else {
            let pending = Pending {
                id,
                question,
                call,
                since: self.arrivals,
            };
            match typing && !was_open && pending.question.agent.is_some() {
                true => self.waiting.push_back(pending),
                false => self.queue.push_back(pending),
            }
        }
        if !was_open && self.is_open() {
            self.shown = Some(Instant::now());
        }
    }

    pub fn is_open(&self) -> bool {
        self.form_in_front() || !self.queue.is_empty()
    }

    /// The form of the agents' questions, when it is in front.
    pub fn form(&self) -> Option<&Form> {
        self.form_in_front().then_some(&self.form)
    }

    /// The form of the agents' questions while it waits, announced, for the user to open it.
    pub fn announced(&self) -> Option<&Form> {
        (self.held && !self.form.is_empty()).then_some(&self.form)
    }

    /// The calls of the agents announced over the input, waiting for the user to open them.
    pub fn waiting(&self) -> impl Iterator<Item = &Question> {
        self.waiting.iter().map(|pending| &pending.question)
    }

    /// Whether questions wait, announced, for the user to open them.
    pub fn has_announced(&self) -> bool {
        self.announced().is_some() || !self.waiting.is_empty()
    }

    /// Opens what is announced: the user asked for it, so it takes the keys at once.
    pub fn open_announced(&mut self) {
        if self.has_announced() {
            self.held = false;
            self.queue.extend(self.waiting.drain(..));
            self.shown = None;
        }
    }

    /// The calls waiting, each as its agent and its tool, the one in front first: the tabs of a
    /// queue that more than one agent asks in.
    pub fn tabs(&self) -> Vec<(Option<&str>, &str)> {
        match self.question() {
            Some(_) => self
                .queue
                .iter()
                .map(|pending| {
                    (
                        pending.question.agent.as_deref(),
                        pending.question.tool.as_str(),
                    )
                })
                .collect(),
            None => Vec::new(),
        }
    }

    /// ←/→: the next or the previous call comes in front, the one in front goes back in line,
    /// what the user had started on it dropped.
    pub fn turn(&mut self, forward: bool) {
        if self.question().is_none() || self.queue.len() < 2 || self.typing() {
            return;
        }
        match forward {
            true => self.queue.rotate_left(1),
            false => self.queue.rotate_right(1),
        }
        self.selected = 0;
        self.scope = RuleScope::default();
        self.scroll = 0;
    }

    /// What the user does in the form in front; returns the answers it sends, if any.
    pub fn answer_form(&mut self, input: Input) -> Vec<Sent> {
        if !self.form_in_front() {
            return Vec::new();
        }
        let sent = self.form.apply(input);
        if !sent.is_empty() {
            self.shown = self.is_open().then(Instant::now);
        }
        sent
    }

    /// The agent that asks the question in front; `None` for the session itself.
    pub fn asker(&self) -> Option<&str> {
        match self.form() {
            Some(form) => form.asker(),
            None => self.question()?.agent.as_deref(),
        }
    }

    /// The form comes in front once opened, unless a question that came before it waits.
    fn form_in_front(&self) -> bool {
        !self.form.is_empty()
            && !self.held
            && self
                .queue
                .front()
                .is_none_or(|pending| self.form_since < pending.since)
    }

    /// Whether the question in front has been up for [`SETTLE`] by `now`: until then the keys go
    /// nowhere.
    pub fn settled(&self, now: Instant) -> bool {
        self.shown
            .is_none_or(|shown| now.saturating_duration_since(shown) >= SETTLE)
    }

    /// Takes the keys at once, as if the question had been up for long.
    #[cfg(test)]
    pub(crate) fn settle(&mut self) {
        self.shown = None;
    }

    /// The question in front, unless the form is.
    pub fn question(&self) -> Option<&Question> {
        match self.form_in_front() {
            true => None,
            false => self.queue.front().map(|pending| &pending.question),
        }
    }

    /// The place of the question in front among the ones waiting: `(1, 3)` is "1 of 3".
    pub fn position(&self) -> (usize, usize) {
        (usize::from(self.question().is_some()), self.queue.len())
    }

    /// What the user can choose for the question in front, in the order shown.
    pub fn choices(&self) -> Vec<Choice> {
        self.question()
            .map(|question| Choice::of(&question.topic, self.remembers))
            .unwrap_or_default()
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// What the user has typed so far, once they chose to say what to do instead.
    pub fn instruction(&self) -> Option<&str> {
        self.instruction.as_deref()
    }

    /// How far the plan in front is scrolled; the view bounds it.
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    pub fn scroll_up(&mut self, rows: usize) {
        self.scroll = self.scroll.saturating_sub(rows);
    }

    pub fn scroll_down(&mut self, rows: usize) {
        self.scroll = self.scroll.saturating_add(rows);
    }

    pub fn up(&mut self) {
        if !self.typing() {
            self.selected = self.selected.saturating_sub(1);
        }
    }

    pub fn down(&mut self) {
        if !self.typing() {
            self.selected = (self.selected + 1).min(self.choices().len().saturating_sub(1));
        }
    }

    /// The `number`th choice shown (from 1). A call or plan mode's start takes it at once; a plan
    /// only moves the selection to it, and Enter confirms, so that a stray key approves no plan.
    /// A number that names none does nothing.
    pub fn pick(&mut self, number: usize) -> Option<Decision> {
        if self.typing() || number == 0 || number > self.choices().len() {
            return None;
        }
        self.selected = number - 1;
        match self.question().map(|question| &question.topic) {
            Some(Topic::ExitPlan { .. }) => None,
            _ => self.confirm(),
        }
    }

    /// Takes the selected choice. A choice that says something opens what to say; the next
    /// confirmation sends it.
    pub fn confirm(&mut self) -> Option<Decision> {
        if let Some(draft) = &self.draft {
            // An empty rule is no rule: the editor stays open.
            if draft.trim().is_empty() {
                return None;
            }
            return self.resolve(Choice::Call(CallChoice::Always), None);
        }
        let choice = *self.choices().get(self.selected)?;
        match (choice.says(), self.instruction.take()) {
            (true, None) => {
                self.instruction = Some(String::new());
                None
            }
            (_, instruction) => self.resolve(choice, instruction),
        }
    }

    /// Escape: no, without a word; an inquiry is left unanswered. While the rule is edited, it
    /// only goes back to the choices.
    pub fn refuse(&mut self) -> Option<Decision> {
        if self.draft.take().is_some() {
            return None;
        }
        let choice = Choice::refusal(&self.question()?.topic)?;
        self.resolve(choice, None)
    }

    pub fn insert(&mut self, text: &str) {
        if let Some(typed) = self.draft.as_mut().or(self.instruction.as_mut()) {
            typed.extend(text.chars().filter(|ch| !ch.is_control()));
        }
    }

    pub fn backspace(&mut self) {
        if let Some(typed) = self.draft.as_mut().or(self.instruction.as_mut()) {
            typed.pop();
        }
    }

    /// Whether the keys go to a text: what to do instead, or the rule.
    pub fn typing(&self) -> bool {
        self.instruction.is_some() || self.draft.is_some()
    }

    /// Tab: on the choice that allows from now on, opens its rule to edit; while it is edited,
    /// moves to the next place to keep it. Elsewhere it does nothing.
    pub fn amend(&mut self) {
        if self.draft.is_some() {
            self.scope = self.scope.next();
            return;
        }
        if self.instruction.is_none()
            && self.choices().get(self.selected) == Some(&Choice::Call(CallChoice::Always))
        {
            self.draft = self.offered().map(str::to_owned);
        }
    }

    /// The rule being edited, once Tab opened it.
    pub fn draft(&self) -> Option<&str> {
        self.draft.as_deref()
    }

    /// The allow rule of the question in front: as the user edits it, else as offered.
    pub fn rule(&self) -> Option<&str> {
        self.draft.as_deref().or_else(|| self.offered())
    }

    /// Where the allow rule of the question in front goes.
    pub fn scope(&self) -> RuleScope {
        self.scope
    }

    fn offered(&self) -> Option<&str> {
        match &self.question()?.topic {
            Topic::Call { rule, .. } => rule.as_deref(),
            _ => None,
        }
    }

    /// The id of the question in front, the form's aside.
    pub fn id(&self) -> Option<&str> {
        match self.form_in_front() {
            true => None,
            false => self.queue.front().map(|pending| pending.id.as_str()),
        }
    }

    /// The `ToolCall` that asks the question in front, when the core named it.
    pub fn call(&self) -> Option<&str> {
        match self.form_in_front() {
            true => None,
            false => self.queue.front()?.call.as_deref(),
        }
    }

    /// The question in front, `id`, was answered outside the choices (its edit rewritten): it
    /// goes. Returns whether it was there.
    pub fn answered(&mut self, id: &str) -> bool {
        if self.queue.front().is_none_or(|pending| pending.id != id) {
            return false;
        }
        self.next();
        true
    }

    /// The question in front goes, with what the user had started on it; the next one comes up.
    fn next(&mut self) -> Option<Pending> {
        let pending = self.queue.pop_front()?;
        self.selected = 0;
        self.instruction = None;
        self.draft = None;
        self.scope = RuleScope::default();
        self.scroll = 0;
        self.shown = self.is_open().then(Instant::now);
        Some(pending)
    }

    /// The turn is over: its own questions go, those of the agents stay, since an agent in the
    /// background still waits for its answer.
    pub fn end_turn(&mut self) {
        let kept = self
            .queue
            .front()
            .is_some_and(|pending| pending.question.agent.is_some());
        self.queue
            .retain(|pending| pending.question.agent.is_some());
        if !kept {
            self.selected = 0;
            self.instruction = None;
            self.draft = None;
            self.scope = RuleScope::default();
            self.scroll = 0;
            self.shown = self.is_open().then(Instant::now);
        }
        if self.form.askers().iter().any(|(agent, _)| agent.is_none()) {
            self.form.clear();
            self.held = false;
        }
    }

    /// The question `id` needs no answer any more: it leaves, and the next one comes to the front.
    pub fn withdraw(&mut self, id: &str) {
        let front = self.queue.front().is_some_and(|pending| pending.id == id);
        self.queue.retain(|pending| pending.id != id);
        self.waiting.retain(|pending| pending.id != id);
        if front {
            self.selected = 0;
            self.instruction = None;
            self.draft = None;
            self.scope = RuleScope::default();
            self.scroll = 0;
            self.shown = self.is_open().then(Instant::now);
        }
    }

    /// Drops every question: the session is over.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.selected = 0;
        self.instruction = None;
        self.draft = None;
        self.scope = RuleScope::default();
        self.scroll = 0;
        self.shown = None;
        self.form.clear();
        self.held = false;
        self.waiting.clear();
    }

    fn resolve(&mut self, choice: Choice, instruction: Option<String>) -> Option<Decision> {
        let draft = self.draft.take().map(|draft| draft.trim().to_owned());
        let scope = std::mem::take(&mut self.scope);
        let Pending { id, question, .. } = self.next()?;
        let rule = match question.topic {
            Topic::Call { rule, .. } => draft.or(rule),
            _ => None,
        };
        Some(Decision {
            id,
            choice,
            rule,
            scope,
            instruction: instruction.filter(|text| !text.trim().is_empty()),
        })
    }
}

#[cfg(test)]
mod tests {
    use tmrw_core::InquiryQuestion;

    use super::*;

    fn question(tool: &str, rule: Option<&str>) -> Question {
        Question {
            tool: tool.into(),
            agent: None,
            topic: tmrw_core::Topic::Call {
                summary: "ls".into(),
                reason: "needs approval".into(),
                rule: rule.map(str::to_owned),
                caution: None,
            },
        }
    }

    fn dialog(remembers: bool) -> Dialog {
        let mut dialog = Dialog::new(remembers);
        dialog.push(
            "a".into(),
            question("Bash", Some("Bash(ls:*)")),
            None,
            false,
        );
        dialog
    }

    #[test]
    fn yes_resolves_the_question_in_front_and_the_next_one_comes_up() {
        let mut dialog = dialog(true);
        dialog.push("b".into(), question("Edit", None), None, false);
        assert_eq!(dialog.position(), (1, 2));

        let decision = dialog.confirm().unwrap();

        assert_eq!(decision.id, "a");
        assert_eq!(decision.choice, Choice::Call(CallChoice::Yes));
        assert_eq!(dialog.position(), (1, 1));
        assert_eq!(dialog.question().unwrap().tool, "Edit");
        assert_eq!(dialog.selected(), 0, "the next question starts on yes");
    }

    #[test]
    fn the_rule_is_offered_only_with_a_rule_and_a_host_that_saves_it() {
        assert_eq!(
            dialog(true).choices(),
            [
                Choice::Call(CallChoice::Yes),
                Choice::Call(CallChoice::Always),
                Choice::Call(CallChoice::No)
            ]
        );
        assert_eq!(
            dialog(false).choices(),
            [Choice::Call(CallChoice::Yes), Choice::Call(CallChoice::No)]
        );
        let mut no_rule = Dialog::new(true);
        no_rule.push("a".into(), question("Bash", None), None, false);
        assert_eq!(
            no_rule.choices(),
            [Choice::Call(CallChoice::Yes), Choice::Call(CallChoice::No)]
        );
    }

    #[test]
    fn always_carries_the_rule() {
        let mut dialog = dialog(true);
        dialog.down();

        let decision = dialog.confirm().unwrap();

        assert_eq!(decision.choice, Choice::Call(CallChoice::Always));
        assert_eq!(decision.rule.as_deref(), Some("Bash(ls:*)"));
    }

    #[test]
    fn tab_edits_the_rule_and_where_it_goes_before_it_is_saved() {
        let mut dialog = dialog(true);
        // Tab on yes does nothing: only the choice that allows from now on has a rule.
        dialog.amend();
        assert_eq!(dialog.draft(), None);
        dialog.down();
        dialog.amend();
        assert_eq!(dialog.draft(), Some("Bash(ls:*)"));
        assert!(dialog.typing());
        for _ in 0..":*)".len() {
            dialog.backspace();
        }
        dialog.insert(" -la)");
        // A digit is part of the rule, not a choice.
        assert_eq!(dialog.pick(1), None);
        dialog.amend();
        assert_eq!(dialog.scope(), RuleScope::UserSettings);
        assert_eq!(dialog.rule(), Some("Bash(ls -la)"));

        let decision = dialog.confirm().unwrap();

        assert_eq!(decision.choice, Choice::Call(CallChoice::Always));
        assert_eq!(decision.rule.as_deref(), Some("Bash(ls -la)"));
        assert_eq!(decision.scope, RuleScope::UserSettings);
    }

    #[test]
    fn escape_leaves_the_rule_editor_and_an_empty_rule_is_not_saved() {
        let mut dialog = dialog(true);
        dialog.down();
        dialog.amend();
        dialog.amend();
        assert_eq!(dialog.refuse(), None, "Esc only closes the editor");
        assert!(dialog.is_open());
        assert_eq!(dialog.draft(), None);
        assert_eq!(dialog.rule(), Some("Bash(ls:*)"));

        dialog.amend();
        for _ in 0.."Bash(ls:*)".len() {
            dialog.backspace();
        }
        assert_eq!(dialog.confirm(), None);
        assert!(dialog.is_open());
        dialog.refuse();
        let decision = dialog.confirm().unwrap();
        assert_eq!(decision.rule.as_deref(), Some("Bash(ls:*)"));
        assert_eq!(
            decision.scope,
            RuleScope::UserSettings,
            "the scope chosen stays"
        );
    }

    #[test]
    fn no_opens_the_instruction_and_the_next_confirmation_sends_it() {
        let mut dialog = dialog(true);
        dialog.down();
        dialog.down();
        dialog.down();
        assert_eq!(
            dialog.selected(),
            2,
            "the selection stops at the last choice"
        );

        assert_eq!(dialog.confirm(), None);
        assert_eq!(dialog.instruction(), Some(""));
        dialog.insert("use ");
        dialog.insert("git show\n");
        dialog.backspace();
        dialog.backspace();
        dialog.insert("w");
        let decision = dialog.confirm().unwrap();

        assert_eq!(decision.choice, Choice::Call(CallChoice::No));
        assert_eq!(decision.instruction.as_deref(), Some("use git shw"));
        assert!(!dialog.is_open());
    }

    #[test]
    fn an_empty_instruction_is_a_plain_refusal() {
        let mut dialog = dialog(false);
        dialog.down();
        dialog.confirm();

        let decision = dialog.confirm().unwrap();

        assert_eq!(decision.choice, Choice::Call(CallChoice::No));
        assert_eq!(decision.instruction, None);
    }

    #[test]
    fn escape_refuses_at_any_point_even_with_an_instruction_started() {
        let mut dialog = dialog(true);
        dialog.pick(3);
        dialog.insert("half");

        let decision = dialog.refuse().unwrap();

        assert_eq!(decision.choice, Choice::Call(CallChoice::No));
        assert_eq!(decision.instruction, None);
        assert_eq!(dialog.refuse(), None, "nothing is left to refuse");
    }

    #[test]
    fn a_number_picks_a_choice_shown_and_ignores_the_others() {
        let mut dialog = dialog(false);
        assert_eq!(dialog.pick(0), None);
        assert_eq!(dialog.pick(3), None, "two choices are shown");
        assert!(dialog.is_open());

        assert_eq!(
            dialog.pick(1).unwrap().choice,
            Choice::Call(CallChoice::Yes)
        );
    }

    #[test]
    fn typing_goes_nowhere_until_the_instruction_is_open() {
        let mut dialog = dialog(true);
        dialog.insert("x");
        assert_eq!(dialog.instruction(), None);
        dialog.up();
        assert_eq!(dialog.selected(), 0);
    }

    fn plan_question(topic: Topic) -> Question {
        Question {
            tool: "ExitPlanMode".into(),
            agent: None,
            topic,
        }
    }

    fn plan_dialog() -> Dialog {
        let mut dialog = Dialog::new(true);
        let plan = Topic::ExitPlan {
            plan: Some("# Plan".into()),
            file: None,
        };
        for _ in 0..3 {
            dialog.push("p".into(), plan_question(plan.clone()), None, false);
        }
        dialog
    }

    #[test]
    fn a_plan_is_approved_with_edits_accepted_or_one_by_one_or_kept_with_what_to_change() {
        let mut dialog = plan_dialog();
        assert_eq!(
            dialog.choices(),
            [
                Choice::ExitPlan(PlanChoice::AcceptEdits),
                Choice::ExitPlan(PlanChoice::Manual),
                Choice::ExitPlan(PlanChoice::KeepPlanning)
            ]
        );

        let first = dialog.confirm().unwrap();
        assert_eq!(first.choice, Choice::ExitPlan(PlanChoice::AcceptEdits));
        dialog.down();
        assert_eq!(
            dialog.confirm().unwrap().choice,
            Choice::ExitPlan(PlanChoice::Manual)
        );
        dialog.down();
        dialog.down();
        assert_eq!(dialog.confirm(), None, "keeping on opens what to change");
        dialog.insert("add tests");
        let kept = dialog.confirm().unwrap();
        assert_eq!(kept.choice, Choice::ExitPlan(PlanChoice::KeepPlanning));
        assert_eq!(kept.instruction.as_deref(), Some("add tests"));
    }

    #[test]
    fn a_number_only_moves_to_a_choice_of_a_plan_and_enter_confirms() {
        let mut dialog = plan_dialog();

        assert_eq!(dialog.pick(2), None, "a stray digit approves nothing");
        assert_eq!(dialog.selected(), 1);
        assert_eq!(
            dialog.confirm().unwrap().choice,
            Choice::ExitPlan(PlanChoice::Manual)
        );
    }

    #[test]
    fn escape_keeps_planning_without_a_word() {
        let mut dialog = plan_dialog();
        let refused = dialog.refuse().unwrap();
        assert_eq!(refused.choice, Choice::ExitPlan(PlanChoice::KeepPlanning));
        assert_eq!(refused.instruction, None);
    }

    #[test]
    fn declining_plan_mode_starts_now_with_nothing_to_say() {
        let mut dialog = Dialog::new(true);
        dialog.push("e".into(), plan_question(Topic::EnterPlan), None, false);
        assert_eq!(
            dialog.choices(),
            [
                Choice::EnterPlan(EnterChoice::Enter),
                Choice::EnterPlan(EnterChoice::Decline)
            ]
        );

        let decision = dialog.pick(2).unwrap();

        assert_eq!(decision.choice, Choice::EnterPlan(EnterChoice::Decline));
        assert_eq!(decision.instruction, None);
    }

    #[test]
    fn a_question_that_comes_up_takes_no_key_for_half_a_second() {
        let mut dialog = plan_dialog();
        let now = Instant::now();
        assert!(!dialog.settled(now));
        assert!(dialog.settled(now + SETTLE));

        dialog.settle();
        dialog.confirm();
        assert!(
            !dialog.settled(Instant::now()),
            "the next question settles anew"
        );
    }

    fn inquiry() -> Question {
        let option = |label: &str| tmrw_core::InquiryOption {
            label: label.into(),
            description: "-".into(),
            preview: None,
        };
        Question {
            tool: "AskUserQuestion".into(),
            agent: None,
            topic: Topic::Inquiry(
                tmrw_core::Inquiry::new(vec![
                    InquiryQuestion {
                        question: "Which library?".into(),
                        header: "Library".into(),
                        options: vec![option("chrono"), option("time")],
                        multi_select: false,
                    },
                    InquiryQuestion {
                        question: "Which targets?".into(),
                        header: "Targets".into(),
                        options: vec![option("Linux"), option("macOS"), option("Windows")],
                        multi_select: true,
                    },
                    InquiryQuestion {
                        question: "Anything else?".into(),
                        header: "Notes".into(),
                        options: vec![option("No"), option("Yes")],
                        multi_select: false,
                    },
                ])
                .unwrap(),
            ),
        }
    }

    #[test]
    fn the_form_comes_in_its_turn_of_arrival() {
        let mut dialog = Dialog::new(true);
        dialog.push("a".into(), question("Bash", None), None, false);
        dialog.push("q".into(), inquiry(), None, false);
        assert!(dialog.form().is_none(), "the call came first");
        assert_eq!(dialog.question().unwrap().tool, "Bash");
        dialog.confirm();
        assert!(dialog.form().is_some());
        assert_eq!(dialog.question(), None);

        dialog.push("b".into(), question("Edit", None), None, false);
        assert!(
            dialog.form().is_some(),
            "a call after the form waits for it"
        );
        let sent = dialog.answer_form(Input::Refuse);
        assert_eq!(sent.len(), 1);
        assert_eq!(dialog.question().unwrap().tool, "Edit");
        assert!(
            !dialog.settled(Instant::now()),
            "the next question settles anew"
        );
    }

    #[test]
    fn a_form_that_comes_while_the_user_types_waits_announced() {
        let mut dialog = Dialog::new(true);
        dialog.push("q".into(), inquiry(), None, true);
        assert!(!dialog.is_open());
        assert!(dialog.announced().is_some());
        assert!(dialog.answer_form(Input::Refuse).is_empty());

        dialog.open_announced();
        assert!(dialog.is_open() && dialog.form().is_some());
        assert!(dialog.settled(Instant::now()), "the user asked for it");
        assert!(dialog.announced().is_none());
    }

    #[test]
    fn clearing_drops_every_waiting_question() {
        let mut dialog = dialog(true);
        dialog.push("b".into(), question("Edit", None), None, false);
        dialog.down();

        dialog.clear();

        assert!(!dialog.is_open());
        assert_eq!(dialog.position(), (0, 0));
        assert_eq!(dialog.selected(), 0);
    }
}

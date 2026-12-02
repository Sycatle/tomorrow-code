//! The permission dialog: the questions the core asks, one at a time, and what the user chose.
//!
//! The dialog holds the queue and the state of the question in front: which choice is selected, or
//! the instruction being typed. It knows neither the keyboard nor the terminal. [`App`] feeds it
//! what the user does and turns the [`Decision`] it returns into the answer for the core.
//!
//! [`App`]: crate::App

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use tmrw_core::{InquiryQuestion, Question, Reply, RuleScope, Topic};

/// What the host does with the permissions of the session, outside the core's events.
pub trait PermissionControl: Send + Sync {
    /// Allows `rule` from now on, in `scope`: this session, or its settings file too.
    ///
    /// # Errors
    /// A sentence for the person: the rule is not one, or saving it failed.
    fn remember(&self, rule: &str, scope: RuleScope) -> Result<(), String>;

    /// Moves to the next permission mode and returns its name.
    fn cycle_mode(&self) -> String;

    /// The name of the permission mode in force: a tool call may change it (`EnterPlanMode`, an
    /// approved plan).
    fn mode(&self) -> String;

    /// Whether the file `path`, that the user mentioned with `@`, may travel with the prompt:
    /// not when a deny rule forbids reading it, nor when it is one of the protected files
    /// (`.env`, the settings...). It reads the disk and the rules, so it is asked on a blocking
    /// thread.
    fn may_attach(&self, path: &Path) -> bool;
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
    Inquiry(InquiryChoice),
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

/// The choices of a question of an inquiry, the one shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InquiryChoice {
    /// The option at this place: picked, or checked or unchecked when several may be.
    Pick(usize),
    /// Write an answer of one's own.
    Other,
    /// Send the options checked, when several may be.
    Done,
    /// Escape: the questions go unanswered. It is not shown.
    Dismiss,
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
            // The choices of the question shown come from the dialog, which knows which it is.
            Topic::Inquiry(_) => Vec::new(),
        }
    }

    /// The choices of `question`, the one of an inquiry shown.
    fn of_inquiry(question: &InquiryQuestion) -> Vec<Self> {
        let mut choices = (0..question.options.len())
            .map(|at| Self::Inquiry(InquiryChoice::Pick(at)))
            .collect::<Vec<_>>();
        choices.push(Self::Inquiry(InquiryChoice::Other));
        if question.multi_select {
            choices.push(Self::Inquiry(InquiryChoice::Done));
        }
        choices
    }

    /// The no of `topic`, which Escape picks without a word.
    fn refusal(topic: &Topic) -> Self {
        match topic {
            Topic::Call { .. } => Self::Call(CallChoice::No),
            Topic::EnterPlan => Self::EnterPlan(EnterChoice::Decline),
            Topic::ExitPlan { .. } => Self::ExitPlan(PlanChoice::KeepPlanning),
            Topic::Inquiry(_) => Self::Inquiry(InquiryChoice::Dismiss),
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
    /// The answers to an inquiry, by the text of each question answered; empty otherwise.
    pub replies: BTreeMap<String, Reply>,
}

/// How far the user is in the questions of an inquiry.
#[derive(Debug, Default)]
struct Answering {
    /// The question shown.
    index: usize,
    /// The options checked of that question, when several may be.
    checked: BTreeSet<usize>,
    replies: BTreeMap<String, Reply>,
}

#[derive(Debug)]
struct Pending {
    id: String,
    question: Question,
}

#[derive(Debug, Default)]
pub struct Dialog {
    /// Whether a rule can be saved: the host gave a [`PermissionControl`].
    remembers: bool,
    queue: VecDeque<Pending>,
    selected: usize,
    /// What the user types after choosing to say what to do instead, or their own answer to the
    /// question of an inquiry.
    instruction: Option<String>,
    answering: Answering,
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

    pub fn push(&mut self, id: String, question: Question) {
        if self.queue.is_empty() {
            self.shown = Some(Instant::now());
        }
        self.queue.push_back(Pending { id, question });
    }

    pub fn is_open(&self) -> bool {
        !self.queue.is_empty()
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

    /// The question in front.
    pub fn question(&self) -> Option<&Question> {
        self.queue.front().map(|pending| &pending.question)
    }

    /// The place of the question in front among the ones waiting: `(1, 3)` is "1 of 3".
    pub fn position(&self) -> (usize, usize) {
        (usize::from(self.is_open()), self.queue.len())
    }

    /// The question of the inquiry in front that is shown, its place and the count; `None`
    /// when the question in front is not an inquiry.
    pub fn inquiry(&self) -> Option<(&InquiryQuestion, usize, usize)> {
        let Topic::Inquiry(inquiry) = &self.question()?.topic else {
            return None;
        };
        let questions = inquiry.questions();
        let index = self.answering.index;
        Some((questions.get(index)?, index + 1, questions.len()))
    }

    /// Whether option `at` of the question shown is checked.
    pub fn is_checked(&self, at: usize) -> bool {
        self.answering.checked.contains(&at)
    }

    /// What the user can choose for the question in front, in the order shown.
    pub fn choices(&self) -> Vec<Choice> {
        if let Some((question, _, _)) = self.inquiry() {
            return Choice::of_inquiry(question);
        }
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
        if let Choice::Inquiry(choice) = choice {
            return self.answer(choice);
        }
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
        let choice = Choice::refusal(&self.question()?.topic);
        // The answers given so far go with the refusal.
        self.answering = Answering::default();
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

    /// Drops every question: the turn they belong to is over.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.selected = 0;
        self.instruction = None;
        self.draft = None;
        self.scope = RuleScope::default();
        self.scroll = 0;
        self.shown = None;
        self.answering = Answering::default();
    }

    /// `choice` on the question of an inquiry shown: a single option answers it; with several
    /// allowed, an option is checked or unchecked and `Done` answers with the ones checked; `Other`
    /// opens the text, and confirming the text answers with it. The last answer decides.
    fn answer(&mut self, choice: InquiryChoice) -> Option<Decision> {
        let (question, _, _) = self.inquiry()?;
        let text = question.question.clone();
        let multi_select = question.multi_select;
        let labels = question
            .options
            .iter()
            .map(|option| option.label.clone())
            .collect::<Vec<_>>();
        let reply = match choice {
            InquiryChoice::Pick(at) if multi_select => {
                if !self.answering.checked.remove(&at) {
                    self.answering.checked.insert(at);
                }
                return None;
            }
            InquiryChoice::Pick(at) => Some(Reply::Picked(vec![labels[at].clone()])),
            InquiryChoice::Done => {
                let picked = self
                    .answering
                    .checked
                    .iter()
                    .map(|&at| labels[at].clone())
                    .collect::<Vec<_>>();
                // Nothing checked: the question stays, it is not skipped.
                if picked.is_empty() {
                    return None;
                }
                Some(Reply::Picked(picked))
            }
            InquiryChoice::Other => match self.instruction.take() {
                None => {
                    self.instruction = Some(String::new());
                    return None;
                }
                Some(written) => {
                    let written = written.trim().to_owned();
                    (!written.is_empty()).then_some(Reply::Wrote(written))
                }
            },
            // Not shown: Escape refuses without the dialog.
            InquiryChoice::Dismiss => return self.refuse(),
        };
        if let Some(reply) = reply {
            self.answering.replies.insert(text, reply);
        }
        self.answering.index += 1;
        self.answering.checked.clear();
        self.selected = 0;
        self.instruction = None;
        if self.inquiry().is_some() {
            return None;
        }
        self.resolve(Choice::Inquiry(choice), None)
    }

    fn resolve(&mut self, choice: Choice, instruction: Option<String>) -> Option<Decision> {
        let draft = self.draft.take().map(|draft| draft.trim().to_owned());
        let scope = std::mem::take(&mut self.scope);
        let Pending { id, question } = self.queue.pop_front()?;
        self.selected = 0;
        self.instruction = None;
        self.scroll = 0;
        self.shown = (!self.queue.is_empty()).then(Instant::now);
        let replies = std::mem::take(&mut self.answering).replies;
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
            replies,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(tool: &str, rule: Option<&str>) -> Question {
        Question {
            tool: tool.into(),
            agent: None,
            topic: tmrw_core::Topic::Call {
                summary: "ls".into(),
                reason: "needs approval".into(),
                rule: rule.map(str::to_owned),
            },
        }
    }

    fn dialog(remembers: bool) -> Dialog {
        let mut dialog = Dialog::new(remembers);
        dialog.push("a".into(), question("Bash", Some("Bash(ls:*)")));
        dialog
    }

    #[test]
    fn yes_resolves_the_question_in_front_and_the_next_one_comes_up() {
        let mut dialog = dialog(true);
        dialog.push("b".into(), question("Edit", None));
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
        no_rule.push("a".into(), question("Bash", None));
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
            dialog.push("p".into(), plan_question(plan.clone()));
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
        dialog.push("e".into(), plan_question(Topic::EnterPlan));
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
    fn an_inquiry_is_answered_question_by_question_with_picks_checks_and_text() {
        let mut dialog = Dialog::new(true);
        dialog.push("q".into(), inquiry());
        let pick = |at| Choice::Inquiry(InquiryChoice::Pick(at));
        assert_eq!(
            dialog.choices(),
            [pick(0), pick(1), Choice::Inquiry(InquiryChoice::Other)]
        );
        assert_eq!(dialog.pick(2), None, "one answer of three");
        assert_eq!(dialog.inquiry().unwrap().1, 2);

        assert_eq!(
            dialog.choices(),
            [
                pick(0),
                pick(1),
                pick(2),
                Choice::Inquiry(InquiryChoice::Other),
                Choice::Inquiry(InquiryChoice::Done)
            ]
        );
        dialog.pick(3);
        dialog.pick(1);
        dialog.pick(3);
        dialog.pick(2);
        assert!(dialog.is_checked(1) && !dialog.is_checked(2));
        assert_eq!(dialog.pick(5), None);

        dialog.pick(3);
        assert_eq!(dialog.instruction(), Some(""));
        dialog.insert("keep the API stable");
        let decision = dialog.confirm().unwrap();

        assert_eq!(decision.choice, Choice::Inquiry(InquiryChoice::Other));
        let replies = decision.replies;
        assert_eq!(
            replies["Which library?"],
            Reply::Picked(vec!["time".into()])
        );
        assert_eq!(
            replies["Which targets?"],
            Reply::Picked(vec!["Linux".into(), "macOS".into()])
        );
        assert_eq!(
            replies["Anything else?"],
            Reply::Wrote("keep the API stable".into())
        );
        assert!(!dialog.is_open());
    }

    #[test]
    fn escape_leaves_an_inquiry_unanswered() {
        let mut dialog = Dialog::new(true);
        dialog.push("q".into(), inquiry());
        assert!(
            !dialog.settled(Instant::now()),
            "questions with choices wait too"
        );
        dialog.pick(1);
        let decision = dialog.refuse().unwrap();
        assert_eq!(decision.choice, Choice::Inquiry(InquiryChoice::Dismiss));
        assert!(decision.replies.is_empty());
        assert_eq!(dialog.inquiry(), None);
    }

    #[test]
    fn clearing_drops_every_waiting_question() {
        let mut dialog = dialog(true);
        dialog.push("b".into(), question("Edit", None));
        dialog.down();

        dialog.clear();

        assert!(!dialog.is_open());
        assert_eq!(dialog.position(), (0, 0));
        assert_eq!(dialog.selected(), 0);
    }
}

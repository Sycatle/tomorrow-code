//! The permission dialog: the questions the core asks, one at a time, and what the user chose.
//!
//! The dialog holds the queue and the state of the question in front: which choice is selected, or
//! the instruction being typed. It knows neither the keyboard nor the terminal. [`App`] feeds it
//! what the user does and turns the [`Decision`] it returns into the answer for the core.
//!
//! [`App`]: crate::App

use std::collections::VecDeque;
use std::path::Path;

use tmrw_core::Question;

/// What the host does with the permissions of the session, outside the core's events.
pub trait PermissionControl: Send + Sync {
    /// Allows `rule` for good: from now on in this session, and in the settings of the project.
    ///
    /// # Errors
    /// What went wrong when saving it; the rule applies to the session all the same.
    fn remember(&self, rule: &str) -> Result<(), String>;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Run this call.
    Yes,
    /// Run this call and the ones the rule of the question covers.
    Always,
    /// Refuse, and tell the model what to do instead.
    No,
}

/// What the user decided for one question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub id: String,
    pub choice: Choice,
    /// The rule of the question, for [`Choice::Always`].
    pub rule: Option<String>,
    /// What to do instead, for [`Choice::No`].
    pub instruction: Option<String>,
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
    /// What the user types after choosing to say what to do instead.
    instruction: Option<String>,
}

impl Dialog {
    pub fn new(remembers: bool) -> Self {
        Self {
            remembers,
            ..Self::default()
        }
    }

    pub fn push(&mut self, id: String, question: Question) {
        self.queue.push_back(Pending { id, question });
    }

    pub fn is_open(&self) -> bool {
        !self.queue.is_empty()
    }

    /// The question in front.
    pub fn question(&self) -> Option<&Question> {
        self.queue.front().map(|pending| &pending.question)
    }

    /// The place of the question in front among the ones waiting: `(1, 3)` is "1 of 3".
    pub fn position(&self) -> (usize, usize) {
        (usize::from(self.is_open()), self.queue.len())
    }

    /// What the user can choose for the question in front, in the order shown.
    pub fn choices(&self) -> Vec<Choice> {
        let offers_rule = self.remembers && self.question().is_some_and(|q| q.rule.is_some());
        let mut choices = vec![Choice::Yes];
        if offers_rule {
            choices.push(Choice::Always);
        }
        choices.push(Choice::No);
        choices
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// What the user has typed so far, once they chose to say what to do instead.
    pub fn instruction(&self) -> Option<&str> {
        self.instruction.as_deref()
    }

    pub fn up(&mut self) {
        if self.instruction.is_none() {
            self.selected = self.selected.saturating_sub(1);
        }
    }

    pub fn down(&mut self) {
        if self.instruction.is_none() {
            self.selected = (self.selected + 1).min(self.choices().len() - 1);
        }
    }

    /// Chooses the `number`th choice shown (from 1) and confirms it. A number that names none
    /// does nothing.
    pub fn pick(&mut self, number: usize) -> Option<Decision> {
        if self.instruction.is_some() || number == 0 || number > self.choices().len() {
            return None;
        }
        self.selected = number - 1;
        self.confirm()
    }

    /// Takes the selected choice. Choosing to say what to do instead opens the instruction; the
    /// next confirmation sends it.
    pub fn confirm(&mut self) -> Option<Decision> {
        let choice = *self.choices().get(self.selected)?;
        match (choice, self.instruction.take()) {
            (Choice::No, None) => {
                self.instruction = Some(String::new());
                None
            }
            (Choice::No, Some(text)) => self.resolve(Choice::No, Some(text)),
            (choice, _) => self.resolve(choice, None),
        }
    }

    /// Escape: no, without an instruction.
    pub fn refuse(&mut self) -> Option<Decision> {
        self.resolve(Choice::No, None)
    }

    pub fn insert(&mut self, text: &str) {
        if let Some(instruction) = &mut self.instruction {
            instruction.extend(text.chars().filter(|ch| !ch.is_control()));
        }
    }

    pub fn backspace(&mut self) {
        if let Some(instruction) = &mut self.instruction {
            instruction.pop();
        }
    }

    /// Drops every question: the turn they belong to is over.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.selected = 0;
        self.instruction = None;
    }

    fn resolve(&mut self, choice: Choice, instruction: Option<String>) -> Option<Decision> {
        let Pending { id, question } = self.queue.pop_front()?;
        self.selected = 0;
        self.instruction = None;
        Some(Decision {
            id,
            choice,
            rule: question.rule,
            instruction: instruction.filter(|text| !text.trim().is_empty()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(tool: &str, rule: Option<&str>) -> Question {
        Question {
            tool: tool.into(),
            summary: "ls".into(),
            reason: "needs approval".into(),
            rule: rule.map(str::to_owned),
            agent: None,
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
        assert_eq!(decision.choice, Choice::Yes);
        assert_eq!(dialog.position(), (1, 1));
        assert_eq!(dialog.question().unwrap().tool, "Edit");
        assert_eq!(dialog.selected(), 0, "the next question starts on yes");
    }

    #[test]
    fn the_rule_is_offered_only_with_a_rule_and_a_host_that_saves_it() {
        assert_eq!(
            dialog(true).choices(),
            [Choice::Yes, Choice::Always, Choice::No]
        );
        assert_eq!(dialog(false).choices(), [Choice::Yes, Choice::No]);
        let mut no_rule = Dialog::new(true);
        no_rule.push("a".into(), question("Bash", None));
        assert_eq!(no_rule.choices(), [Choice::Yes, Choice::No]);
    }

    #[test]
    fn always_carries_the_rule() {
        let mut dialog = dialog(true);
        dialog.down();

        let decision = dialog.confirm().unwrap();

        assert_eq!(decision.choice, Choice::Always);
        assert_eq!(decision.rule.as_deref(), Some("Bash(ls:*)"));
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

        assert_eq!(decision.choice, Choice::No);
        assert_eq!(decision.instruction.as_deref(), Some("use git shw"));
        assert!(!dialog.is_open());
    }

    #[test]
    fn an_empty_instruction_is_a_plain_refusal() {
        let mut dialog = dialog(false);
        dialog.down();
        dialog.confirm();

        let decision = dialog.confirm().unwrap();

        assert_eq!(decision.choice, Choice::No);
        assert_eq!(decision.instruction, None);
    }

    #[test]
    fn escape_refuses_at_any_point_even_with_an_instruction_started() {
        let mut dialog = dialog(true);
        dialog.pick(3);
        dialog.insert("half");

        let decision = dialog.refuse().unwrap();

        assert_eq!(decision.choice, Choice::No);
        assert_eq!(decision.instruction, None);
        assert_eq!(dialog.refuse(), None, "nothing is left to refuse");
    }

    #[test]
    fn a_number_picks_a_choice_shown_and_ignores_the_others() {
        let mut dialog = dialog(false);
        assert_eq!(dialog.pick(0), None);
        assert_eq!(dialog.pick(3), None, "two choices are shown");
        assert!(dialog.is_open());

        assert_eq!(dialog.pick(1).unwrap().choice, Choice::Yes);
    }

    #[test]
    fn typing_goes_nowhere_until_the_instruction_is_open() {
        let mut dialog = dialog(true);
        dialog.insert("x");
        assert_eq!(dialog.instruction(), None);
        dialog.up();
        assert_eq!(dialog.selected(), 0);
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

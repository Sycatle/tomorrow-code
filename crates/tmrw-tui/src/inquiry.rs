//! The questions of the agents (`AskUserQuestion`), all in one form: a tab per question, as in
//! Claude Code, prefixed by the agent that asks when several do, and a last tab that reviews the
//! answers before they go. A field under the options always takes an answer of one's own, and a
//! note can go with the option chosen (Claude Code's `annotations`).
//!
//! The form knows neither the keyboard nor the terminal: [`Dialog`] holds it and the app feeds it
//! what the user does. Sending answers every agent at once.
//!
//! [`Dialog`]: crate::permission::Dialog

use std::collections::{BTreeMap, BTreeSet};

use tmrw_core::{Answer, Inquiry, InquiryOption, InquiryQuestion, Reply};

/// What Claude Code asks the model to add to the label of the option it recommends.
const RECOMMENDED: &str = "(Recommended)";

/// What the model reads when the person picks "Chat about this", before the questions asked.
const CHAT: &str = "The user wants to clarify these questions.
    This means they may have additional information, context or questions for you.
    Take their response into account and then reformulate the questions if appropriate.
    Start by asking them what they would like to clarify.
    Questions asked:
";

/// What the user ends with: one answer per agent that asked, the replies with their notes, or
/// Claude Code's refusal when they cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub id: String,
    pub answer: Answer,
}

/// What the user does in the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A letter or a number: see [`Form::key`].
    Key(char),
    Paste(String),
    Backspace,
    Up,
    Down,
    /// ←: the tab before.
    Previous,
    /// →: the tab after.
    Next,
    /// Tab: opens or closes the note.
    Note,
    /// Enter.
    Confirm,
    /// Escape.
    Refuse,
}

/// An inquiry that waits for its answers.
#[derive(Debug)]
struct Ask {
    id: String,
    agent: Option<String>,
    questions: Vec<InquiryQuestion>,
}

/// Where the user stands on one question.
#[derive(Debug, Default)]
struct Tab {
    /// The inquiry the question belongs to, and its place in it.
    ask: usize,
    index: usize,
    answer: Option<Reply>,
    /// The options checked, when several may be.
    checked: BTreeSet<usize>,
    /// The answer of one's own being typed.
    typed: String,
    note: String,
}

/// What the form shows: a question, or the review of the answers before they go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page<'a> {
    Question(&'a InquiryQuestion),
    Review,
}

/// One tab of the bar over the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabLabel<'a> {
    /// The agent that asks, when several agents ask.
    pub agent: Option<&'a str>,
    pub header: &'a str,
    pub answered: bool,
    pub current: bool,
}

/// An answer on the review page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reviewed<'a> {
    pub question: &'a str,
    pub answer: Option<&'a Reply>,
    pub note: Option<&'a str>,
}

#[derive(Debug, Default)]
pub struct Form {
    asks: Vec<Ask>,
    tabs: Vec<Tab>,
    /// The tab shown; the review when it is past the questions.
    at: usize,
    selected: usize,
    /// The keys write the note of the question shown.
    noting: bool,
}

impl Form {
    /// Adds the questions of `inquiry`, that `agent` asks (`None`: the session), as tabs after
    /// the others.
    pub fn push(&mut self, id: String, agent: Option<String>, inquiry: &Inquiry) {
        let ask = self.asks.len();
        self.tabs
            .extend((0..inquiry.questions().len()).map(|index| Tab {
                ask,
                index,
                ..Tab::default()
            }));
        self.asks.push(Ask {
            id,
            agent,
            questions: inquiry.questions().to_vec(),
        });
    }

    pub fn is_empty(&self) -> bool {
        self.asks.is_empty()
    }

    /// Whether the questions come in tabs with a review: more than one question waits.
    pub fn has_tabs(&self) -> bool {
        self.tabs.len() > 1
    }

    /// What is shown.
    pub fn page(&self) -> Option<Page<'_>> {
        match self.tabs.get(self.at) {
            Some(tab) => Some(Page::Question(self.question(tab))),
            None if self.has_tabs() => Some(Page::Review),
            None => None,
        }
    }

    /// The agent that asks the question shown; `None` for the session itself.
    pub fn asker(&self) -> Option<&str> {
        let tab = self.tabs.get(self.at).or(self.tabs.first())?;
        self.asks[tab.ask].agent.as_deref()
    }

    /// The agents that wait for an answer, the session as `None`, each once, with how many
    /// questions it asks.
    pub fn askers(&self) -> Vec<(Option<&str>, usize)> {
        let mut askers: Vec<(Option<&str>, usize)> = Vec::new();
        for ask in &self.asks {
            let agent = ask.agent.as_deref();
            match askers.iter_mut().find(|(known, _)| *known == agent) {
                Some((_, count)) => *count += ask.questions.len(),
                None => askers.push((agent, ask.questions.len())),
            }
        }
        askers
    }

    /// The bar of tabs, the review last.
    pub fn tabs(&self) -> impl Iterator<Item = TabLabel<'_>> {
        let several = self.askers().len() > 1;
        self.tabs.iter().enumerate().map(move |(at, tab)| TabLabel {
            agent: several
                .then(|| self.asks[tab.ask].agent.as_deref())
                .map(|agent| agent.unwrap_or_default()),
            header: &self.question(tab).header,
            answered: tab.answer.is_some(),
            current: at == self.at,
        })
    }

    pub fn on_review(&self) -> bool {
        matches!(self.page(), Some(Page::Review))
    }

    /// The answers on the review page, in the order of the tabs.
    pub fn review(&self) -> impl Iterator<Item = Reviewed<'_>> {
        self.tabs.iter().map(|tab| Reviewed {
            question: &self.question(tab).question,
            answer: tab.answer.as_ref(),
            note: (!tab.note.trim().is_empty()).then_some(tab.note.as_str()),
        })
    }

    /// Whether every question has its answer.
    pub fn complete(&self) -> bool {
        self.tabs.iter().all(|tab| tab.answer.is_some())
    }

    /// How many choices the page shown has: the options, then the one that moves on when several
    /// may be checked, then "Chat about this"; on the review, send and cancel.
    pub fn choices(&self) -> usize {
        match self.page() {
            Some(Page::Question(question)) => Self::chat_choice(question) + 1,
            Some(Page::Review) => 2,
            None => 0,
        }
    }

    /// The place of "Chat about this" among the choices of `question`: the last one.
    pub fn chat_choice(question: &InquiryQuestion) -> usize {
        question.options.len() + usize::from(question.multi_select)
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Whether option `at` of the question shown is checked.
    pub fn is_checked(&self, at: usize) -> bool {
        self.tabs
            .get(self.at)
            .is_some_and(|tab| tab.checked.contains(&at))
    }

    /// The answer of one's own typed so far for the question shown.
    pub fn typed(&self) -> &str {
        self.tabs.get(self.at).map_or("", |tab| tab.typed.as_str())
    }

    /// The note of the question shown: `Some` while it is written or once it has words.
    pub fn note(&self) -> Option<&str> {
        let tab = self.tabs.get(self.at)?;
        (self.noting || !tab.note.is_empty()).then_some(tab.note.as_str())
    }

    pub fn noting(&self) -> bool {
        self.noting
    }

    /// How many questions not yet answered have an option the agent recommends.
    pub fn recommendations(&self) -> usize {
        self.tabs
            .iter()
            .filter(|tab| tab.answer.is_none() && recommended(self.question(tab)).is_some())
            .count()
    }

    /// Does what the user did; returns the answers when it sends them.
    pub fn apply(&mut self, input: Input) -> Vec<Sent> {
        match input {
            Input::Key(ch) => return self.key(ch).unwrap_or_default(),
            Input::Paste(text) => self.insert(&text),
            Input::Backspace => self.backspace(),
            Input::Up => self.up(),
            Input::Down => self.down(),
            Input::Previous => self.previous(),
            Input::Next => self.next(),
            Input::Note => self.toggle_note(),
            Input::Confirm => return self.confirm().unwrap_or_default(),
            Input::Refuse => return self.refuse(),
        }
        Vec::new()
    }

    fn up(&mut self) {
        if !self.noting {
            self.selected = self.selected.saturating_sub(1);
        }
    }

    fn down(&mut self) {
        if !self.noting {
            self.selected = (self.selected + 1).min(self.choices().saturating_sub(1));
        }
    }

    /// ←: the tab before.
    fn previous(&mut self) {
        if self.has_tabs() && self.at > 0 {
            self.go(self.at - 1);
        }
    }

    /// →: the tab after, up to the review.
    fn next(&mut self) {
        if self.has_tabs() && self.at < self.tabs.len() {
            self.go(self.at + 1);
        }
    }

    /// A letter or a number. A number on an empty field picks the choice it names; `a` on an
    /// empty field accepts the recommendations left and sends; anything else is written, in the
    /// note while it is open, else in the field.
    fn key(&mut self, ch: char) -> Option<Vec<Sent>> {
        let empty = self.typed().is_empty() && !self.noting;
        if empty
            && let Some(number) = ch.to_digit(10).and_then(|n| usize::try_from(n).ok())
            && (1..=self.choices()).contains(&number)
        {
            self.selected = number - 1;
            return self.confirm();
        }
        if empty && ch == 'a' && !self.on_review() && self.recommendations() > 0 {
            return Some(self.accept_recommendations());
        }
        self.insert(ch.encode_utf8(&mut [0; 4]));
        None
    }

    /// Text that goes in the note while it is open, else in the field.
    fn insert(&mut self, text: &str) {
        let noting = self.noting;
        let Some(tab) = self.tabs.get_mut(self.at) else {
            return;
        };
        let target = match noting {
            true => &mut tab.note,
            false => &mut tab.typed,
        };
        target.extend(text.chars().filter(|ch| !ch.is_control()));
    }

    fn backspace(&mut self) {
        let noting = self.noting;
        if let Some(tab) = self.tabs.get_mut(self.at) {
            match noting {
                true => tab.note.pop(),
                false => tab.typed.pop(),
            };
        }
    }

    /// Tab: opens the note of the question shown, or closes it.
    fn toggle_note(&mut self) {
        if !self.on_review() {
            self.noting = !self.noting;
        }
    }

    /// Enter. With words in the field, they answer the question; else the choice selected: an
    /// option answers (or is checked, when several may be), the last choice of a question with
    /// several moves on, and on the review, send or cancel. The last answer of a lone question
    /// sends.
    fn confirm(&mut self) -> Option<Vec<Sent>> {
        self.noting = false;
        let question = match self.page()? {
            Page::Review => {
                return Some(match self.selected {
                    0 => self.send(),
                    _ => self.cancel(),
                });
            }
            Page::Question(question) => question,
        };
        if self.selected == Self::chat_choice(question) && self.typed().trim().is_empty() {
            return Some(self.chat());
        }
        let multi_select = question.multi_select;
        let options = question.options.len();
        let label = question
            .options
            .get(self.selected)
            .map(|option| option.label.clone());
        let selected = self.selected;
        let tab = &mut self.tabs[self.at];
        let written = tab.typed.trim();
        if !written.is_empty() {
            tab.answer = Some(Reply::Wrote(written.to_owned()));
        } else if multi_select && selected < options {
            if !tab.checked.remove(&selected) {
                tab.checked.insert(selected);
            }
            let picked = self.picked();
            self.tabs[self.at].answer = picked;
            return None;
        } else if multi_select {
            // The choice that moves on: nothing checked leaves the question as it is.
            tab.answer.as_ref()?;
        } else {
            tab.answer = label.map(|label| Reply::Picked(vec![label]));
        }
        self.advance()
    }

    /// Escape: the note closes; otherwise every question goes unanswered.
    fn refuse(&mut self) -> Vec<Sent> {
        if self.noting {
            self.noting = false;
            return Vec::new();
        }
        self.cancel()
    }

    /// `a`: each question left takes the option the agent recommends, and everything goes.
    fn accept_recommendations(&mut self) -> Vec<Sent> {
        for at in 0..self.tabs.len() {
            if self.tabs[at].answer.is_some() {
                continue;
            }
            let label =
                recommended(self.question(&self.tabs[at])).map(|option| option.label.clone());
            self.tabs[at].answer = label.map(|label| Reply::Picked(vec![label]));
        }
        self.send()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn question(&self, tab: &Tab) -> &InquiryQuestion {
        &self.asks[tab.ask].questions[tab.index]
    }

    /// The options checked of the question shown, as an answer.
    fn picked(&self) -> Option<Reply> {
        let tab = self.tabs.get(self.at)?;
        let question = self.question(tab);
        let labels = tab
            .checked
            .iter()
            .map(|&at| question.options[at].label.clone())
            .collect::<Vec<_>>();
        (!labels.is_empty()).then_some(Reply::Picked(labels))
    }

    fn go(&mut self, at: usize) {
        self.at = at;
        self.selected = 0;
        self.noting = false;
    }

    /// After an answer: the next tab, the review after the last; a lone question sends.
    fn advance(&mut self) -> Option<Vec<Sent>> {
        if !self.has_tabs() {
            return Some(self.send());
        }
        self.go(self.at + 1);
        None
    }

    fn send(&mut self) -> Vec<Sent> {
        let tabs = std::mem::take(&mut self.tabs);
        let mut sent = self
            .asks
            .iter()
            .map(|_| (BTreeMap::new(), BTreeMap::new()))
            .collect::<Vec<_>>();
        for tab in tabs {
            let text = self.asks[tab.ask].questions[tab.index].question.clone();
            let (replies, notes) = &mut sent[tab.ask];
            let note = tab.note.trim();
            if !note.is_empty() {
                notes.insert(text.clone(), note.to_owned());
            }
            if let Some(answer) = tab.answer {
                replies.insert(text, answer);
            }
        }
        let sent = self
            .asks
            .iter()
            .zip(sent)
            .map(|(ask, (replies, notes))| Sent {
                id: ask.id.clone(),
                answer: Answer::Replied { replies, notes },
            })
            .collect();
        self.clear();
        sent
    }

    /// "Chat about this": each agent is refused with Claude Code's words, its questions listed
    /// with what was answered so far, so that it asks what the person wants to clarify.
    fn chat(&mut self) -> Vec<Sent> {
        let sent = self
            .asks
            .iter()
            .enumerate()
            .map(|(at, ask)| {
                let listed = self
                    .tabs
                    .iter()
                    .filter(|tab| tab.ask == at)
                    .map(|tab| {
                        let mut lines =
                            vec![format!("- \"{}\"", ask.questions[tab.index].question)];
                        lines.push(match &tab.answer {
                            Some(Reply::Picked(labels)) => {
                                format!("  Answer: {}", labels.join(", "))
                            }
                            Some(Reply::Wrote(text)) => format!("  Answer: {text}"),
                            None => "  (No answer provided)".to_owned(),
                        });
                        let note = tab.note.trim();
                        if !note.is_empty() {
                            lines.push(format!("  User notes: {note}"));
                        }
                        lines.join("\n")
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                Sent {
                    id: ask.id.clone(),
                    answer: Answer::Deny {
                        instruction: Some(format!("{CHAT}{listed}")),
                    },
                }
            })
            .collect();
        self.clear();
        sent
    }

    fn cancel(&mut self) -> Vec<Sent> {
        let sent = self
            .asks
            .iter()
            // Claude Code's refusal: the questions go unanswered.
            .map(|ask| Sent {
                id: ask.id.clone(),
                answer: Answer::Deny { instruction: None },
            })
            .collect();
        self.clear();
        sent
    }
}

/// The option the agent recommends: Claude Code's convention puts it first, its label ending
/// with "(Recommended)".
pub fn recommended(question: &InquiryQuestion) -> Option<&InquiryOption> {
    question
        .options
        .iter()
        .find(|option| option.label.trim_end().ends_with(RECOMMENDED))
}

/// The label of `option` without the mark of the recommendation, which the form shows apart.
pub fn bare_label(option: &InquiryOption) -> &str {
    option
        .label
        .trim_end()
        .strip_suffix(RECOMMENDED)
        .map_or(option.label.as_str(), str::trim_end)
}

#[cfg(test)]
mod tests {
    use tmrw_core::{Question, Topic};

    use super::*;

    impl Form {
        fn ask(&mut self, id: &str, question: &Question) {
            let Topic::Inquiry(inquiry) = &question.topic else {
                panic!("{question:?}")
            };
            self.push(id.into(), question.agent.clone(), inquiry);
        }
    }

    fn replies(sent: &Sent) -> &BTreeMap<String, Reply> {
        match &sent.answer {
            Answer::Replied { replies, .. } => replies,
            answer => panic!("{answer:?}"),
        }
    }

    fn option(label: &str) -> InquiryOption {
        InquiryOption {
            label: label.into(),
            description: "-".into(),
            preview: None,
        }
    }

    fn asked(agent: Option<&str>, questions: &[(&str, &[&str], bool)]) -> Question {
        Question {
            tool: "AskUserQuestion".into(),
            agent: agent.map(str::to_owned),
            topic: Topic::Inquiry(
                Inquiry::new(
                    questions
                        .iter()
                        .map(|(question, options, multi_select)| InquiryQuestion {
                            question: (*question).into(),
                            header: question.split(' ').nth(1).unwrap_or("H").into(),
                            options: options.iter().map(|label| option(label)).collect(),
                            multi_select: *multi_select,
                        })
                        .collect(),
                )
                .unwrap(),
            ),
        }
    }

    fn three() -> Question {
        asked(
            None,
            &[
                ("Which library?", &["chrono (Recommended)", "time"], false),
                ("Which targets?", &["Linux", "macOS", "Windows"], true),
                ("Anything else?", &["No", "Yes"], false),
            ],
        )
    }

    fn picked(labels: &[&str]) -> Reply {
        Reply::Picked(labels.iter().map(|label| (*label).to_owned()).collect())
    }

    #[test]
    fn questions_go_tab_by_tab_to_a_review_that_sends_them() {
        let mut form = Form::default();
        form.ask("q", &three());
        assert!(form.has_tabs());
        assert_eq!(form.key('2'), None, "one answer of three");
        assert_eq!(form.tabs().filter(|tab| tab.answered).count(), 1);

        assert_eq!(
            form.choices(),
            5,
            "three options, the one that moves on and \"Chat about this\""
        );
        form.key('1');
        form.key('3');
        form.key('3');
        form.key('2');
        assert!(form.is_checked(0) && form.is_checked(1) && !form.is_checked(2));
        form.key('4');

        "keep the API stable".chars().for_each(|ch| {
            form.key(ch);
        });
        assert_eq!(
            form.confirm(),
            None,
            "the review comes before anything goes"
        );
        assert!(form.on_review());

        let sent = form.confirm().unwrap();
        assert_eq!(sent.len(), 1);
        let replies = replies(&sent[0]);
        assert_eq!(replies["Which library?"], picked(&["time"]));
        assert_eq!(replies["Which targets?"], picked(&["Linux", "macOS"]));
        assert_eq!(
            replies["Anything else?"],
            Reply::Wrote("keep the API stable".into())
        );
        assert!(form.is_empty());
    }

    #[test]
    fn arrows_move_between_tabs_and_the_answers_stay() {
        let mut form = Form::default();
        form.ask("q", &three());
        form.next();
        form.key('3');
        form.previous();
        assert_eq!(
            form.page(),
            Some(Page::Question(&form.asks[0].questions[0]))
        );
        form.next();
        assert!(form.is_checked(2));
        form.next();
        form.next();
        assert!(form.on_review());
        form.next();
        assert!(form.on_review(), "nothing past the review");
    }

    #[test]
    fn a_lone_question_is_sent_by_its_answer() {
        let mut form = Form::default();
        form.ask("q", &asked(None, &[("Which one?", &["a", "b"], false)]));
        assert!(!form.has_tabs());
        let sent = form.key('2').unwrap();
        assert_eq!(replies(&sent[0])["Which one?"], picked(&["b"]));
    }

    #[test]
    fn a_note_goes_with_the_option_chosen() {
        let mut form = Form::default();
        form.ask("q", &asked(None, &[("Which one?", &["a", "b"], false)]));
        form.toggle_note();
        "but 1 only".chars().for_each(|ch| {
            form.key(ch);
        });
        assert_eq!(
            form.note(),
            Some("but 1 only"),
            "letters and numbers go in the note"
        );
        let sent = form.confirm().unwrap();
        assert_eq!(replies(&sent[0])["Which one?"], picked(&["a"]));
        let Answer::Replied { notes, .. } = &sent[0].answer else {
            panic!()
        };
        assert_eq!(notes["Which one?"], "but 1 only");
    }

    #[test]
    fn a_accepts_the_recommendations_left_and_sends_unless_one_writes() {
        let mut form = Form::default();
        form.ask("q", &three());
        form.next();
        form.key('2');
        assert_eq!(form.recommendations(), 1);
        let sent = form.key('a').unwrap();
        let replies = replies(&sent[0]);
        assert_eq!(replies["Which library?"], picked(&["chrono (Recommended)"]));
        assert_eq!(replies["Which targets?"], picked(&["macOS"]));
        assert!(!replies.contains_key("Anything else?"));

        let mut form = Form::default();
        form.ask("q", &three());
        form.key('n');
        assert_eq!(form.key('a'), None, "a letter after another is written");
        assert_eq!(form.typed(), "na");
    }

    #[test]
    fn several_agents_share_the_form_and_one_send_answers_them_all() {
        let mut form = Form::default();
        form.ask(
            "t",
            &asked(
                Some("tests"),
                &[("Cover 45 minutes?", &["Yes", "No"], false)],
            ),
        );
        form.ask(
            "e",
            &asked(
                Some("explore"),
                &[("Follow tmrw-web?", &["Yes", "No"], false)],
            ),
        );
        let tabs = form.tabs().map(|tab| tab.agent).collect::<Vec<_>>();
        assert_eq!(tabs, [Some("tests"), Some("explore")]);
        assert_eq!(form.asker(), Some("tests"));
        form.key('1');
        assert_eq!(form.asker(), Some("explore"));
        form.key('2');
        let sent = form.confirm().unwrap();
        assert_eq!(
            sent.iter().map(|sent| sent.id.as_str()).collect::<Vec<_>>(),
            ["t", "e"]
        );
        assert_eq!(replies(&sent[1])["Follow tmrw-web?"], picked(&["No"]));
    }

    #[test]
    fn escape_closes_the_note_then_leaves_every_question_unanswered() {
        let mut form = Form::default();
        form.ask("t", &three());
        form.ask(
            "e",
            &asked(Some("explore"), &[("Why?", &["a", "b"], false)]),
        );
        form.toggle_note();
        assert!(form.refuse().is_empty());
        let sent = form.refuse();
        assert_eq!(sent.len(), 2);
        assert!(
            sent.iter()
                .all(|sent| matches!(sent.answer, Answer::Deny { instruction: None }))
        );
        assert!(form.is_empty());
    }

    #[test]
    fn the_label_loses_its_mark_of_recommendation() {
        assert_eq!(bare_label(&option("chrono (Recommended)")), "chrono");
        assert_eq!(bare_label(&option("time")), "time");
    }
}

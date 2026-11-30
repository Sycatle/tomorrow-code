//! The state of the screen and what the user can do to it. It knows neither the terminal nor the
//! keyboard: the controller turns keys into [`Action`]s, the view draws what this holds.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tmrw_core::{Answer, Command, Event};
use tmrw_provider::{Message, Usage};

use crate::cache::LineCache;
use crate::composer::Composer;
use crate::conversation::{Conversation, Level};
use crate::pager::Pager;
use crate::permission::{Choice, Decision, Dialog, PermissionControl};
use crate::slash::{self, Dispatch};
use crate::viewport::Viewport;
use crate::workspace::Workspace;

/// What the user asks for. One per key; see [`crate::controller`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Insert(char),
    Paste(String),
    Newline,
    Submit,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
    /// Escape: cuts the turn that runs; with a permission question open, answers no.
    Interrupt,
    /// Shift+Tab: the next permission mode.
    CycleMode,
    /// Ctrl+C: quits when pressed twice in a row.
    Quit,
    /// Ctrl+D: quits on an empty input.
    EndOfInput,
    ScrollUp(usize),
    ScrollDown(usize),
    PageUp,
    PageDown,
}

/// A message under the input that the next action clears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    QuitArmed,
    /// The user sent a prompt while a turn runs.
    TurnRunning,
}

/// What the host tells the screen outside of the core's events: what its background work
/// found while the user already types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// A line for the conversation.
    Notice(Level, String),
    /// What the status line shows while no turn runs; `None` clears it.
    Status(Option<String>),
}

/// What the status line says about the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub model: String,
    pub session_id: String,
    pub permission_mode: String,
    pub cwd: String,
}

#[derive(Debug)]
pub struct App {
    header: Header,
    conversation: Conversation,
    composer: Composer,
    viewport: Viewport,
    lines: LineCache,
    /// What the host reports (the servers that connect); shown while no turn runs.
    status: Option<String>,
    /// When the running turn started.
    turn_started: Option<Instant>,
    totals: Usage,
    cost: Option<f64>,
    hint: Option<Hint>,
    /// The questions of the core about calls that need the user's approval.
    dialog: Dialog,
    /// What the host does with the permissions; without it nothing is saved and the mode stays.
    control: Option<Arc<dyn PermissionControl>>,
    /// The agent is gone: nothing more can be sent.
    stopped: bool,
    quit: bool,
    /// Counts the ticks of the spinner.
    frame: usize,
    /// What keeps the project's snapshots, when the host has one.
    workspace: Option<Arc<dyn Workspace>>,
    /// A text over the conversation (`/diff`), until the user closes it.
    pager: Option<Pager>,
    /// What the model must hear with the next prompt: it is added to the prompt, and the history
    /// that was sent is not touched.
    notes: Vec<String>,
}

impl std::fmt::Debug for dyn PermissionControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PermissionControl")
    }
}

impl App {
    pub fn new(header: Header) -> Self {
        Self {
            conversation: Conversation::new(&header.model),
            header,
            composer: Composer::default(),
            viewport: Viewport::default(),
            lines: LineCache::default(),
            status: None,
            turn_started: None,
            totals: Usage::default(),
            cost: Some(0.0),
            hint: None,
            dialog: Dialog::new(false),
            control: None,
            stopped: false,
            quit: false,
            frame: 0,
            workspace: None,
            pager: None,
            notes: Vec::new(),
        }
    }

    /// Gives `/undo` and `/diff` the project's files to work on.
    #[must_use]
    pub fn with_workspace(mut self, workspace: Arc<dyn Workspace>) -> Self {
        self.workspace = Some(workspace);
        self
    }

    pub(crate) fn workspace(&self) -> Option<Arc<dyn Workspace>> {
        self.workspace.clone()
    }

    pub(crate) fn pager(&self) -> Option<&Pager> {
        self.pager.as_ref()
    }

    pub(crate) fn pager_mut(&mut self) -> Option<&mut Pager> {
        self.pager.as_mut()
    }

    /// Puts `pager` over the conversation.
    pub(crate) fn show(&mut self, pager: Pager) {
        self.pager = Some(pager);
    }

    /// Has the model told `note` with the next prompt.
    pub(crate) fn tell_model(&mut self, note: String) {
        self.notes.push(note);
    }

    /// Lets the user save the rule of a question and change the permission mode.
    #[must_use]
    pub fn with_control(mut self, control: Arc<dyn PermissionControl>) -> Self {
        self.control = Some(control);
        self.dialog = Dialog::new(true);
        self
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The permission questions waiting for the user.
    pub fn dialog(&self) -> &Dialog {
        &self.dialog
    }

    pub fn conversation(&self) -> &Conversation {
        &self.conversation
    }

    pub fn composer(&self) -> &Composer {
        &self.composer
    }

    pub fn viewport_mut(&mut self) -> &mut Viewport {
        &mut self.viewport
    }

    /// What the view reads and updates to draw the conversation.
    pub fn render_parts(&mut self) -> (&Conversation, &mut LineCache, &mut Viewport) {
        (&self.conversation, &mut self.lines, &mut self.viewport)
    }

    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    pub fn set_status(&mut self, status: Option<String>) {
        self.status = status;
    }

    /// Takes what the host reports.
    pub fn update(&mut self, update: Update) {
        match update {
            Update::Notice(level, text) => self.notice(level, text),
            Update::Status(status) => self.set_status(status),
        }
    }

    pub fn hint(&self) -> Option<Hint> {
        self.hint
    }

    pub fn is_running(&self) -> bool {
        self.turn_started.is_some()
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// How long the running turn has run.
    pub fn elapsed(&self) -> Option<Duration> {
        self.turn_started.map(|started| started.elapsed())
    }

    /// What the session used so far, and what it cost when the model has a price.
    pub fn totals(&self) -> (Usage, Option<f64>) {
        (self.totals, self.cost)
    }

    /// The spinner frame to show.
    pub fn frame(&self) -> usize {
        self.frame
    }

    pub fn tick(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    /// Shows the messages of a resumed session.
    pub fn replay(&mut self, messages: &[Message]) {
        self.conversation.replay(messages);
    }

    pub fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.conversation.notice(level, text);
    }

    /// Starts a turn with `text`, as if the user had typed and sent it. `None` when the agent
    /// cannot take it.
    pub fn send(&mut self, text: String) -> Option<Command> {
        if self.stopped || self.is_running() || text.trim().is_empty() {
            return None;
        }
        self.conversation.say(text.clone());
        self.turn_started = Some(Instant::now());
        self.viewport.follow();
        if let Some(workspace) = &self.workspace {
            workspace.begin_turn();
        }
        let text = if self.notes.is_empty() {
            text
        } else {
            let notes = self.notes.drain(..).map(|note| format!("[tmrw] {note}"));
            format!("{}\n\n{text}", notes.collect::<Vec<_>>().join("\n"))
        };
        Some(Command::Prompt { text })
    }

    /// Takes an event of the core.
    pub fn on_event(&mut self, event: &Event) {
        let elapsed = self.elapsed();
        match event {
            Event::TurnEnd { usage, .. } => {
                self.totals = self.totals + *usage;
                self.cost = self
                    .cost
                    .zip(usage.cost_usd(&self.header.model))
                    .map(|(sum, turn)| sum + turn);
                self.turn_started = None;
                self.dialog.clear();
            }
            Event::Interrupted { .. } | Event::Error { .. } => {
                self.turn_started = None;
                self.dialog.clear();
            }
            Event::PermissionRequest { id, question, .. } => {
                self.dialog.push(id.clone(), question.clone())
            }
            _ => {}
        }
        self.conversation.apply(event, elapsed);
    }

    /// The channel of events closed: the session ended without telling.
    pub fn agent_stopped(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.turn_started = None;
            self.dialog.clear();
            self.conversation.notice(
                Level::Error,
                "The agent stopped. Press Ctrl+C twice to quit.",
            );
        }
    }

    /// Does what the user asked. Returns the command for the core, if the action needs one.
    pub fn apply(&mut self, action: Action) -> Option<Command> {
        let hint = self.hint.take();
        // A question of the core comes before everything else the user could be doing.
        if self.dialog.is_open()
            && !matches!(
                action,
                Action::Quit
                    | Action::EndOfInput
                    | Action::CycleMode
                    | Action::ScrollUp(_)
                    | Action::ScrollDown(_)
                    | Action::PageUp
                    | Action::PageDown
            )
        {
            return self.answer(action);
        }
        if self.page(&action) {
            return None;
        }
        match action {
            Action::Insert(ch) => self.composer.insert(ch),
            Action::Paste(text) => self.composer.paste(&text),
            Action::Newline => self.composer.newline(),
            Action::Submit => return self.submit(),
            Action::Backspace => self.composer.backspace(),
            Action::Delete => self.composer.delete(),
            Action::Left => self.composer.left(),
            Action::Right => self.composer.right(),
            Action::Up => self.composer.up(),
            Action::Down => self.composer.down(),
            Action::LineStart => self.composer.line_start(),
            Action::LineEnd => self.composer.line_end(),
            Action::Interrupt if self.is_running() => return Some(Command::Interrupt),
            Action::Interrupt => {}
            Action::CycleMode => {
                if let Some(control) = &self.control {
                    self.header.permission_mode = control.cycle_mode();
                }
            }
            Action::Quit if hint == Some(Hint::QuitArmed) => self.quit = true,
            Action::Quit => self.hint = Some(Hint::QuitArmed),
            Action::EndOfInput if self.composer.is_empty() => self.quit = true,
            Action::EndOfInput => self.composer.delete(),
            Action::ScrollUp(lines) => self.viewport.scroll_up(lines),
            Action::ScrollDown(lines) => self.viewport.scroll_down(lines),
            Action::PageUp => self.viewport.page_up(),
            Action::PageDown => self.viewport.page_down(),
        }
        None
    }

    /// While a text is over the conversation, the keys scroll it or close it. Quitting stays
    /// available. Returns whether the pager took `action`.
    fn page(&mut self, action: &Action) -> bool {
        let Some(pager) = self.pager.as_mut() else {
            return false;
        };
        match action {
            Action::Quit | Action::EndOfInput => return false,
            Action::ScrollUp(lines) => pager.scroll_up(*lines),
            Action::ScrollDown(lines) => pager.scroll_down(*lines),
            Action::Up => pager.scroll_up(1),
            Action::Down => pager.scroll_down(1),
            Action::PageUp => pager.page_up(),
            Action::PageDown => pager.page_down(),
            Action::Interrupt | Action::Submit | Action::Insert('q') => self.pager = None,
            _ => {}
        }
        true
    }

    /// What the user does while a permission question is open: the keys go to the dialog, not to
    /// the input.
    fn answer(&mut self, action: Action) -> Option<Command> {
        let decision = match action {
            Action::Insert(ch) => match ch.to_digit(10).and_then(|n| usize::try_from(n).ok()) {
                Some(number) if self.dialog.instruction().is_none() => self.dialog.pick(number),
                _ => {
                    self.dialog.insert(ch.encode_utf8(&mut [0; 4]));
                    None
                }
            },
            Action::Paste(text) => {
                self.dialog.insert(&text);
                None
            }
            Action::Backspace => {
                self.dialog.backspace();
                None
            }
            Action::Up => {
                self.dialog.up();
                None
            }
            Action::Down => {
                self.dialog.down();
                None
            }
            Action::Submit => self.dialog.confirm(),
            Action::Interrupt => self.dialog.refuse(),
            _ => None,
        };
        decision.and_then(|decision| self.resolve(decision))
    }

    /// Turns what the user decided into the answer for the core.
    fn resolve(&mut self, decision: Decision) -> Option<Command> {
        let Decision {
            id,
            choice,
            rule,
            instruction,
        } = decision;
        let answer = match choice {
            Choice::Yes => Answer::Allow,
            Choice::Always => {
                self.remember(rule);
                Answer::Allow
            }
            Choice::No => Answer::Deny { instruction },
        };
        Some(Command::Permission { id, answer })
    }

    fn remember(&mut self, rule: Option<String>) {
        let (Some(control), Some(rule)) = (&self.control, rule) else {
            return;
        };
        match control.remember(&rule) {
            Ok(()) => self.notice(Level::Info, format!("Allowed from now on: {rule}")),
            Err(error) => self.notice(
                Level::Warning,
                format!("Allowed for this session only, {rule} was not saved: {error}"),
            ),
        }
    }

    fn submit(&mut self) -> Option<Command> {
        if self.composer.continue_line() || self.composer.is_empty() {
            return None;
        }
        let line = self.composer.text();
        match slash::dispatch(self, &line) {
            Dispatch::Prompt => {}
            Dispatch::Ran => {
                self.composer.take();
                return None;
            }
            Dispatch::Unknown => return None,
        }
        if self.stopped {
            return None;
        }
        if self.is_running() {
            self.hint = Some(Hint::TurnRunning);
            return None;
        }
        let text = self.composer.take();
        self.send(text)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tmrw_core::{Question, SessionId};
    use tmrw_provider::StopReason;

    use super::*;
    use crate::conversation::Entry;

    fn app() -> App {
        App::new(Header {
            model: "claude-sonnet-4-5".into(),
            session_id: "0123456789abcdef".into(),
            permission_mode: "default".into(),
            cwd: "/work".into(),
        })
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.apply(Action::Insert(ch));
        }
    }

    fn turn_end() -> Event {
        Event::TurnEnd {
            session_id: SessionId("s".into()),
            stop_reason: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                ..Usage::default()
            },
        }
    }

    #[test]
    fn submitting_sends_the_prompt_and_starts_a_turn() {
        let mut app = app();
        type_text(&mut app, "hello");

        let command = app.apply(Action::Submit);

        assert_eq!(
            command,
            Some(Command::Prompt {
                text: "hello".into()
            })
        );
        assert!(app.is_running());
        assert!(app.composer().is_empty());
        assert_eq!(app.conversation().entries().len(), 1);
    }

    #[test]
    fn a_stopped_agent_leaves_the_input_untouched() {
        let mut app = app();
        app.agent_stopped();
        type_text(&mut app, "lost?");

        assert_eq!(app.apply(Action::Submit), None);

        assert_eq!(app.composer().text(), "lost?");
    }

    #[test]
    fn the_host_reports_through_updates() {
        let mut app = app();

        app.update(Update::Status(Some("MCP: connecting a".into())));
        app.update(Update::Notice(Level::Warning, "a failed".into()));
        assert_eq!(app.status(), Some("MCP: connecting a"));
        assert_eq!(app.conversation().entries().len(), 1);

        app.update(Update::Status(None));
        assert_eq!(app.status(), None);
    }

    #[test]
    fn an_empty_input_sends_nothing() {
        let mut app = app();
        assert_eq!(app.apply(Action::Submit), None);
        assert!(!app.is_running());
    }

    #[test]
    fn a_prompt_during_a_turn_stays_in_the_input_and_says_why() {
        let mut app = app();
        type_text(&mut app, "one");
        app.apply(Action::Submit);
        type_text(&mut app, "two");

        assert_eq!(app.apply(Action::Submit), None);

        assert_eq!(app.composer().text(), "two");
        assert_eq!(app.hint(), Some(Hint::TurnRunning));
        app.apply(Action::Left);
        assert_eq!(app.hint(), None);
    }

    #[test]
    fn escape_interrupts_only_a_running_turn() {
        let mut app = app();
        assert_eq!(app.apply(Action::Interrupt), None);

        type_text(&mut app, "go");
        app.apply(Action::Submit);
        assert_eq!(app.apply(Action::Interrupt), Some(Command::Interrupt));
    }

    #[test]
    fn the_turn_ends_with_the_event_and_the_usage_adds_up() {
        let mut app = app();
        type_text(&mut app, "go");
        app.apply(Action::Submit);

        app.on_event(&turn_end());
        app.on_event(&turn_end());

        assert!(!app.is_running());
        let (usage, cost) = app.totals();
        assert_eq!(usage.input_tokens, 20);
        assert!(cost.is_some());
    }

    #[test]
    fn ctrl_c_twice_quits_and_any_other_action_disarms_it() {
        let mut app = app();
        app.apply(Action::Quit);
        assert_eq!(app.hint(), Some(Hint::QuitArmed));
        app.apply(Action::Insert('x'));
        app.apply(Action::Quit);
        assert!(!app.should_quit());

        app.apply(Action::Quit);
        assert!(app.should_quit());
    }

    #[test]
    fn ctrl_d_quits_on_an_empty_input_and_deletes_otherwise() {
        let mut app = app();
        type_text(&mut app, "ab");
        app.apply(Action::LineStart);
        app.apply(Action::EndOfInput);
        assert!(!app.should_quit());
        assert_eq!(app.composer().text(), "b");

        app.apply(Action::Delete);
        app.apply(Action::EndOfInput);
        assert!(app.should_quit());
    }

    #[derive(Default)]
    struct Fake {
        saved: Mutex<Vec<String>>,
        fails: bool,
    }

    impl PermissionControl for Fake {
        fn remember(&self, rule: &str) -> Result<(), String> {
            self.saved.lock().unwrap().push(rule.to_owned());
            if self.fails {
                Err("read-only".into())
            } else {
                Ok(())
            }
        }

        fn cycle_mode(&self) -> String {
            "acceptEdits".into()
        }
    }

    fn request(id: &str, rule: Option<&str>) -> Event {
        Event::PermissionRequest {
            session_id: SessionId("s".into()),
            id: id.into(),
            question: Question {
                tool: "Bash".into(),
                summary: "cargo test".into(),
                reason: "needs approval".into(),
                rule: rule.map(str::to_owned),
                agent: None,
            },
        }
    }

    fn asking(control: Arc<Fake>) -> App {
        let mut app = app().with_control(control);
        type_text(&mut app, "go");
        app.apply(Action::Submit);
        app.on_event(&request("perm-1", Some("Bash(cargo test:*)")));
        app
    }

    #[test]
    fn a_request_opens_the_dialog_and_the_keys_stop_reaching_the_input() {
        let mut app = asking(Arc::new(Fake::default()));
        assert!(app.dialog().is_open());

        app.apply(Action::Insert('x'));
        app.apply(Action::Left);

        assert!(app.composer().is_empty());
        assert!(app.dialog().is_open());
    }

    #[test]
    fn yes_allows_the_call() {
        let mut app = asking(Arc::new(Fake::default()));

        let command = app.apply(Action::Submit);

        assert_eq!(
            command,
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Allow
            })
        );
        assert!(!app.dialog().is_open());
    }

    #[test]
    fn the_questions_wait_in_line_and_say_so() {
        let mut app = asking(Arc::new(Fake::default()));
        app.on_event(&request("perm-2", None));
        assert_eq!(app.dialog().position(), (1, 2));

        app.apply(Action::Insert('1'));

        assert_eq!(app.dialog().position(), (1, 1));
        assert_eq!(app.dialog().question().unwrap().rule, None);
    }

    #[test]
    fn escape_answers_no_without_an_instruction() {
        let mut app = asking(Arc::new(Fake::default()));

        let command = app.apply(Action::Interrupt);

        assert_eq!(
            command,
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Deny { instruction: None }
            })
        );
    }

    #[test]
    fn no_carries_what_the_user_typed() {
        let mut app = asking(Arc::new(Fake::default()));

        assert_eq!(app.apply(Action::Insert('3')), None);
        app.apply(Action::Paste("run it with --lib".into()));
        let command = app.apply(Action::Submit);

        assert_eq!(
            command,
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Deny {
                    instruction: Some("run it with --lib".into())
                }
            })
        );
    }

    #[test]
    fn always_saves_the_rule_then_allows() {
        let control = Arc::new(Fake::default());
        let mut app = asking(control.clone());

        let command = app.apply(Action::Insert('2'));

        assert_eq!(
            command,
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Allow
            })
        );
        assert_eq!(*control.saved.lock().unwrap(), ["Bash(cargo test:*)"]);
        assert_eq!(
            app.conversation().entries().len(),
            2,
            "the prompt and the notice"
        );
    }

    #[test]
    fn a_rule_that_cannot_be_saved_still_allows_the_call_and_warns() {
        let control = Arc::new(Fake {
            fails: true,
            ..Fake::default()
        });
        let mut app = asking(control);

        let command = app.apply(Action::Insert('2'));

        assert!(matches!(
            command,
            Some(Command::Permission {
                answer: Answer::Allow,
                ..
            })
        ));
        assert!(app.conversation().entries().iter().any(|entry| matches!(
            entry,
            Entry::Notice {
                level: Level::Warning,
                ..
            }
        )));
    }

    #[test]
    fn without_a_host_control_there_is_no_always_choice() {
        let mut app = app();
        type_text(&mut app, "go");
        app.apply(Action::Submit);
        app.on_event(&request("perm-1", Some("Bash(cargo test:*)")));

        assert_eq!(app.dialog().choices(), [Choice::Yes, Choice::No]);
    }

    #[test]
    fn the_end_of_the_turn_drops_the_questions_left() {
        let mut app = asking(Arc::new(Fake::default()));

        app.on_event(&turn_end());

        assert!(!app.dialog().is_open());
    }

    #[test]
    fn shift_tab_shows_the_next_mode_and_does_nothing_without_a_host() {
        let mut app = app();
        app.apply(Action::CycleMode);
        assert_eq!(app.header().permission_mode, "default");

        let mut app = app.with_control(Arc::new(Fake::default()));
        app.apply(Action::CycleMode);
        assert_eq!(app.header().permission_mode, "acceptEdits");
    }

    #[test]
    fn the_mode_changes_even_while_a_question_is_open() {
        let mut app = asking(Arc::new(Fake::default()));

        app.apply(Action::CycleMode);

        assert_eq!(app.header().permission_mode, "acceptEdits");
        assert!(app.dialog().is_open());
    }

    #[test]
    fn a_stopped_agent_takes_no_more_prompts() {
        let mut app = app();
        app.agent_stopped();

        assert_eq!(app.send("hello".into()), None);
        assert_eq!(app.conversation().entries().len(), 1, "the notice only");
    }
}

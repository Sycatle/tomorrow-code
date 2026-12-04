//! `tmrw agents`: the full-screen view of the background sessions, grouped as Claude Code 2.1.330
//! groups them: "Needs input", "Working", "Ready for review" (folded) and older ones. A session
//! shows the end of its output; it can be answered without attaching, attached, stopped or
//! removed, and a new one starts from the view.

use std::io;

use crossterm::event::{
    Event as Input, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use futures::StreamExt;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use crate::terminal::{self, TerminalGuard};
use crate::theme::Theme;

/// A day, in seconds: "finished today" is the last of them.
const DAY: u64 = 86_400;
/// How often the list and the preview are read again.
const REFRESH: std::time::Duration = std::time::Duration::from_secs(1);

/// A session of the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCard {
    pub id: String,
    pub name: String,
    pub cwd: String,
    /// `starting`, `working`, `waiting`, `idle`, `exited` or `unresponsive`.
    pub state: String,
    pub waiting_for: Option<String>,
    /// Seconds since the epoch of its last change.
    pub updated: u64,
}

/// A routine of the project, with its next fire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCard {
    pub id: String,
    pub label: String,
    pub cron: String,
    /// Seconds since the epoch of its next fire; `None` when nothing is left to fire.
    pub next: Option<u64>,
    /// A paused routine does not fire until it is resumed.
    pub paused: bool,
}

/// The group a session is shown under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    NeedsInput,
    Working,
    Ready,
    Older,
}

impl Group {
    fn heading(self) -> &'static str {
        match self {
            Self::NeedsInput => "Needs input",
            Self::Working => "Working",
            Self::Ready => "Ready for review",
            Self::Older => "Older",
        }
    }

    fn of(card: &AgentCard, now: u64) -> Self {
        match card.state.as_str() {
            "waiting" => Self::NeedsInput,
            "starting" | "working" | "unresponsive" => Self::Working,
            _ if now.saturating_sub(card.updated) < DAY => Self::Ready,
            _ => Self::Older,
        }
    }
}

/// What the view asks of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentsAction {
    Attach(String),
    Reply(String, String),
    /// A new session with this prompt, in a git worktree.
    New(String),
    Stop(String),
    Remove(String),
    /// Fires a routine now.
    RunRoutine(String),
    RemoveRoutine(String),
    /// Pauses the routine (`true`) or resumes it.
    PauseRoutine(String, bool),
}

/// What the person is typing, if anything.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Typing {
    No,
    Reply(String),
    New,
}

/// What the view needs from the daemon.
pub trait AgentsHost {
    /// The sessions, read again at every refresh.
    fn list(&mut self) -> impl std::future::Future<Output = Vec<AgentCard>>;
    /// The routines of the project, read again at every refresh.
    fn planned(&mut self) -> impl std::future::Future<Output = Vec<PlannedCard>>;
    /// The end of the output of a session, as plain text.
    fn preview(&mut self, id: &str) -> impl std::future::Future<Output = String>;
    /// Carries out an action; the answer is a line for the footer. An attach gives the terminal
    /// to the host until it returns.
    fn act(&mut self, action: AgentsAction) -> impl std::future::Future<Output = String>;
    /// The host the sessions live on, named in the header when they are not on this machine.
    fn remote(&self) -> Option<String> {
        None
    }
}

/// The state of the view: the sessions, the cursor, the line being typed.
#[derive(Debug)]
pub struct AgentsView {
    cards: Vec<AgentCard>,
    planned: Vec<PlannedCard>,
    /// The cursor is on the planned block, not on the sessions.
    on_planned: bool,
    planned_selected: usize,
    now: u64,
    selected: usize,
    folded: bool,
    typing: Typing,
    input: String,
    preview: String,
    notice: String,
    remote: Option<String>,
}

enum Step {
    Stay,
    Quit,
    Do(AgentsAction),
}

impl AgentsView {
    pub fn new(now: u64) -> Self {
        Self {
            cards: Vec::new(),
            planned: Vec::new(),
            on_planned: false,
            planned_selected: 0,
            now,
            selected: 0,
            folded: true,
            typing: Typing::No,
            input: String::new(),
            preview: String::new(),
            notice: String::new(),
            remote: None,
        }
    }

    /// The sessions in the order of the screen: by group, the most recent first.
    fn shown(&self) -> Vec<(Group, &AgentCard)> {
        let mut rows: Vec<(Group, &AgentCard)> = self
            .cards
            .iter()
            .map(|card| (Group::of(card, self.now), card))
            .filter(|(group, _)| !(self.folded && *group == Group::Ready))
            .collect();
        rows.sort_by(|a, b| {
            (a.0 as u8, std::cmp::Reverse(a.1.updated))
                .cmp(&(b.0 as u8, std::cmp::Reverse(b.1.updated)))
        });
        rows
    }

    fn current(&self) -> Option<&AgentCard> {
        self.shown().get(self.selected).map(|(_, card)| *card)
    }

    /// The routines in the order of the screen: the next fire first, those with none last.
    fn planned_sorted(&self) -> Vec<&PlannedCard> {
        let mut rows: Vec<&PlannedCard> = self.planned.iter().collect();
        rows.sort_by_key(|card| card.next.unwrap_or(u64::MAX));
        rows
    }

    pub fn set_planned(&mut self, planned: Vec<PlannedCard>) {
        self.planned = planned;
        self.planned_selected = self
            .planned_selected
            .min(self.planned.len().saturating_sub(1));
        self.on_planned &= !self.planned.is_empty();
    }

    pub fn set_cards(&mut self, cards: Vec<AgentCard>, now: u64) {
        self.cards = cards;
        self.now = now;
        self.selected = self.selected.min(self.shown().len().saturating_sub(1));
    }

    fn key(&mut self, key: KeyEvent) -> Step {
        if key.kind == KeyEventKind::Release {
            return Step::Stay;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'd'))
        {
            return Step::Quit;
        }
        if self.typing != Typing::No {
            return self.type_key(key.code);
        }
        if key.code == KeyCode::Tab && !self.planned.is_empty() {
            self.on_planned = !self.on_planned;
            return Step::Stay;
        }
        if self.on_planned {
            return self.planned_key(key.code);
        }
        let count = self.shown().len();
        let id = self.current().map(|card| card.id.clone());
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Step::Quit,
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(count.saturating_sub(1))
            }
            KeyCode::Char('c') => self.folded = !self.folded,
            KeyCode::Char('n') => self.typing = Typing::New,
            KeyCode::Char('r') => {
                if let Some(id) = id {
                    self.typing = Typing::Reply(id);
                }
            }
            KeyCode::Enter => {
                return id.map_or(Step::Stay, |id| Step::Do(AgentsAction::Attach(id)));
            }
            KeyCode::Char('s') => {
                return id.map_or(Step::Stay, |id| Step::Do(AgentsAction::Stop(id)));
            }
            KeyCode::Char('d') => {
                return id.map_or(Step::Stay, |id| Step::Do(AgentsAction::Remove(id)));
            }
            _ => {}
        }
        Step::Stay
    }

    fn planned_key(&mut self, code: KeyCode) -> Step {
        let selected = self
            .planned_sorted()
            .get(self.planned_selected)
            .map(|card| (card.id.clone(), card.paused));
        let id = selected.as_ref().map(|(id, _)| id.clone());
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return Step::Quit,
            KeyCode::Up | KeyCode::Char('k') => {
                self.planned_selected = self.planned_selected.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.planned_selected =
                    (self.planned_selected + 1).min(self.planned.len().saturating_sub(1))
            }
            KeyCode::Enter => {
                return id.map_or(Step::Stay, |id| Step::Do(AgentsAction::RunRoutine(id)));
            }
            KeyCode::Char('d') => {
                return id.map_or(Step::Stay, |id| Step::Do(AgentsAction::RemoveRoutine(id)));
            }
            KeyCode::Char('p') => {
                return selected.map_or(Step::Stay, |(id, paused)| {
                    Step::Do(AgentsAction::PauseRoutine(id, !paused))
                });
            }
            _ => {}
        }
        Step::Stay
    }

    fn type_key(&mut self, code: KeyCode) -> Step {
        match code {
            KeyCode::Esc => {
                self.typing = Typing::No;
                self.input.clear();
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) => self.input.push(c),
            KeyCode::Enter => {
                let text = std::mem::take(&mut self.input);
                let typing = std::mem::replace(&mut self.typing, Typing::No);
                if text.trim().is_empty() {
                    return Step::Stay;
                }
                return Step::Do(match typing {
                    Typing::Reply(id) => AgentsAction::Reply(id, text),
                    _ => AgentsAction::New(text),
                });
            }
            _ => {}
        }
        Step::Stay
    }

    fn draw(&self, frame: &mut Frame<'_>, theme: &Theme) {
        let planned = self.planned_lines(theme);
        let [head, body, plan, foot] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Fill(1),
            Constraint::Length(planned.len() as u16),
            Constraint::Length(2),
        ])
        .areas(frame.area());
        frame.render_widget(Paragraph::new(planned), plan);
        let dim = Style::new().fg(theme.dim);
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "Agents",
                    Style::new().add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    self.remote.as_ref().map_or_else(
                        || "Sessions at work, even after you exit".to_owned(),
                        |host| format!("Sessions on {host}"),
                    ),
                    dim,
                )),
            ]),
            head,
        );
        let [list, preview] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
                .areas(body);
        frame.render_widget(Paragraph::new(self.list_lines(theme)), list);
        let tail = self
            .preview
            .lines()
            .rev()
            .take(usize::from(preview.height.saturating_sub(2)))
            .collect::<Vec<_>>();
        let text: Vec<Line<'_>> = tail.into_iter().rev().map(Line::from).collect();
        frame.render_widget(
            Paragraph::new(text).block(
                Block::new()
                    .borders(crate::spinner::panel_edges())
                    .border_type(BorderType::Rounded)
                    .border_style(dim),
            ),
            preview,
        );
        let line = match &self.typing {
            Typing::No if self.notice.is_empty() && self.on_planned => Line::from(Span::styled(
                "enter run now · p pause · d remove · tab sessions · q quit",
                dim,
            )),
            Typing::No if self.notice.is_empty() => Line::from(Span::styled(
                "enter attach · r reply · n new · s stop · d remove · c finished · q quit",
                dim,
            )),
            Typing::No => Line::from(Span::styled(self.notice.clone(), dim)),
            Typing::Reply(_) => Line::from(format!("Reply: {}", self.input)),
            Typing::New => Line::from(format!("New session (in a git worktree): {}", self.input)),
        };
        frame.render_widget(Paragraph::new(line), foot);
    }

    /// The block under the list: the next three fires of the routines of the project.
    fn planned_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        if self.planned.is_empty() {
            return Vec::new();
        }
        let mut lines = vec![Line::from(Span::styled(
            "Scheduled (tab)",
            Style::new().fg(theme.dim).add_modifier(Modifier::BOLD),
        ))];
        for (index, card) in self.planned_sorted().into_iter().take(3).enumerate() {
            let when = card.next.filter(|_| !card.paused).map_or(
                if card.paused { "paused" } else { "never" }.to_owned(),
                |at| {
                    let left = at.saturating_sub(self.now);
                    match left {
                        0..=3_599 => format!("in {} min", left / 60),
                        3_600..=86_399 => format!("in {} h", left / 3_600),
                        _ => format!("in {} d", left / DAY),
                    }
                },
            );
            let mut style = Style::new();
            if self.on_planned && index == self.planned_selected {
                style = style.bg(theme.selection);
            }
            lines.push(Line::from(Span::styled(
                format!("  {when}  {}  ({})", card.label, card.cron),
                style,
            )));
        }
        lines
    }

    fn list_lines(&self, theme: &Theme) -> Vec<Line<'static>> {
        let rows = self.shown();
        let folded = self.cards.len() - rows.len();
        let mut lines = Vec::new();
        let mut last = None;
        for (index, (group, card)) in rows.iter().enumerate() {
            if last != Some(*group) {
                last = Some(*group);
                lines.push(Line::from(Span::styled(
                    group.heading(),
                    Style::new().fg(theme.dim).add_modifier(Modifier::BOLD),
                )));
            }
            let what = card.waiting_for.as_deref().unwrap_or(card.state.as_str());
            let mut style = Style::new();
            if index == self.selected {
                style = style.bg(theme.selection);
            }
            lines.push(Line::from(Span::styled(
                format!("  {}  {}", card.name, what),
                style,
            )));
        }
        if folded > 0 {
            lines.push(Line::from(Span::styled(
                format!("Ready for review ({folded}, c to show)"),
                Style::new().fg(theme.dim),
            )));
        }
        if lines.is_empty() {
            lines.push(Line::from("No session. n starts one."));
        }
        lines
    }
}

/// Puts the view up until the person quits, and gives the terminal back.
///
/// # Errors
/// The terminal cannot be set up, drawn on or read.
pub async fn run_agents(
    host: &mut impl AgentsHost,
    theme: Theme,
    now: impl Fn() -> u64,
) -> io::Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let mut view = AgentsView::new(now());
    view.remote = host.remote();
    let mut keys = Some(EventStream::new());
    let mut refresh = tokio::time::interval(REFRESH);
    loop {
        guard.terminal().draw(|frame| view.draw(frame, &theme))?;
        let step = tokio::select! {
            _ = refresh.tick() => {
                view.set_cards(host.list().await, now());
                view.set_planned(host.planned().await);
                view.preview = match view.current().map(|card| card.id.clone()) {
                    Some(id) => host.preview(&id).await,
                    None => String::new(),
                };
                Step::Stay
            }
            input = async { keys.as_mut()?.next().await }, if keys.is_some() => match input {
                None => Step::Quit,
                Some(Ok(Input::Key(key))) => view.key(key),
                Some(Ok(_)) => Step::Stay,
                Some(Err(error)) => {
                    guard.restore();
                    return Err(error);
                }
            },
        };
        match step {
            Step::Stay => {}
            Step::Quit => break,
            Step::Do(action) => {
                let attach = matches!(action, AgentsAction::Attach(_));
                if attach {
                    keys = None;
                    terminal::suspend();
                }
                view.notice = host.act(action).await;
                if attach {
                    terminal::resume()?;
                    guard.terminal().clear()?;
                    keys = Some(EventStream::new());
                }
                view.set_cards(host.list().await, now());
            }
        }
    }
    guard.restore();
    Ok(())
}

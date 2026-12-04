//! The opt-in screen of Code Mode, before the session starts: Claude Code 2.1.330's "Code Mode
//! (experimental)" dialog, put up when `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE` asks for the mode and
//! its caveats were never accepted.

use std::io;

use crossterm::event::{Event as Input, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};

use crate::terminal::TerminalGuard;
use crate::theme::Theme;

/// The person's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeModeAnswer {
    TurnOn,
    StartWithout,
    /// Ctrl+C: the person leaves without starting.
    Quit,
}

const TITLE: &str = "Code Mode (experimental)";
const BODY: [&str; 4] = [
    "In Code Mode, Claude works by writing and running JavaScript that calls its tools, instead of \
     calling them one at a time.",
    "This is an early experiment. It can behave differently from normal Claude Code, and it may \
     change or be removed in any release. Remote Control, Claude in Chrome and computer use are \
     off in Code Mode.",
    "A session that you start in Code Mode can be resumed only with Code Mode on. If you turn Code \
     Mode off, turn it on again to resume the session. Where Code Mode isn't available, the \
     session can't be resumed: cloud sessions and the Claude apps can't continue it, and older \
     versions of Claude Code may open it but not work properly in it.",
    "Sessions start in the same permission mode as without Code Mode, which can be auto mode where \
     it's available. In auto mode, the safety check reads each piece of JavaScript once, before it \
     runs. It doesn't check each tool call that the code then makes, so it can't see values that \
     the code works out as it runs.",
];
/// No comes first and holds the cursor, as in Claude Code.
const CHOICES: [&str; 2] = ["No, start without it", "Yes, turn on Code Mode"];
const FEEDBACK: &str = "Tell us how it goes with /feedback";
const KEYS: &str = "Enter to confirm · Esc to start without it";

fn draw(frame: &mut Frame<'_>, theme: &Theme, cursor: usize) {
    let warn = Style::default().fg(theme.warn);
    let block = Block::new()
        .borders(crate::spinner::panel_edges())
        .border_type(BorderType::Rounded)
        .border_style(warn)
        .title(Span::styled(TITLE, warn.add_modifier(Modifier::BOLD)));
    let inner = block.inner(frame.area());
    frame.render_widget(block, frame.area());
    let mut body = Vec::new();
    for (index, text) in BODY.iter().enumerate() {
        let style = match index {
            2 => Style::default().add_modifier(Modifier::BOLD),
            _ => Style::default(),
        };
        body.push(Line::styled(*text, style));
        body.push(Line::default());
    }
    let mut foot: Vec<Line<'static>> = CHOICES
        .iter()
        .enumerate()
        .map(|(index, choice)| match index == cursor {
            true => Line::from(vec![
                Span::styled("❯ ", Style::default().fg(theme.accent)),
                Span::raw(*choice),
            ]),
            false => Line::raw(format!("  {choice}")),
        })
        .collect();
    let dim = Style::default().fg(theme.dim);
    foot.push(Line::default());
    foot.push(Line::styled(FEEDBACK, dim));
    foot.push(Line::styled(KEYS, dim));
    let [body_area, choices] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(u16::try_from(foot.len()).unwrap_or(u16::MAX)),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(body).wrap(Wrap { trim: false }), body_area);
    frame.render_widget(Paragraph::new(foot), choices);
}

/// Puts the Code Mode screen up until the person answers, and gives the terminal back.
///
/// # Errors
/// The terminal cannot be set up, drawn on or read.
pub async fn ask_code_mode(theme: Theme) -> io::Result<CodeModeAnswer> {
    let mut guard = TerminalGuard::enter()?;
    let mut cursor = 0;
    let mut keys = EventStream::new();
    let answer = loop {
        guard.terminal().draw(|frame| draw(frame, &theme, cursor))?;
        let Some(input) = keys.next().await else {
            break CodeModeAnswer::Quit;
        };
        let Input::Key(key) = input? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c' | 'd') if control => break CodeModeAnswer::Quit,
            KeyCode::Up | KeyCode::Char('k') => cursor = 0,
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => cursor = 1,
            KeyCode::Esc => break CodeModeAnswer::StartWithout,
            KeyCode::Enter => {
                break match cursor {
                    0 => CodeModeAnswer::StartWithout,
                    _ => CodeModeAnswer::TurnOn,
                };
            }
            _ => {}
        }
    };
    guard.restore();
    Ok(answer)
}

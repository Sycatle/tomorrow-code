//! The side panel (Ctrl+\), open by itself from 180 columns on: the files the session changed,
//! the plan, the team, the context and the account's windows, beside the conversation. While it
//! shows, the pile over the input does not.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tmrw_core::StepState;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::view::clean;
use crate::words;
use crate::wrap;

/// The width of the terminal from which the panel opens by itself.
pub(crate) const OPEN_FROM: u16 = 180;

/// The columns the panel takes, its border included.
pub(crate) const WIDTH: u16 = 42;

/// The rows of the panel, `width` columns wide.
pub(crate) fn rows(app: &App, width: usize) -> Vec<Line<'static>> {
    let theme = app.theme();
    let lang = app.lang();
    let dim = Style::new().fg(theme.dim);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let fit = |text: &str| wrap::truncate(text, width);
    let mut rows = Vec::new();
    let section = |rows: &mut Vec<Line<'static>>, title: &str| {
        if !rows.is_empty() {
            rows.push(Line::default());
        }
        rows.push(Line::styled(title.to_owned(), bold));
    };

    // A section shows once it has something: at rest, the context and the account only.
    let files = app.conversation().changed_files();
    if !files.is_empty() {
        section(&mut rows, words::side::files(lang));
    }
    for (path, (added, removed)) in files {
        let counts = format!("+{added} −{removed}");
        let room = width.saturating_sub(counts.width() + 1).max(1);
        let name = wrap::truncate(&clean(path), room);
        let gap = width.saturating_sub(name.width() + counts.width());
        rows.push(Line::from(vec![
            Span::raw(name),
            Span::raw(" ".repeat(gap)),
            Span::styled(counts, dim),
        ]));
    }

    if !app.steps().is_empty() {
        section(&mut rows, words::side::plan(lang));
    }
    for step in app.steps() {
        let (mark, style) = match step.state() {
            StepState::Done if step.unverified() => ("? ", Style::new().fg(theme.warn)),
            StepState::Done => ("✓ ", dim),
            StepState::Running => ("◒ ", bold),
            StepState::Pending => ("☐ ", Style::new()),
        };
        let text = match step.unverified() {
            true => format!(
                "{mark}{} · {}",
                clean(step.text()),
                crate::narration::unverified(lang)
            ),
            false => format!("{mark}{}", clean(step.text())),
        };
        rows.push(Line::styled(fit(&text), style));
    }

    let team: Vec<(&str, &str)> = app.conversation().team().collect();
    if !team.is_empty() {
        section(&mut rows, words::side::team(lang));
        for (agent, task) in team {
            rows.push(Line::from(vec![
                Span::styled("● ", Style::new().fg(theme.working)),
                Span::raw(fit(&format!("{}  {}", clean(agent), clean(task)))),
            ]));
        }
    }

    section(&mut rows, words::side::context(lang));
    let mut model = clean(&app.header().model);
    if let Some(effort) = app.header().effort {
        model.push_str(&format!(" · {}", effort.as_str()));
    }
    rows.push(Line::raw(fit(&model)));
    if let Some(context) = app.context_gauge() {
        rows.push(Line::styled(
            fit(&format!("ctx {}%", context.percent())),
            dim,
        ));
    }
    if let Some(cost) = app.tree_cost()
        && let (Some(limit), Some(percent)) = (cost.limit_usd(), cost.percent())
    {
        rows.push(Line::styled(
            fit(&format!("${:.2}/${limit:.2} {percent}%", cost.spent_usd())),
            dim,
        ));
    }
    if !app.quota().is_empty() {
        section(&mut rows, words::side::account(lang));
        for pace in app.quota() {
            rows.push(Line::styled(
                fit(&format!(
                    "{} {}%",
                    pace.window().label(),
                    pace.used().percent()
                )),
                dim,
            ));
        }
    }
    rows
}

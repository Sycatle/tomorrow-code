//! Draws an [`App`] on a ratatui frame. Reads the state, changes only the scroll window.

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use tmrw_core::Topic;
use tmrw_provider::Usage;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Hint};
use crate::config_panel::{Emphasis, Screen};
use crate::conversation::{Entry, Level, ToolCall, ToolState, TurnSummary};
use crate::permission::{CallChoice, Choice, EnterChoice, InquiryChoice, PlanChoice};
use crate::shell::ShellOutput;
use crate::theme::Theme;
use crate::wrap;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const PROMPT: &str = "› ";
/// Rows the input grows to before it scrolls.
const MAX_INPUT_ROWS: usize = 8;
/// What the dialog says when the model asks to plan, in Claude Code's words.
const ENTER_PLAN: [&str; 7] = [
    "The model wants to enter plan mode to explore and design an implementation approach.",
    "In plan mode, the model will:",
    " · Explore the codebase thoroughly",
    " · Identify existing patterns",
    " · Design an implementation strategy",
    " · Present a plan for your approval",
    "No code changes will be made until you approve the plan.",
];

pub fn render(app: &mut App, frame: &mut Frame) {
    let area = frame.area();
    let width = area.width.saturating_sub(2) as usize;
    let (input_lines, cursor, max_rows) = if app.dialog().is_open() {
        let max_rows = (area.height as usize).saturating_sub(4).max(1);
        let (rows, cursor) = dialog_rows(app, width, max_rows);
        (rows, cursor, max_rows)
    } else {
        let (rows, cursor) = input_rows(app, width);
        (rows, Some(cursor), MAX_INPUT_ROWS)
    };
    let input_height = input_lines.len().clamp(1, max_rows) as u16 + 2;
    let [conversation, input, status] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(input_height),
        Constraint::Length(1),
    ])
    .areas(area);

    if app.welcome_panel().is_some() || app.config_panel().is_some() {
        draw_panel(app, frame, conversation);
    } else if app.pager().is_some() {
        draw_pager(app, frame, conversation);
    } else if app.picker().is_some() {
        draw_picker(app, frame, conversation);
    } else {
        draw_conversation(app, frame, conversation);
        draw_suggestions(app, frame, conversation);
    }
    draw_input(frame, input, input_lines, cursor, app.theme());
    frame.render_widget(
        Paragraph::new(status_line(app, status.width as usize)),
        status,
    );
}

fn draw_conversation(app: &mut App, frame: &mut Frame, area: Rect) {
    let height = area.height as usize;
    if app.conversation().is_empty() {
        let lines = welcome(app);
        let first = app.viewport_mut().fit(lines.len(), height);
        let shown: Vec<Line> = lines.into_iter().skip(first).take(height).collect();
        frame.render_widget(Paragraph::new(shown), area);
        return;
    }
    let width = area.width as usize;
    // The theme is fixed for the run: the cached lines never go stale for it.
    let theme = app.theme();
    let (conversation, cache, viewport) = app.render_parts();
    let mut starts = Vec::with_capacity(conversation.entries().len());
    let mut total = 0;
    for (at, entry) in conversation.entries().iter().enumerate() {
        starts.push(total);
        total += cache.fit(at, width, conversation.revision(at), || {
            entry_lines(entry, width, theme)
        });
    }
    let first = viewport.fit(total, height);
    let end = first + height;
    let mut shown: Vec<Line> = Vec::with_capacity(height);
    for (at, start) in starts.iter().enumerate() {
        let lines = cache.lines(at);
        if start + lines.len() <= first {
            continue;
        }
        if *start >= end {
            break;
        }
        let from = first.saturating_sub(*start);
        let to = lines.len().min(end - start);
        shown.extend_from_slice(&lines[from..to]);
    }
    frame.render_widget(Paragraph::new(shown), area);
}

/// The text of `/diff` over the conversation: a title row, then the lines, cut at the width.
/// A diff is coloured by what its lines are: added, removed, a hunk, a file.
fn draw_pager(app: &mut App, frame: &mut Frame, area: Rect) {
    let theme = app.theme();
    let Some(pager) = app.pager_mut() else {
        return;
    };
    let width = area.width as usize;
    let title = wrap::truncate(
        &format!(
            "{} · ↑↓ PgUp PgDn scroll · q or Esc closes",
            clean(pager.title())
        ),
        width,
    );
    let mut rows = vec![Line::from(Span::styled(
        title,
        Style::new().add_modifier(Modifier::BOLD),
    ))];
    let height = (area.height as usize).saturating_sub(1);
    rows.extend(pager.fit(height).iter().map(|line| {
        let style = match line.as_bytes() {
            [b'+', b'+', b'+', ..] | [b'-', b'-', b'-', ..] => {
                Style::new().add_modifier(Modifier::BOLD)
            }
            [b'+', ..] => Style::new().fg(theme.ok),
            [b'-', ..] => Style::new().fg(theme.error),
            [b'@', b'@', ..] => Style::new().fg(theme.accent),
            [b'd', b'i', b'f', b'f', ..] => Style::new().add_modifier(Modifier::BOLD),
            _ => Style::new(),
        };
        Line::from(Span::styled(wrap::truncate(&clean(line), width), style))
    }));
    frame.render_widget(Paragraph::new(rows), area);
}

/// The list of `/model` or `/resume` over the conversation: a title row, what is typed to narrow
/// it, then the rows that fit, the one under the cursor reversed.
fn draw_picker(app: &mut App, frame: &mut Frame, area: Rect) {
    let theme = app.theme();
    let Some(picker) = app.picker_mut() else {
        return;
    };
    let width = area.width as usize;
    let title = wrap::truncate(
        &format!(
            "{} · ↑↓ move · Enter chooses · Esc closes",
            clean(picker.title())
        ),
        width,
    );
    let mut rows = vec![
        Line::from(Span::styled(
            title,
            Style::new().add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::raw(PROMPT),
            Span::raw(clean(picker.filter())),
            Span::styled("▏", Style::new().fg(theme.dim)),
        ]),
    ];
    if picker.is_empty() {
        rows.push(dim("  No match", theme));
    }
    let height = (area.height as usize).saturating_sub(rows.len());
    for (item, selected) in picker.window(height) {
        let mark = if item.current { "● " } else { "  " };
        let detail = if item.detail.is_empty() {
            String::new()
        } else {
            format!("  {}", clean(&item.detail))
        };
        let text = wrap::truncate(&format!("{mark}{}{detail}", clean(&item.label)), width);
        let style = if selected {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        rows.push(Line::from(Span::styled(text, style)));
    }
    frame.render_widget(Paragraph::new(rows), area);
}

/// The suggestions over the bottom of the conversation, right above the input.
fn draw_suggestions(app: &App, frame: &mut Frame, area: Rect) {
    let Some(suggestions) = app.suggestions() else {
        return;
    };
    let items = suggestions.items();
    let height = (items.len() as u16).min(area.height);
    if height == 0 {
        return;
    }
    let theme = app.theme();
    let list = Rect::new(area.x, area.bottom() - height, area.width, height);
    let label_width = items
        .iter()
        .map(|item| item.label.width())
        .max()
        .unwrap_or(0);
    let width = list.width as usize;
    let rows: Vec<Line> = items
        .iter()
        .enumerate()
        .map(|(at, item)| {
            let padding = " ".repeat(label_width - item.label.width());
            let detail = if item.detail.is_empty() {
                String::new()
            } else {
                format!("  {}", clean(&item.detail))
            };
            let text = wrap::truncate(&format!("  {}{padding}{detail}", clean(&item.label)), width);
            let style = if at == suggestions.selected() {
                Style::new().add_modifier(Modifier::REVERSED)
            } else {
                Style::new().fg(theme.hint)
            };
            Line::from(Span::styled(text, style))
        })
        .collect();
    frame.render_widget(Clear, list);
    frame.render_widget(Paragraph::new(rows), list);
}

/// The screen of the first launch or the settings, over the conversation.
fn draw_panel(app: &App, frame: &mut Frame, area: Rect) {
    let theme = app.theme();
    if let Some(greeting) = app.welcome_panel() {
        draw_screen(&greeting.screen(), theme, frame, area);
    } else if let Some(config) = app.config_panel() {
        draw_screen(&config.screen(), theme, frame, area);
    }
}

/// A title row with the keys, then the lines of the screen, scrolled so that the one in focus
/// shows.
fn draw_screen(screen: &Screen, theme: Theme, frame: &mut Frame, area: Rect) {
    let width = area.width as usize;
    let title = wrap::truncate(&format!("{} · {}", screen.title, screen.keys), width);
    let mut rows = vec![Line::from(Span::styled(
        title,
        Style::new().add_modifier(Modifier::BOLD),
    ))];
    let height = (area.height as usize).saturating_sub(1);
    let first = (screen.focus + 1).saturating_sub(height);
    rows.extend(
        screen
            .lines
            .iter()
            .skip(first)
            .take(height)
            .map(|(text, emphasis)| {
                let style = match emphasis {
                    Emphasis::Plain => Style::new(),
                    Emphasis::Heading => Style::new().add_modifier(Modifier::BOLD),
                    Emphasis::Selected => Style::new().add_modifier(Modifier::REVERSED),
                    Emphasis::Dim => Style::new().fg(theme.dim),
                    Emphasis::Error => Style::new().fg(theme.error),
                };
                Line::from(Span::styled(wrap::truncate(&clean(text), width), style))
            }),
    );
    frame.render_widget(Paragraph::new(rows), area);
}

fn welcome(app: &App) -> Vec<Line<'static>> {
    let header = app.header();
    let theme = app.theme();
    vec![
        Line::from(""),
        Line::from(Span::styled(
            "  tmrw",
            Style::new().add_modifier(Modifier::BOLD),
        )),
        Line::from(format!("  {} · {}", header.model, header.cwd)),
        Line::from(""),
        dim(
            "  Enter sends · Shift+Enter or Alt+Enter adds a line · Esc interrupts · Ctrl+C twice quits",
            theme,
        ),
        dim(
            "  Shift+Tab changes the permission mode: default, acceptEdits, plan",
            theme,
        ),
        dim(
            "  / commands (/help) · @ mentions a file · ! runs a shell command · Ctrl+V pastes an image",
            theme,
        ),
    ]
}

/// The most rows of a `!` command's output the conversation shows.
const COMMAND_ROWS: usize = 30;

/// The rows of one entry, with the blank row that separates it from the next.
fn entry_lines(entry: &Entry, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    match entry {
        Entry::User(text) => lines.extend(block(text, width, "› ", Style::new().bold())),
        Entry::Assistant(text) => lines.extend(block(text, width, "  ", Style::new())),
        Entry::Thinking { chars } => {
            lines.push(dim(format!("  ✻ thinking ({chars} characters)"), theme));
        }
        Entry::Tool(call) => lines.extend(tool_lines(call, width, theme)),
        Entry::Notice { level, text } => {
            lines.extend(block(text, width, "  ", notice_style(*level, theme)));
        }
        Entry::TurnEnd(summary) => lines.push(dim(turn_summary(summary), theme)),
        Entry::Chapter {
            chapter,
            tokens_before,
            tokens_after,
            opaque,
        } => {
            let mut text = format!(
                "  ── Continued from the summary, chapter {chapter}: {tokens_before} tokens down \
                 to {tokens_after}"
            );
            if *opaque {
                text.push_str(" · summary not displayable");
            }
            text.push_str(" · ctrl+f for the full history");
            lines.push(dim(text, theme));
        }
        Entry::Command { command, output } => {
            lines.extend(command_lines(command, output.as_ref(), width, theme));
        }
    }
    if !matches!(entry, Entry::Tool(_) | Entry::Thinking { .. }) {
        lines.push(Line::from(""));
    }
    lines
}

/// A `!` command and what it printed: the command in bold after `!`, then the output under it,
/// cut after [`COMMAND_ROWS`] rows, in the colour of the failure when the command failed.
fn command_lines(
    command: &str,
    output: Option<&ShellOutput>,
    width: usize,
    theme: Theme,
) -> Vec<Line<'static>> {
    let mut lines = block(command, width, "! ", Style::new().bold());
    let Some(output) = output else {
        lines.push(dim("    running…", theme));
        return lines;
    };
    let style = if output.ok {
        Style::new()
    } else {
        Style::new().fg(theme.error)
    };
    let text = output.text.trim_end();
    if text.is_empty() {
        lines.push(dim("    (no output)", theme));
        return lines;
    }
    let rows = block(text, width, "    ", style);
    let total = rows.len();
    lines.extend(rows.into_iter().take(COMMAND_ROWS));
    if total > COMMAND_ROWS {
        lines.push(dim(
            format!("    … {} more rows", total - COMMAND_ROWS),
            theme,
        ));
    }
    lines
}

/// `text` wrapped to the width, the first row after `lead` and the others under it.
fn block(text: &str, width: usize, lead: &str, style: Style) -> Vec<Line<'static>> {
    let indent = " ".repeat(lead.width());
    let inner = width.saturating_sub(lead.width()).max(1);
    text.lines()
        .flat_map(|line| wrap::words(&clean(line), inner))
        .enumerate()
        .map(|(row, text)| {
            let lead = if row == 0 { lead } else { &indent };
            Line::from(vec![
                Span::styled(lead.to_owned(), style),
                Span::styled(text, style),
            ])
        })
        .collect()
}

fn tool_lines(call: &ToolCall, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let (mark, color) = match call.state() {
        ToolState::Running => ("⏺", theme.warn),
        ToolState::Done(_) => ("⏺", theme.ok),
        ToolState::Failed(_) | ToolState::Denied(_) => ("⏺", theme.error),
        ToolState::Cancelled => ("⏺", theme.dim),
    };
    let head = format!("{}({})", call.name(), clean(call.summary()));
    let tail = match call.state() {
        ToolState::Running => String::new(),
        ToolState::Done(text) => format!(" — {text}"),
        ToolState::Failed(text) => format!(" — error: {text}"),
        ToolState::Denied(_) => " — denied".to_owned(),
        ToolState::Cancelled => " — cancelled".to_owned(),
    };
    let text = wrap::truncate(&format!("{head}{tail}"), width.saturating_sub(4));
    let mut lines = vec![Line::from(vec![
        Span::raw("  "),
        Span::styled(mark, Style::new().fg(color)),
        Span::raw(format!(" {text}")),
    ])];
    if let ToolState::Denied(reason) = call.state() {
        let style = Style::new().fg(theme.error);
        lines.extend(block(&clean(reason), width, "    ⎿ ", style));
    }
    lines
}

fn turn_summary(summary: &TurnSummary) -> String {
    let Usage {
        input_tokens,
        output_tokens,
        ..
    } = summary.usage;
    let mut text = format!(
        "  ── {} in · {} out",
        tokens(input_tokens),
        tokens(output_tokens)
    );
    if let Some(cost) = summary.cost {
        text.push_str(&format!(" · ${cost:.4}"));
    }
    if let Some(elapsed) = summary.elapsed.filter(|d| *d >= Duration::from_secs(1)) {
        text.push_str(&format!(" · {}s", elapsed.as_secs()));
    }
    text
}

fn tokens(count: u64) -> String {
    if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

/// The rows of the input, with the prompt, and where the cursor is among them.
fn input_rows(app: &App, width: usize) -> (Vec<Line<'static>>, (usize, usize)) {
    let lead = PROMPT.width();
    let inner = width.saturating_sub(lead).max(1);
    let composer = app.composer();
    let (cursor_line, cursor_col) = composer.cursor();
    let mut rows = Vec::new();
    let mut cursor = (0, lead);
    for (index, line) in composer.lines().iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        for range in wrap::chunks(line, inner) {
            let first = index == 0 && rows.is_empty();
            let prefix = if first { PROMPT } else { "  " };
            if index == cursor_line && (range.start..=range.end).contains(&cursor_col) {
                let before: String = chars[range.start..cursor_col].iter().collect();
                cursor = (rows.len(), lead + before.width());
            }
            let text: String = chars[range.clone()].iter().collect();
            rows.push(Line::from(vec![Span::raw(prefix), Span::raw(text)]));
        }
    }
    (rows, cursor)
}

/// The rows of the permission question in front, at most `height`, and where the cursor is when
/// the user types what to do instead. The title and the choices always show: a plan gets the rows
/// left between them, and scrolls.
fn dialog_rows(
    app: &App,
    width: usize,
    height: usize,
) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
    let dialog = app.dialog();
    let theme = app.theme();
    let Some(question) = dialog.question() else {
        return (Vec::new(), None);
    };
    if dialog.inquiry().is_some() {
        return inquiry_rows(app, width);
    }
    let (place, total) = dialog.position();
    let topic = &question.topic;
    let mut title = match topic {
        Topic::Call { .. } => question.tool.clone(),
        Topic::EnterPlan => "Enter plan mode?".to_owned(),
        Topic::ExitPlan { .. } => "Ready to code?".to_owned(),
        Topic::Inquiry(_) => question.tool.clone(),
    };
    if let Some(agent) = &question.agent {
        title.push_str(&format!(" · asked by the {agent} agent"));
    }
    if total > 1 {
        title.push_str(&format!(" · {place} of {total}"));
    }
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let full = width.max(1);
    let inner = width.saturating_sub(2).max(1);
    let line = |text: &str| wrap::truncate(&format!("  {text}"), full);
    let title = Line::from(Span::styled(
        wrap::truncate(&clean(&title), full),
        bold.fg(theme.warn),
    ));
    // What follows the body: the choices, then what to type or the keys.
    let mut tail = Vec::new();
    for (at, choice) in dialog.choices().into_iter().enumerate() {
        let label = match choice {
            Choice::Call(CallChoice::Yes) => "Yes".to_owned(),
            Choice::Call(CallChoice::Always) => always_label(
                match topic {
                    Topic::Call { rule, .. } => rule.as_deref().unwrap_or_default(),
                    _ => "",
                },
                &app.header().cwd,
            ),
            Choice::Call(CallChoice::No) => "No, and tell tmrw what to do differently".to_owned(),
            Choice::EnterPlan(EnterChoice::Enter) => "Yes, enter plan mode".to_owned(),
            Choice::EnterPlan(EnterChoice::Decline) => "No, start implementing now".to_owned(),
            Choice::ExitPlan(PlanChoice::AcceptEdits) => "Yes, auto-accept edits".to_owned(),
            Choice::ExitPlan(PlanChoice::Manual) => "Yes, manually approve edits".to_owned(),
            Choice::ExitPlan(PlanChoice::KeepPlanning) => "No, keep planning".to_owned(),
            Choice::Inquiry(_) => continue,
        };
        let (mark, style) = match at == dialog.selected() {
            true => ("❯", Style::new().fg(theme.accent)),
            false => (" ", Style::new()),
        };
        tail.push(Line::from(Span::styled(
            wrap::truncate(&format!("{mark} {}. {label}", at + 1), full),
            style,
        )));
    }
    let mut cursor = None;
    if let Some(instruction) = dialog.instruction() {
        let lead = match topic {
            Topic::ExitPlan { .. } => "  Tell tmrw what to change: ",
            _ => "  Tell tmrw what to do instead: ",
        };
        let typed = wrap::truncate(instruction, width.saturating_sub(lead.width() + 1).max(1));
        cursor = Some((tail.len(), lead.width() + typed.width()));
        tail.push(Line::from(format!("{lead}{typed}")));
        tail.push(dim("  Enter sends · Esc refuses without a word", theme));
    } else if matches!(topic, Topic::ExitPlan { .. }) {
        tail.push(dim(
            "  ↑/↓ or a number choose · Enter confirms · PgUp/PgDn scroll the plan · Esc keeps \
             planning",
            theme,
        ));
    } else {
        tail.push(dim("  ↑/↓ choose · Enter confirms · Esc says no", theme));
    }
    let mut body = Vec::new();
    match topic {
        Topic::Call {
            summary, reason, ..
        } => {
            body.extend(
                wrap::words(&clean(summary), inner)
                    .into_iter()
                    .take(3)
                    .map(|text| Line::from(format!("  {text}"))),
            );
            body.push(dim(line(&clean(reason)), theme));
        }
        Topic::EnterPlan => body.extend(ENTER_PLAN.iter().map(|text| dim(line(text), theme))),
        Topic::ExitPlan { plan, file } => {
            let lead = dim(
                line(
                    "The model has written up a plan and is ready to execute. Would you like to \
                     proceed?",
                ),
                theme,
            );
            // The rows the plan has: what the title, the two lines around it and the tail leave.
            let room = height.saturating_sub(tail.len() + 4).max(1);
            body.push(Line::from(line("Here is the plan:")));
            body.extend(plan_rows(
                plan.as_deref(),
                file.as_deref(),
                inner,
                room,
                dialog.scroll(),
            ));
            body.push(lead);
        }
        // Shown by `inquiry_rows`.
        Topic::Inquiry(_) => {}
    }
    let mut rows = vec![title];
    rows.extend(body);
    let offset = rows.len();
    rows.extend(tail);
    (rows, cursor.map(|(row, col)| (row + offset, col)))
}

/// At most `room` rows of the plan, wrapped to `width`, from row `scroll`. When the plan has
/// more, the last row says how many and where the plan file is.
fn plan_rows(
    plan: Option<&str>,
    file: Option<&str>,
    width: usize,
    room: usize,
    scroll: usize,
) -> Vec<Line<'static>> {
    let Some(plan) = plan else {
        return vec![Line::from(
            "  No plan found. Please write your plan to the plan file first.",
        )];
    };
    let wrapped = plan
        .lines()
        .map(clean)
        .flat_map(|line| match line.is_empty() {
            true => vec![String::new()],
            false => wrap::words(&line, width),
        })
        .collect::<Vec<_>>();
    let mut shown = match wrapped.len() > room {
        // Keep a row to say what is not shown.
        true => {
            let window = room.saturating_sub(1).max(1);
            let start = scroll.min(wrapped.len().saturating_sub(window));
            let rest = wrapped.len() - start - window.min(wrapped.len() - start);
            let mut shown = wrapped[start..start + window.min(wrapped.len() - start)].to_vec();
            if rest > 0 || start > 0 {
                let place = file.map_or_else(|| "the plan file".to_owned(), clean);
                shown.push(match rest {
                    0 => format!("… {start} lines above · {place}"),
                    rest => format!("… {rest} more lines in {place}"),
                });
            }
            shown
        }
        false => wrapped,
    };
    shown.truncate(room.max(1));
    shown
        .into_iter()
        .map(|text| Line::from(format!("  {text}")))
        .collect()
}

/// The rows of the question of an inquiry shown: its header and place, the question, the options
/// with their descriptions (checked or not when several may be picked), the answer of one's own
/// and, then, the text being typed.
fn inquiry_rows(app: &App, width: usize) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
    let dialog = app.dialog();
    let theme = app.theme();
    let Some((question, place, count)) = dialog.inquiry() else {
        return (Vec::new(), None);
    };
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut title = format!("[{}]", clean(&question.header));
    if count > 1 {
        title.push_str(&format!(" · {place} of {count}"));
    }
    if let Some(agent) = dialog.question().and_then(|asked| asked.agent.as_ref()) {
        title.push_str(&format!(" · asked by the {} agent", clean(agent)));
    }
    let (_, waiting) = dialog.position();
    if waiting > 1 {
        title.push_str(&format!(" · {} more waiting", waiting - 1));
    }
    let mut rows = vec![Line::from(Span::styled(
        wrap::truncate(&title, width.max(1)),
        bold.fg(theme.accent),
    ))];
    rows.extend(
        wrap::words(&clean(&question.question), width.saturating_sub(2).max(1))
            .into_iter()
            .map(|text| Line::from(Span::styled(format!("  {text}"), bold))),
    );
    for (at, choice) in dialog.choices().into_iter().enumerate() {
        let label = match choice {
            Choice::Inquiry(InquiryChoice::Pick(option)) => {
                let option = &question.options[option];
                let check = match (question.multi_select, dialog.is_checked(at)) {
                    (false, _) => "",
                    (true, true) => "[x] ",
                    (true, false) => "[ ] ",
                };
                format!(
                    "{check}{} · {}",
                    clean(&option.label),
                    clean(&option.description)
                )
            }
            Choice::Inquiry(InquiryChoice::Other) => "Other: type your own answer".to_owned(),
            Choice::Inquiry(InquiryChoice::Done) => "Send the options checked".to_owned(),
            _ => continue,
        };
        let (mark, style) = match at == dialog.selected() {
            true => ("❯", Style::new().fg(theme.accent)),
            false => (" ", Style::new()),
        };
        rows.push(Line::from(Span::styled(
            wrap::truncate(&format!("{mark} {}. {label}", at + 1), width.max(1)),
            style,
        )));
    }
    let mut cursor = None;
    if let Some(text) = dialog.instruction() {
        let lead = "  Your answer: ";
        let tail = wrap::truncate(text, width.saturating_sub(lead.width() + 1).max(1));
        cursor = Some((rows.len(), lead.width() + tail.width()));
        rows.push(Line::from(format!("{lead}{tail}")));
        rows.push(dim(
            "  Enter sends · Esc leaves the questions unanswered",
            theme,
        ));
    } else if question.multi_select {
        rows.push(dim(
            "  ↑/↓ choose · Enter checks or sends · Esc leaves the questions unanswered",
            theme,
        ));
    } else {
        rows.push(dim(
            "  ↑/↓ choose · Enter answers · Esc leaves the questions unanswered",
            theme,
        ));
    }
    (rows, cursor)
}

fn draw_input(
    frame: &mut Frame,
    area: Rect,
    rows: Vec<Line<'static>>,
    cursor: Option<(usize, usize)>,
    theme: Theme,
) {
    let visible = area.height.saturating_sub(2) as usize;
    // Keep the cursor row on screen when the input is taller than its box; without a cursor, the
    // end of the rows.
    let anchor = cursor.map_or(rows.len().saturating_sub(1), |(row, _)| row);
    let first = (anchor + 1).saturating_sub(visible.max(1));
    let shown: Vec<Line> = rows.into_iter().skip(first).collect();
    let block = Block::new()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::new().fg(theme.dim));
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new(shown).block(block), area);
    if let Some((row, col)) = cursor {
        frame.set_cursor_position(Position::new(
            inner.x + (col as u16).min(inner.width.saturating_sub(1)),
            inner.y + (row - first) as u16,
        ));
    }
}

fn status_line(app: &App, width: usize) -> Line<'static> {
    let theme = app.theme();
    let header = app.header();
    let model = match header.effort {
        Some(effort) => format!("{} · {}", header.model, effort.as_str()),
        None => header.model.clone(),
    };
    let mut left = format!(
        "{} · {} · {}",
        model,
        header.permission_mode,
        header.session_id.chars().take(8).collect::<String>()
    );
    if let Some(elapsed) = app.elapsed() {
        let spinner = SPINNER[app.frame() % SPINNER.len()];
        let mode = &header.permission_mode;
        left = if app.dialog().is_open() {
            format!("{spinner} waiting for your answer · Esc says no · {mode}")
        } else {
            format!(
                "{spinner} working {}s · Esc to interrupt · {mode}",
                elapsed.as_secs()
            )
        };
    } else if let Some(status) = app.status() {
        left = format!("{left} · {status}");
    }
    let hint = match app.hint() {
        Some(Hint::QuitArmed) => Some("Press Ctrl+C again to quit"),
        Some(Hint::TurnRunning) => Some("A turn is running: wait for it or press Esc"),
        Some(Hint::FilesBusy) => Some("The files are being read: wait for /undo or /diff"),
        Some(Hint::ShellRunning) => Some("A ! command is running: wait for it or press Esc"),
        None => None,
    };
    let right = status_right(app);
    let budget = width.saturating_sub(right.width() + 1);
    let left: Vec<Span<'static>> = match (app.elapsed(), hint, app.status_text()) {
        // What the user's status line printed replaces the session's summary while nothing else
        // has something to say.
        (None, None, Some(text)) => text.spans(budget),
        _ => {
            let middle = hint.map_or(String::new(), |hint| format!("  {hint}"));
            let text = format!("{left}{middle}");
            let text = if text.width() + right.width() > width {
                wrap::truncate(&text, budget)
            } else {
                text
            };
            let color = if hint.is_some() {
                theme.warn
            } else {
                theme.dim
            };
            vec![Span::styled(text, Style::new().fg(color))]
        }
    };
    let used: usize = left.iter().map(|span| span.content.width()).sum();
    let gap = width.saturating_sub(used + right.width());
    let mut spans = left;
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(Span::styled(right, Style::new().fg(theme.dim)));
    Line::from(spans)
}

/// The right of the status row: how full the window is, what the session used, what it cost.
fn status_right(app: &App) -> String {
    let (usage, cost) = app.totals();
    let mut right = format!(
        "{} in · {} out",
        tokens(usage.input_tokens),
        tokens(usage.output_tokens)
    );
    if let Some(cost) = cost.filter(|cost| *cost > 0.0) {
        right.push_str(&format!(" · ${cost:.4}"));
    }
    let context = app.context();
    if context.used() > 0 {
        let used = tokens(context.used());
        let share = match (context.window(), context.percent()) {
            (Some(window), Some(percent)) => format!("ctx {used}/{} ({percent}%)", tokens(window)),
            _ => format!("ctx {used}"),
        };
        right = format!("{share} · {right}");
    }
    right
}

fn dim(text: impl Into<String>, theme: Theme) -> Line<'static> {
    Line::from(Span::styled(text.into(), Style::new().fg(theme.dim)))
}

fn notice_style(level: Level, theme: Theme) -> Style {
    match level {
        Level::Info => Style::new().fg(theme.dim),
        Level::Warning => Style::new().fg(theme.warn),
        Level::Error => Style::new().fg(theme.error),
    }
}

/// The choice that saves `rule` in the local settings, worded as Claude Code: a Bash prefix rule
/// names its commands and the folder it holds for, any other rule is shown as written.
fn always_label(rule: &str, cwd: &str) -> String {
    let prefix = rule
        .strip_prefix("Bash(")
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|content| {
            content
                .strip_suffix(":*")
                .or_else(|| content.strip_suffix(" *"))
        })
        .filter(|prefix| !prefix.trim().is_empty() && !prefix.contains('*'));
    match prefix {
        Some(prefix) => format!(
            "Yes, and don't ask again for {} commands in {}",
            clean(prefix),
            clean(&home_relative(cwd))
        ),
        None => format!("Yes, and don't ask again for {}", clean(rule)),
    }
}

/// `cwd` with the home folder written `~`, as Claude Code shows it.
fn home_relative(cwd: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let home = home.trim_end_matches('/');
    match cwd.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => cwd.to_owned(),
    }
}

/// Text from the model or a tool may hold escape sequences: drawn as they are they would move the
/// cursor or recolour the screen. A tab becomes spaces for the same reason as in the input.
fn clean(line: &str) -> String {
    line.chars()
        .filter_map(|ch| match ch {
            '\t' => Some(' '),
            ch if ch.is_control() => None,
            ch => Some(ch),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tmrw_core::{Event, Question, SessionId};
    use tmrw_provider::{ContentBlock, Message, Role, StopReason, ToolContent};

    use super::*;
    use crate::app::{Action, Header, Update};
    use crate::permission::PermissionControl;

    fn app() -> App {
        App::new(Header {
            model: "claude-sonnet-4-5".into(),
            session_id: "0123456789abcdef".into(),
            permission_mode: "default".into(),
            cwd: "/work".into(),
            effort: None,
        })
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(app, frame)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn session() -> SessionId {
        SessionId("s".into())
    }

    fn text(text: &str) -> Event {
        Event::TextDelta {
            session_id: session(),
            text: text.into(),
        }
    }

    fn tool_call(id: &str, name: &str, input: serde_json::Value) -> Event {
        Event::ToolCall {
            session_id: session(),
            id: id.into(),
            name: name.into(),
            input,
        }
    }

    fn tool_result(id: &str, output: &str, is_error: bool) -> Event {
        Event::ToolResult {
            session_id: session(),
            id: id.into(),
            content: ToolContent::Text(output.into()),
            is_error,
            denied: false,
        }
    }

    fn refusal(id: &str, reason: &str) -> Event {
        Event::ToolResult {
            session_id: session(),
            id: id.into(),
            content: ToolContent::Text(reason.into()),
            is_error: true,
            denied: true,
        }
    }

    #[test]
    fn the_choice_to_keep_a_rule_is_worded_as_in_claude_code() {
        assert_eq!(
            always_label("Bash(npm run:*)", "/srv/app"),
            "Yes, and don't ask again for npm run commands in /srv/app"
        );
        assert_eq!(
            always_label("Bash(git push *)", "/srv/app"),
            "Yes, and don't ask again for git push commands in /srv/app"
        );
        assert_eq!(
            always_label("WebFetch(domain:docs.rs)", "/srv/app"),
            "Yes, and don't ask again for WebFetch(domain:docs.rs)"
        );
        assert_eq!(
            always_label("Bash(npm run build)", "/srv/app"),
            "Yes, and don't ask again for Bash(npm run build)"
        );
    }

    #[test]
    fn an_empty_conversation_shows_the_welcome_and_the_status() {
        let mut app = app();

        let screen = screen(&mut app, 100, 12);

        assert!(screen.contains("tmrw"), "{screen}");
        assert!(screen.contains("claude-sonnet-4-5 · /work"), "{screen}");
        assert!(screen.contains("default · 01234567"), "{screen}");
    }

    #[test]
    fn a_turn_shows_the_prompt_the_text_the_folded_tool_and_the_summary() {
        let mut app = app();
        app.send("list the files".into());
        app.on_event(&text("I will look."));
        app.on_event(&tool_call(
            "t1",
            "Bash",
            serde_json::json!({"command": "ls -la"}),
        ));
        app.on_event(&tool_result("t1", "a\nb\nc", false));
        app.on_event(&Event::TurnEnd {
            session_id: session(),
            stop_reason: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 1_200,
                output_tokens: 345,
                ..Usage::default()
            },
        });

        let screen = screen(&mut app, 80, 16);

        assert!(screen.contains("› list the files"), "{screen}");
        assert!(screen.contains("I will look."), "{screen}");
        assert!(screen.contains("⏺ Bash(ls -la)"), "{screen}");
        assert!(screen.contains("── 1.2k in · 345 out"), "{screen}");
        assert!(!screen.contains("working"), "{screen}");
    }

    #[test]
    fn a_denied_call_shows_the_refusal_under_it() {
        let mut app = app();
        app.send("write it".into());
        app.on_event(&tool_call(
            "t1",
            "Write",
            serde_json::json!({"file_path": "/work/a.txt"}),
        ));
        app.on_event(&refusal("t1", "tmrw cannot ask for approval yet"));

        let screen = screen(&mut app, 80, 14);

        assert!(screen.contains("Write(/work/a.txt) — denied"), "{screen}");
        assert!(
            screen.contains("⎿ tmrw cannot ask for approval yet"),
            "{screen}"
        );
    }

    #[test]
    fn the_status_of_the_host_shows_while_no_turn_runs() {
        let mut app = app();
        app.update(Update::Status(Some("MCP: connecting docs".into())));

        assert!(
            screen(&mut app, 100, 8).contains("MCP: connecting docs"),
            "idle"
        );

        app.send("go".into());
        assert!(
            !screen(&mut app, 100, 8).contains("MCP: connecting docs"),
            "a turn runs"
        );
    }

    #[test]
    fn the_cached_lines_follow_the_changes_and_the_width() {
        let mut app = app();
        app.on_event(&text("alpha beta"));
        app.on_event(&tool_call(
            "t1",
            "Bash",
            serde_json::json!({"command": "ls"}),
        ));
        assert!(screen(&mut app, 80, 12).contains("  alpha beta\n"));

        app.on_event(&tool_result("t1", "done", false));
        app.on_event(&text("gamma"));
        let wide = screen(&mut app, 80, 12);
        assert!(wide.contains("Bash(ls) — done"), "{wide}");
        assert!(wide.contains("  gamma"), "{wide}");

        let narrow = screen(&mut app, 8, 12);
        assert!(narrow.contains("  alpha\n  beta"), "{narrow}");
    }

    #[test]
    fn a_long_history_shows_its_last_rows_and_scrolls_up_to_the_first() {
        let mut app = app();
        for n in 0..50 {
            app.on_event(&text(&format!("line {n}")));
            app.on_event(&tool_call(&format!("t{n}"), "Bash", serde_json::json!({})));
        }

        let end = screen(&mut app, 40, 10);
        assert!(end.contains("Bash()"), "{end}");
        assert!(!end.contains("line 0\n"), "{end}");

        app.apply(Action::ScrollUp(10_000));
        let start = screen(&mut app, 40, 10);
        assert!(start.contains("line 0"), "{start}");
    }

    #[test]
    fn a_pager_replaces_the_conversation_and_scrolls() {
        let mut app = app();
        app.on_event(&text("the conversation"));
        let patch: Vec<String> = (0..40).map(|n| format!("+added {n}")).collect();
        app.show(crate::pager::Pager::new("Changes", &patch.join("\n")));

        let top = screen(&mut app, 60, 12);
        assert!(top.starts_with("Changes · "), "{top}");
        assert!(top.contains("+added 0\n"), "{top}");
        assert!(!top.contains("the conversation"), "{top}");

        app.apply(Action::PageDown);
        let next = screen(&mut app, 60, 12);
        assert!(
            !next.contains("+added 0\n") && next.contains("+added 11"),
            "{next}"
        );

        app.apply(Action::Interrupt);
        assert!(screen(&mut app, 60, 12).contains("the conversation"));
    }

    #[test]
    fn the_settings_replace_the_conversation_and_show_the_selected_setting() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let store = tmrw_config::SettingsStore::open(
            tmrw_config::Schema::builtin(),
            project.path(),
            user.path(),
        );
        let mut app = app().with_settings(std::sync::Arc::new(store), tmrw_config::Lang::En);
        app.on_event(&text("the conversation"));
        app.open_config();

        let shown = screen(&mut app, 100, 14);

        assert!(shown.contains("account = (not set)  [default]"), "{shown}");
        assert!(shown.contains("Esc closes"), "{shown}");
        assert!(!shown.contains("the conversation"), "{shown}");
        app.apply(Action::Interrupt);
        assert!(screen(&mut app, 60, 12).contains("the conversation"));
    }

    #[test]
    fn the_first_launch_screen_shows_the_machine_and_ends_on_accept_or_adjust() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let store = tmrw_config::SettingsStore::open(
            tmrw_config::Schema::builtin(),
            project.path(),
            user.path(),
        );
        let machine = tmrw_config::Machine::new(
            8,
            Some(tmrw_config::Memory::new(16_000, 9_000)),
            None,
            None,
            vec![tmrw_config::Tool::missing(
                "bwrap",
                tmrw_config::Role::Required,
            )],
        );
        let tuning = tmrw_config::Tuning::automatic(&machine);
        let report = tmrw_config::Report::new(&machine, &tuning, tmrw_config::Lang::En);
        let build = || {
            let mut app = app()
                .with_settings(std::sync::Arc::new(store.clone()), tmrw_config::Lang::En)
                .with_welcome(&report);
            app.on_event(&text("the conversation"));
            app
        };

        let mut accepted = build();
        let shown = screen(&mut accepted, 100, 24);
        assert!(shown.contains("Welcome to tmrw"), "{shown}");
        assert!(shown.contains("CPU: 8 cores"), "{shown}");
        assert!(shown.contains("Concurrent subagents: 7"), "{shown}");
        assert!(shown.contains("bwrap is not installed"), "{shown}");
        assert!(!shown.contains("the conversation"), "{shown}");
        accepted.apply(Action::Insert('x'));
        assert!(screen(&mut accepted, 100, 24).contains("Welcome to tmrw"));
        accepted.apply(Action::Submit);
        assert!(screen(&mut accepted, 100, 24).contains("the conversation"));

        let mut adjusted = build();
        adjusted.apply(Action::Insert('c'));
        let shown = screen(&mut adjusted, 100, 24);
        assert!(shown.contains("Settings"), "{shown}");
        assert!(shown.contains("subagents = auto"), "{shown}");
    }

    #[test]
    fn a_running_turn_shows_the_spinner_and_how_to_interrupt() {
        let mut app = app();
        app.send("go".into());

        let screen = screen(&mut app, 80, 10);

        assert!(screen.contains("working 0s · Esc to interrupt"), "{screen}");
    }

    #[test]
    fn a_multiline_input_shows_every_line_under_the_prompt() {
        let mut app = app();
        app.apply(Action::Paste("first\nsecond".into()));

        let screen = screen(&mut app, 40, 10);

        assert!(screen.contains("› first"), "{screen}");
        assert!(screen.contains("  second"), "{screen}");
    }

    #[test]
    fn a_long_message_wraps_under_its_margin() {
        let mut app = app();
        app.on_event(&text("alpha beta gamma delta"));

        let screen = screen(&mut app, 14, 10);

        assert!(screen.contains("  alpha beta\n  gamma delta"), "{screen}");
    }

    #[test]
    fn a_resumed_session_is_shown_from_its_messages() {
        let mut app = app();
        app.replay(&[
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "earlier question".into(),
                }],
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "earlier answer".into(),
                }],
            },
        ]);

        let screen = screen(&mut app, 60, 10);

        assert!(screen.contains("› earlier question"), "{screen}");
        assert!(screen.contains("earlier answer"), "{screen}");
    }

    fn request(id: &str, agent: Option<&str>) -> Event {
        Event::PermissionRequest {
            session_id: session(),
            id: id.into(),
            question: Question {
                tool: "Bash".into(),
                agent: agent.map(str::to_owned),
                topic: tmrw_core::Topic::Call {
                    summary: "cargo test --lib".into(),
                    reason: "Bash commands need approval".into(),
                    rule: Some("Bash(cargo test:*)".into()),
                },
            },
        }
    }

    struct Modes;

    impl PermissionControl for Modes {
        fn remember(&self, _rule: &str) -> Result<(), String> {
            Ok(())
        }

        fn cycle_mode(&self) -> String {
            "plan".into()
        }

        fn mode(&self) -> String {
            "plan".into()
        }

        fn may_attach(&self, _path: &std::path::Path) -> bool {
            true
        }
    }

    fn asking() -> App {
        let mut app = app().with_control(Arc::new(Modes));
        app.send("go".into());
        app.on_event(&request("perm-1", None));
        app.settle_dialog();
        app
    }

    fn plan_request(topic: Topic) -> Event {
        Event::PermissionRequest {
            session_id: session(),
            id: "perm-1".into(),
            question: Question {
                tool: "ExitPlanMode".into(),
                agent: None,
                topic,
            },
        }
    }

    fn plan_of(lines: usize) -> Topic {
        let steps = (1..=lines)
            .map(|n| format!("{n}. step {n}"))
            .collect::<Vec<_>>();
        Topic::ExitPlan {
            plan: Some(format!("# Plan\n\n{}", steps.join("\n"))),
            file: Some("/home/me/.config/tmrw/plans/fix-calm-river.md".into()),
        }
    }

    #[test]
    fn a_plan_is_shown_with_claude_codes_three_choices() {
        let mut app = app().with_control(Arc::new(Modes));
        app.send("go".into());
        app.on_event(&plan_request(plan_of(30)));
        app.settle_dialog();

        let screen = screen(&mut app, 100, 40);

        assert!(screen.contains("Ready to code?"), "{screen}");
        assert!(screen.contains("  Here is the plan:"), "{screen}");
        assert!(screen.contains("  # Plan"), "{screen}");
        assert!(screen.contains("  25. step 25"), "{screen}");
        assert!(!screen.contains("26. step 26"), "{screen}");
        assert!(
            screen.contains("… 5 more lines in /home/me/.config/tmrw/plans/fix-calm-river.md"),
            "{screen}"
        );
        assert!(screen.contains("❯ 1. Yes, auto-accept edits"), "{screen}");
        assert!(
            screen.contains("  2. Yes, manually approve edits"),
            "{screen}"
        );
        assert!(screen.contains("  3. No, keep planning"), "{screen}");

        app.apply(Action::PageDown);
        let screen = self::screen(&mut app, 100, 40);
        assert!(screen.contains("  30. step 30"), "{screen}");
        assert!(!screen.contains("  # Plan"), "{screen}");

        app.apply(Action::Down);
        app.apply(Action::Down);
        app.apply(Action::Submit);
        let screen = self::screen(&mut app, 100, 40);
        assert!(screen.contains("Tell tmrw what to change:"), "{screen}");
    }

    #[test]
    fn a_short_terminal_keeps_the_title_and_the_choices_of_a_plan() {
        let mut app = app().with_control(Arc::new(Modes));
        app.send("go".into());
        app.on_event(&plan_request(plan_of(30)));

        let screen = screen(&mut app, 100, 14);

        assert!(screen.contains("Ready to code?"), "{screen}");
        assert!(screen.contains("3. No, keep planning"), "{screen}");
        assert!(screen.contains("more lines in"), "{screen}");
    }

    #[test]
    fn a_plan_never_written_says_so() {
        let mut app = app().with_control(Arc::new(Modes));
        app.send("go".into());
        app.on_event(&plan_request(Topic::ExitPlan {
            plan: None,
            file: None,
        }));

        let screen = screen(&mut app, 100, 20);

        assert!(
            screen.contains("No plan found. Please write your plan to the plan file first."),
            "{screen}"
        );
    }

    #[test]
    fn entering_plan_mode_is_asked_in_claude_codes_words() {
        let mut app = app().with_control(Arc::new(Modes));
        app.send("go".into());
        app.on_event(&plan_request(Topic::EnterPlan));

        let screen = screen(&mut app, 100, 20);

        assert!(screen.contains("Enter plan mode?"), "{screen}");
        assert!(screen.contains("No code changes will be made"), "{screen}");
        assert!(screen.contains("❯ 1. Yes, enter plan mode"), "{screen}");
        assert!(
            screen.contains("  2. No, start implementing now"),
            "{screen}"
        );
    }

    #[test]
    fn a_question_replaces_the_input_with_the_call_and_the_three_choices() {
        let mut app = asking();

        let screen = screen(&mut app, 80, 16);

        assert!(screen.contains("Bash"), "{screen}");
        assert!(screen.contains("  cargo test --lib"), "{screen}");
        assert!(screen.contains("Bash commands need approval"), "{screen}");
        assert!(screen.contains("❯ 1. Yes"), "{screen}");
        assert!(
            screen.contains("  2. Yes, and don't ask again for cargo test commands in /work"),
            "{screen}"
        );
        assert!(
            screen.contains("  3. No, and tell tmrw what to do differently"),
            "{screen}"
        );
        assert!(
            !screen.contains(" of "),
            "one question has no count: {screen}"
        );
        assert!(screen.contains("waiting for your answer"), "{screen}");
    }

    #[test]
    fn the_queue_and_the_asking_agent_show_in_the_title() {
        let mut app = asking();
        app.on_event(&request("perm-2", Some("Explore")));

        let first = screen(&mut app, 80, 16);
        app.apply(Action::Submit);
        let second = screen(&mut app, 80, 16);

        assert!(first.contains("Bash · 1 of 2"), "{first}");
        assert!(
            second.contains("Bash · asked by the Explore agent"),
            "{second}"
        );
        assert!(!second.contains(" of "), "{second}");
    }

    #[test]
    fn the_selection_moves_and_the_instruction_field_opens_on_no() {
        let mut app = asking();
        app.apply(Action::Down);
        assert!(screen(&mut app, 80, 16).contains("❯ 2. Yes, and don't"));

        app.apply(Action::Insert('3'));
        app.apply(Action::Paste("use --lib".into()));
        let screen = screen(&mut app, 80, 16);

        assert!(
            screen.contains("Tell tmrw what to do instead: use --lib"),
            "{screen}"
        );
    }

    #[test]
    fn the_status_shows_the_mode_while_a_turn_runs() {
        let mut app = app().with_control(Arc::new(Modes));
        app.send("go".into());
        app.apply(Action::CycleMode);

        let screen = screen(&mut app, 100, 10);

        assert!(
            screen.contains("working 0s · Esc to interrupt · plan"),
            "{screen}"
        );
    }

    #[test]
    fn a_dialog_in_a_short_terminal_keeps_the_choices() {
        let mut app = asking();

        let screen = screen(&mut app, 60, 8);

        assert!(screen.contains("1. Yes"), "{screen}");
        assert!(screen.contains("3. No, and tell"), "{screen}");
    }

    #[test]
    fn a_terminal_without_room_draws_without_panicking() {
        let mut app = app();
        app.apply(Action::Paste("a\nb".into()));
        app.on_event(&text("hello"));

        for (width, height) in [(0, 0), (1, 1), (3, 2), (80, 3)] {
            screen(&mut app, width, height);
        }
        let mut asking = asking();
        for (width, height) in [(0, 0), (1, 1), (3, 2), (80, 3)] {
            screen(&mut asking, width, height);
        }
    }

    #[test]
    fn control_characters_from_the_model_never_reach_the_screen() {
        let mut app = app();
        app.on_event(&text("red \u{1b}[31mtext"));

        let screen = screen(&mut app, 40, 8);

        assert!(screen.contains("red [31mtext"), "{screen}");
        assert!(!screen.contains('\u{1b}'));
    }

    /// The colour of the first cell of the first row that holds `needle`.
    fn color_of(app: &mut App, needle: &str) -> Option<ratatui::style::Color> {
        let (width, height) = (80, 12);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| render(app, frame)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height).find_map(|y| {
            let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
            let at = row.find(needle)?;
            let x = row[..at].chars().count() as u16;
            buffer[(x, y)].fg.into()
        })
    }

    #[derive(Debug)]
    struct Silent;

    impl crate::shell::Shell for Silent {
        fn run(&self, _command: &str) -> futures::future::BoxFuture<'static, ShellOutput> {
            unreachable!("the view never runs a command")
        }
    }

    fn command_screen(output: Option<ShellOutput>) -> String {
        let mut app = app().with_shell(Arc::new(Silent));
        type_command(&mut app, "ls -l");
        if let Some(output) = output {
            app.finish_shell(output);
        }
        screen(&mut app, 60, 10)
    }

    fn type_command(app: &mut App, command: &str) {
        for ch in format!("!{command}").chars() {
            app.apply(Action::Insert(ch));
        }
        app.apply(Action::Submit);
    }

    #[test]
    fn a_command_shows_after_a_bang_then_its_output_under_it() {
        let running = command_screen(None);
        assert!(running.contains("! ls -l"), "{running}");
        assert!(running.contains("running…"), "{running}");

        let done = command_screen(Some(ShellOutput {
            ok: true,
            text: "total 0\nfile\n".into(),
        }));
        assert!(done.contains("! ls -l"), "{done}");
        assert!(done.contains("    total 0"), "{done}");
        assert!(!done.contains("running…"), "{done}");

        let silent = command_screen(Some(ShellOutput {
            ok: true,
            text: String::new(),
        }));
        assert!(silent.contains("(no output)"), "{silent}");
    }

    #[test]
    fn a_long_output_is_cut_and_says_how_much() {
        let text: String = (0..COMMAND_ROWS + 5)
            .map(|n| format!("line {n}\n"))
            .collect();
        let mut app = app().with_shell(Arc::new(Silent));
        type_command(&mut app, "seq");
        app.finish_shell(ShellOutput { ok: true, text });

        let screen = screen(&mut app, 60, 60);

        assert!(screen.contains("… 5 more rows"), "{screen}");
        assert!(
            !screen.contains(&format!("line {COMMAND_ROWS}")),
            "{screen}"
        );
    }

    #[test]
    fn the_effort_of_the_session_shows_beside_the_model() {
        let mut app = app();
        assert!(screen(&mut app, 80, 8).contains("claude-sonnet-4-5 · default"));

        app.set_effort(tmrw_provider::Effort::XHigh);

        let screen = screen(&mut app, 80, 8);
        assert!(
            screen.contains("claude-sonnet-4-5 · xhigh · default"),
            "{screen}"
        );
    }

    #[test]
    fn what_the_status_command_printed_replaces_the_session_summary_when_idle() {
        let mut app = app().with_status_command(crate::statusline::StatusCommand::new("x"));
        let plain = screen(&mut app, 80, 8);
        assert!(plain.contains("claude-sonnet-4-5 · default"), "{plain}");

        app.take_status_request().expect("a first run is due");
        app.finish_status(Some(crate::statusline::Styled::parse("branch main")));

        let custom = screen(&mut app, 80, 8);
        assert!(custom.contains("branch main"), "{custom}");
        assert!(!custom.contains("claude-sonnet-4-5 · default"), "{custom}");

        app.update(Update::Status(None));
        app.apply(Action::Insert('a'));
        app.apply(Action::Submit);
        let working = screen(&mut app, 80, 8);
        assert!(
            working.contains("working"),
            "a turn takes the row back: {working}"
        );
        assert!(!working.contains("branch main"), "{working}");
    }

    #[test]
    fn the_context_used_shows_in_the_status_with_its_share_of_the_window() {
        let mut app = app();
        assert!(!screen(&mut app, 100, 8).contains("ctx"));

        app.on_event(&Event::AssistantMessage {
            session_id: session(),
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "ok".into() }],
            },
            usage: tmrw_provider::Usage {
                input_tokens: 2_000,
                output_tokens: 10,
                ..tmrw_provider::Usage::default()
            },
            stop_reason: StopReason::EndTurn,
            api_ms: 1,
        });

        let screen = screen(&mut app, 100, 8);
        assert!(screen.contains("ctx 2.0k"), "{screen}");
    }

    #[test]
    fn the_theme_colours_the_failures_and_the_notices() {
        let failed = |theme: Theme| {
            let mut app = app().with_theme(theme).with_shell(Arc::new(Silent));
            type_command(&mut app, "false");
            app.finish_shell(ShellOutput {
                ok: false,
                text: "boom".into(),
            });
            color_of(&mut app, "boom")
        };

        let dark = Theme::named("dark").unwrap();
        let colour_blind = Theme::named("dark-daltonized").unwrap();
        assert_eq!(failed(dark), Some(dark.error));
        assert_eq!(failed(colour_blind), Some(colour_blind.error));
        assert_ne!(failed(dark), failed(colour_blind));
    }
}

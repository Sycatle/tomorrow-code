//! The status line a user can write: a command that gets the session as JSON on its standard input
//! and prints the line to show, as in Claude Code's `statusLine` setting. Its first line replaces
//! the left part of the status row while no turn runs; colours it paints with ANSI codes show.
//!
//! The command runs away from the screen's thread, one at a time, and is asked again after what
//! changes the session (a turn, a mode, a model). A command that fails or takes more than
//! [`TIMEOUT`] shows nothing: the default line stays.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use unicode_width::UnicodeWidthStr;

use crate::wrap;

/// How long the command has to answer.
const TIMEOUT: Duration = Duration::from_secs(2);

/// More spaces than a row has are no padding.
const MAX_PADDING: usize = 40;

/// The `statusLine` setting: `{ "type": "command", "command": "~/bin/line.sh" }`, with the
/// `padding` (spaces before the line) and the `refreshInterval` (seconds between two runs while
/// nothing changes) of Claude Code 2.1.330.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusCommand {
    command: String,
    timeout: Duration,
    padding: usize,
    refresh: Option<Duration>,
}

impl StatusCommand {
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            timeout: TIMEOUT,
            padding: 0,
            refresh: None,
        }
    }

    /// Spaces before the line it prints.
    pub(crate) fn padding(&self) -> usize {
        self.padding
    }

    /// How long the line stays before the command runs again on its own.
    pub(crate) fn refresh(&self) -> Option<Duration> {
        self.refresh
    }

    #[cfg(test)]
    fn within(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The command of a `statusLine` value, if it holds one.
    pub fn from_setting(value: &Value) -> Option<Self> {
        if value.get("type").and_then(Value::as_str) != Some("command") {
            return None;
        }
        let command = value.get("command")?.as_str()?.trim();
        if command.is_empty() {
            return None;
        }
        let mut status = Self::new(command);
        status.padding = value
            .get("padding")
            .and_then(Value::as_u64)
            .and_then(|padding| usize::try_from(padding).ok())
            .unwrap_or(0)
            .min(MAX_PADDING);
        status.refresh = value
            .get("refreshInterval")
            .and_then(Value::as_f64)
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            .map(|seconds| Duration::from_secs_f64(seconds.max(1.0)));
        Some(status)
    }

    /// Runs the command with `payload` on its standard input and returns the first line it
    /// printed, `None` when it printed nothing, failed or was too slow.
    pub async fn run(&self, payload: &str) -> Option<Styled> {
        let mut plain = Command::new("sh");
        // `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` withholds tmrw's credentials from it too.
        tmrw_sandbox::EnvScrub::process().apply(&mut plain);
        plain.arg("-c").arg(&self.command);
        let mut child =
            tmrw_sandbox::MemoryCap::confined(tmrw_sandbox::ProcessClass::Helper, plain)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .ok()?;
        let mut stdin = child.stdin.take()?;
        let payload = payload.to_owned();
        let work = async move {
            // A command that does not read its input closes the pipe: not an error.
            let _ = stdin.write_all(payload.as_bytes()).await;
            drop(stdin);
            child.wait_with_output().await
        };
        let output = tokio::time::timeout(self.timeout, work).await.ok()?.ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.lines().next()?.trim_end();
        let styled = Styled::parse(line);
        (!styled.is_empty()).then_some(styled)
    }
}

/// A line with colours, as a command painted it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Styled(Vec<Span<'static>>);

impl Styled {
    /// Reads the SGR codes of `text` (colours, bold, dim, italic, underline); any other escape
    /// sequence and any control character is dropped.
    pub fn parse(text: &str) -> Self {
        let mut spans = Vec::new();
        let mut style = Style::new();
        let mut current = String::new();
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\u{1b}' => match chars.next() {
                    Some('[') => {
                        let mut params = String::new();
                        let mut last = None;
                        for next in chars.by_ref() {
                            if ('\u{40}'..='\u{7e}').contains(&next) {
                                last = Some(next);
                                break;
                            }
                            params.push(next);
                        }
                        if last == Some('m') {
                            if !current.is_empty() {
                                spans.push(Span::styled(std::mem::take(&mut current), style));
                            }
                            style = apply_sgr(style, &params);
                        }
                    }
                    Some(']') => {
                        // A title, a link: up to BEL or ESC \.
                        while let Some(next) = chars.next() {
                            if next == '\u{7}' || (next == '\u{1b}' && chars.next() == Some('\\')) {
                                break;
                            }
                        }
                    }
                    _ => {}
                },
                '\t' => current.push(' '),
                ch if ch.is_control() => {}
                ch => current.push(ch),
            }
        }
        if !current.is_empty() {
            spans.push(Span::styled(current, style));
        }
        Self(spans)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Width in cells.
    pub fn width(&self) -> usize {
        self.0.iter().map(|span| span.content.width()).sum()
    }

    /// The spans, cut at `width` cells (`…` marks the cut).
    pub fn spans(&self, width: usize) -> Vec<Span<'static>> {
        if self.width() <= width {
            return self.0.clone();
        }
        let mut left = width;
        let mut spans = Vec::new();
        for span in &self.0 {
            let cells = span.content.width();
            if cells < left {
                spans.push(span.clone());
                left -= cells;
            } else {
                spans.push(Span::styled(
                    wrap::truncate(&span.content, left),
                    span.style,
                ));
                break;
            }
        }
        spans
    }

    /// The text without the colours.
    #[cfg(test)]
    fn plain(&self) -> String {
        self.0.iter().map(|span| span.content.as_ref()).collect()
    }
}

/// `style` after the codes of one `ESC [ … m`.
fn apply_sgr(mut style: Style, params: &str) -> Style {
    let codes: Vec<u16> = if params.is_empty() {
        vec![0]
    } else {
        params
            .split([';', ':'])
            .map(|code| code.parse().unwrap_or(0))
            .collect()
    };
    let mut at = 0;
    while let Some(&code) = codes.get(at) {
        at += 1;
        style = match code {
            0 => Style::new(),
            1 => style.add_modifier(Modifier::BOLD),
            2 => style.add_modifier(Modifier::DIM),
            3 => style.add_modifier(Modifier::ITALIC),
            4 => style.add_modifier(Modifier::UNDERLINED),
            22 => style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style.remove_modifier(Modifier::ITALIC),
            24 => style.remove_modifier(Modifier::UNDERLINED),
            30..=37 => style.fg(ansi(code - 30, false)),
            90..=97 => style.fg(ansi(code - 90, true)),
            40..=47 => style.bg(ansi(code - 40, false)),
            100..=107 => style.bg(ansi(code - 100, true)),
            39 => Style { fg: None, ..style },
            49 => Style { bg: None, ..style },
            38 | 48 => {
                let color = match codes.get(at..) {
                    Some([5, n, ..]) => {
                        at += 2;
                        u8::try_from(*n).ok().map(Color::Indexed)
                    }
                    Some([2, r, g, b, ..]) => {
                        at += 4;
                        match (u8::try_from(*r), u8::try_from(*g), u8::try_from(*b)) {
                            (Ok(r), Ok(g), Ok(b)) => Some(Color::Rgb(r, g, b)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                match (code, color) {
                    (38, Some(color)) => style.fg(color),
                    (_, Some(color)) => style.bg(color),
                    _ => style,
                }
            }
            _ => style,
        };
    }
    style
}

fn ansi(index: u16, bright: bool) -> Color {
    match (index, bright) {
        (0, false) => Color::Black,
        (1, false) => Color::Red,
        (2, false) => Color::Green,
        (3, false) => Color::Yellow,
        (4, false) => Color::Blue,
        (5, false) => Color::Magenta,
        (6, false) => Color::Cyan,
        (_, false) => Color::Gray,
        (0, true) => Color::DarkGray,
        (1, true) => Color::LightRed,
        (2, true) => Color::LightGreen,
        (3, true) => Color::LightYellow,
        (4, true) => Color::LightBlue,
        (5, true) => Color::LightMagenta,
        (6, true) => Color::LightCyan,
        (_, true) => Color::White,
    }
}

/// How much of the model's window the conversation fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Context {
    used: u64,
    window: Option<u64>,
}

impl Context {
    /// The last request held `used` tokens; `window` is the model's, when known.
    pub(crate) fn update(&mut self, used: u64, window: Option<u64>) {
        self.used = used;
        self.window = window;
    }

    /// The model changed: `window` is the new one's.
    pub(crate) fn set_window(&mut self, window: Option<u64>) {
        self.window = window;
    }

    pub(crate) fn used(self) -> u64 {
        self.used
    }

    pub(crate) fn window(self) -> Option<u64> {
        self.window.filter(|window| *window > 0)
    }

    /// Of the window, rounded down; `None` when it is unknown.
    pub(crate) fn percent(self) -> Option<u64> {
        self.window().map(|window| self.used * 100 / window)
    }
}

/// What the session is, for the command that draws the line.
pub(crate) struct Snapshot<'a> {
    pub session_id: &'a str,
    pub cwd: &'a str,
    pub model: &'a str,
    pub permission_mode: &'a str,
    pub cost_usd: Option<f64>,
    pub duration: Duration,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub context: Context,
    /// The mode of the input, when the vim mode is on.
    pub vim: Option<&'a str>,
    /// The output style the settings choose.
    pub output_style: &'a str,
}

impl Snapshot<'_> {
    /// The JSON Claude Code's status line commands expect, plus the permission mode.
    pub(crate) fn to_json(&self) -> String {
        let mut value = json!({
            "session_id": self.session_id,
            "cwd": self.cwd,
            "model": { "id": self.model, "display_name": self.model },
            "workspace": { "current_dir": self.cwd, "project_dir": self.cwd },
            "version": env!("CARGO_PKG_VERSION"),
            "output_style": { "name": self.output_style },
            "permission_mode": self.permission_mode,
            "cost": {
                "total_cost_usd": self.cost_usd.unwrap_or(0.0),
                "total_duration_ms": u64::try_from(self.duration.as_millis()).unwrap_or(u64::MAX),
            },
            "context_window": {
                "context_window_size": self.context.window(),
                "total_input_tokens": self.input_tokens,
                "total_output_tokens": self.output_tokens,
                "used_tokens": self.context.used(),
                "used_percentage": self.context.percent(),
            },
        });
        if let Some(mode) = self.vim {
            value["vim"] = json!({ "mode": mode });
        }
        value.to_string()
    }
}

/// The status line of the screen: the command, what it printed last, and whether it is to be run
/// again.
#[derive(Debug, Default)]
pub(crate) struct StatusLine {
    command: Option<Arc<StatusCommand>>,
    text: Option<Styled>,
    /// What the session is changed since the command last ran.
    stale: bool,
    in_flight: bool,
}

impl StatusLine {
    pub(crate) fn with_command(command: StatusCommand) -> Self {
        Self {
            command: Some(Arc::new(command)),
            stale: true,
            ..Self::default()
        }
    }

    pub(crate) fn text(&self) -> Option<&Styled> {
        self.text.as_ref()
    }

    /// Spaces the command's `padding` asks before its line.
    pub(crate) fn padding(&self) -> usize {
        self.command.as_ref().map_or(0, |command| command.padding())
    }

    /// Every how long the command runs again without a change, if its `refreshInterval` says.
    pub(crate) fn refresh(&self) -> Option<Duration> {
        self.command.as_ref()?.refresh()
    }

    /// The session changed: the command is to run again.
    pub(crate) fn invalidate(&mut self) {
        self.stale = true;
    }

    /// The session is another one: what the command printed is not true any more.
    pub(crate) fn reset(&mut self) {
        self.text = None;
        self.stale = true;
    }

    /// The command to start, once, when there is one, it is not running and the session changed.
    pub(crate) fn take_request(&mut self) -> Option<Arc<StatusCommand>> {
        if !self.stale || self.in_flight {
            return None;
        }
        let command = self.command.clone()?;
        self.stale = false;
        self.in_flight = true;
        Some(command)
    }

    /// The command ended with `text`.
    pub(crate) fn finish(&mut self, text: Option<Styled>) {
        self.in_flight = false;
        self.text = text;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_is_a_command_of_type_command() {
        let value = json!({ "type": "command", "command": " ~/bin/line.sh ", "padding": 0 });
        assert_eq!(
            StatusCommand::from_setting(&value),
            Some(StatusCommand::new("~/bin/line.sh"))
        );
        let value =
            json!({ "type": "command", "command": "x", "padding": 2, "refreshInterval": 0.2 });
        let status = StatusCommand::from_setting(&value).unwrap();
        assert_eq!(status.padding(), 2);
        assert_eq!(status.refresh(), Some(Duration::from_secs(1)));
        for value in [
            json!({ "type": "text", "command": "x" }),
            json!({ "type": "command" }),
            json!({ "type": "command", "command": "  " }),
            json!({ "type": "command", "command": 3 }),
            json!("x"),
        ] {
            assert_eq!(StatusCommand::from_setting(&value), None, "{value}");
        }
    }

    #[test]
    fn sgr_codes_become_styles() {
        let styled =
            Styled::parse("\u{1b}[1;31mfail\u{1b}[0m ok \u{1b}[38;5;208mx\u{1b}[48;2;1;2;3my");

        assert_eq!(styled.plain(), "fail ok xy");
        let spans = &styled.0;
        assert_eq!(spans.len(), 4);
        assert_eq!(
            spans[0].style,
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)
        );
        assert_eq!(spans[1].style, Style::new());
        assert_eq!(spans[2].style, Style::new().fg(Color::Indexed(208)));
        assert_eq!(
            spans[3].style,
            Style::new().fg(Color::Indexed(208)).bg(Color::Rgb(1, 2, 3))
        );
    }

    #[test]
    fn bright_colours_resets_and_bare_codes_work() {
        let styled = Styled::parse("\u{1b}[92ma\u{1b}[39mb\u{1b}[2mc\u{1b}[mD");
        let spans = &styled.0;

        assert_eq!(spans[0].style, Style::new().fg(Color::LightGreen));
        assert_eq!(spans[1].style, Style::new());
        assert_eq!(spans[2].style, Style::new().add_modifier(Modifier::DIM));
        assert_eq!(spans[3].style, Style::new());
    }

    #[test]
    fn other_escapes_and_control_characters_are_dropped() {
        let styled =
            Styled::parse("a\u{1b}[2Jb\u{1b}]0;title\u{7}c\u{1b}]8;;http://x\u{1b}\\d\te\u{8}f");

        assert_eq!(styled.plain(), "abcd ef");
    }

    #[test]
    fn a_wide_line_is_cut_where_it_stops_fitting() {
        let styled = Styled::parse("\u{1b}[31mabcdef\u{1b}[0mghi");

        assert_eq!(styled.width(), 9);
        let spans = styled.spans(8);
        let shown: String = spans.iter().map(|span| span.content.as_ref()).collect();
        assert_eq!(shown, "abcdefg…");
        assert_eq!(spans[0].style, Style::new().fg(Color::Red));
        assert_eq!(styled.spans(9), styled.0);
    }

    #[test]
    fn the_context_gives_its_share_of_the_window_when_it_is_known() {
        let mut context = Context::default();
        context.update(12_300, Some(200_000));
        assert_eq!(context.percent(), Some(6));

        context.update(12_300, None);
        assert_eq!(context.percent(), None);
        context.update(5, Some(0));
        assert_eq!(context.window(), None);
    }

    #[test]
    fn the_payload_carries_what_claude_code_commands_read() {
        let mut context = Context::default();
        context.update(1_000, Some(200_000));
        let snapshot = Snapshot {
            session_id: "abc",
            cwd: "/work",
            model: "claude-sonnet-4-5",
            permission_mode: "plan",
            cost_usd: Some(0.5),
            duration: Duration::from_millis(1_500),
            input_tokens: 10,
            output_tokens: 20,
            context,
            vim: None,
            output_style: "Concise",
        };

        let json: Value = serde_json::from_str(&snapshot.to_json()).unwrap();

        assert_eq!(json["session_id"], "abc");
        assert_eq!(json["model"]["id"], "claude-sonnet-4-5");
        assert_eq!(json["workspace"]["current_dir"], "/work");
        assert_eq!(json["cost"]["total_cost_usd"], 0.5);
        assert_eq!(json["cost"]["total_duration_ms"], 1_500);
        assert_eq!(json["context_window"]["context_window_size"], 200_000);
        assert_eq!(json["context_window"]["used_percentage"], 0);
        assert_eq!(json["permission_mode"], "plan");
        assert_eq!(json["output_style"]["name"], "Concise");
    }

    #[test]
    fn one_request_at_a_time_and_again_when_the_session_changed_meanwhile() {
        let mut line = StatusLine::with_command(StatusCommand::new("true"));

        assert!(line.take_request().is_some());
        assert!(line.take_request().is_none(), "already running");
        line.invalidate();
        assert!(line.take_request().is_none(), "still running");
        line.finish(Some(Styled::parse("a")));
        assert_eq!(line.text().map(Styled::width), Some(1));
        assert!(line.take_request().is_some(), "stale after it finished");
        line.finish(None);
        assert!(line.take_request().is_none());
        assert!(StatusLine::default().take_request().is_none(), "no command");
    }

    #[tokio::test]
    async fn the_command_gets_the_payload_and_its_first_line_is_the_status() {
        let command =
            StatusCommand::new("read line; printf '\\033[32m%s\\033[0m\\nsecond\\n' \"$line\"");

        let styled = command.run("hello\nignored").await.unwrap();

        assert_eq!(styled.plain(), "hello");
        assert_eq!(styled.0[0].style, Style::new().fg(Color::Green));
    }

    #[tokio::test]
    async fn a_command_that_fails_or_prints_nothing_shows_nothing() {
        assert_eq!(StatusCommand::new("exit 3").run("{}").await, None);
        assert_eq!(StatusCommand::new("true").run("{}").await, None);
    }

    #[tokio::test]
    async fn a_command_that_ignores_its_input_still_works() {
        let deaf = StatusCommand::new("echo fine");

        let styled = deaf.run(&"x".repeat(1 << 20)).await.unwrap();

        assert_eq!(styled.plain(), "fine");
    }

    #[tokio::test]
    async fn a_command_that_takes_too_long_is_dropped() {
        let slow = StatusCommand::new("sleep 30").within(Duration::from_millis(200));

        assert_eq!(slow.run("{}").await, None);
    }
}

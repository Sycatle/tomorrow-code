//! Calling the person back to the terminal: the title of its tab says what the session does and
//! whether something waits (`● waits · tmrw`), and a notification goes out when a question or the
//! end of a turn waits while the terminal does not have the focus. The notification takes the
//! channel of Claude Code's `preferredNotifChannel`: `auto` picks the one of the terminal (iTerm2,
//! kitty, Ghostty), else none; `terminal_bell` rings.

use std::io::{self, Write};

/// The `preferredNotifChannel` of Claude Code 2.1.330.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotifChannel {
    #[default]
    Auto,
    ITerm2,
    ITerm2WithBell,
    Kitty,
    Ghostty,
    TerminalBell,
    Disabled,
}

impl NotifChannel {
    /// The channel a value of `preferredNotifChannel` names.
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "auto" => Self::Auto,
            "iterm2" => Self::ITerm2,
            "iterm2_with_bell" => Self::ITerm2WithBell,
            "kitty" => Self::Kitty,
            "ghostty" => Self::Ghostty,
            "terminal_bell" => Self::TerminalBell,
            "notifications_disabled" => Self::Disabled,
            _ => return None,
        })
    }

    /// `auto` made concrete from the variables of the terminal, as Claude Code does; `None` when
    /// the terminal has no channel.
    fn resolve(self, var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        if self != Self::Auto {
            return Some(self);
        }
        let program = var("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();
        let term = var("TERM").unwrap_or_default();
        if program == "iterm.app" {
            Some(Self::ITerm2)
        } else if program == "kitty" || term == "xterm-kitty" || var("KITTY_WINDOW_ID").is_some() {
            Some(Self::Kitty)
        } else if program == "ghostty"
            || term == "xterm-ghostty"
            || var("GHOSTTY_RESOURCES_DIR").is_some()
        {
            Some(Self::Ghostty)
        } else {
            None
        }
    }

    /// The escape sequences of a notification titled `title` saying `message`.
    fn sequences(self, title: &str, message: &str) -> Vec<String> {
        let iterm = format!("\x1b]9;\n\n{title}: {message}\x07");
        match self {
            Self::ITerm2 => vec![iterm],
            Self::ITerm2WithBell => vec![iterm, "\x07".to_owned()],
            Self::Kitty => {
                let id = std::process::id() % 10_000;
                vec![
                    format!("\x1b]99;i={id}:d=0:p=title;{title}\x1b\\"),
                    format!("\x1b]99;i={id}:p=body;{message}\x1b\\"),
                    format!("\x1b]99;i={id}:d=1:a=focus;\x1b\\"),
                ]
            }
            Self::Ghostty => vec![format!("\x1b]777;notify;{title};{message}\x07")],
            Self::TerminalBell => vec!["\x07".to_owned()],
            Self::Auto | Self::Disabled => Vec::new(),
        }
    }
}

/// Inside tmux an escape sequence reaches the terminal only wrapped for passthrough.
fn through_tmux(sequence: &str, tmux: bool) -> String {
    match tmux && sequence != "\x07" {
        true => format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b")),
        false => sequence.to_owned(),
    }
}

/// Outside the terminals with a channel: a desktop notification, and a click on it raises the
/// window `window` (best effort, nothing happens without `notify-send` and `xdotool`).
fn raise_on_click(window: &str, message: &str) {
    let script = r#"[ "$(notify-send -w -A focus=Focus tmrw "$2" 2>/dev/null)" = focus ] && xdotool windowactivate "$1""#;
    let mut command = std::process::Command::new("sh");
    command
        .args(["-c", script, "tmrw", window, message])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let _ =
        tmrw_sandbox::MemoryCap::confined_std(tmrw_sandbox::ProcessClass::Helper, command).spawn();
}

/// What the screen wants the terminal to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Signal {
    /// The title of the tab.
    pub title: String,
    /// What waits for the person, as a notification says it; `None` while nothing does.
    pub waits: Option<String>,
    /// What the session does, for OSC 7501: `working`, `waiting` or `idle`.
    pub state: &'static str,
}

/// The title and the notifications of the session, written once each.
#[derive(Debug)]
pub(crate) struct Attention {
    channel: Option<NotifChannel>,
    tmux: bool,
    /// `CLAUDE_CODE_DISABLE_TERMINAL_TITLE` leaves the title alone.
    titles: bool,
    focused: bool,
    /// `WINDOWID` of an X11 terminal with no channel: a desktop notification whose click raises it.
    window: Option<String>,
    title: Option<String>,
    /// The wait already told, so that it is told once.
    told: Option<String>,
    /// The state last written in OSC 7501.
    state: Option<&'static str>,
}

impl Default for Attention {
    fn default() -> Self {
        let env = tmrw_config::Env::from_process();
        Self::new(NotifChannel::Auto, |name| env.get(name).map(str::to_owned))
    }
}

impl Attention {
    pub(crate) fn new(channel: NotifChannel, var: impl Fn(&str) -> Option<String>) -> Self {
        let set = |name: &str| var(name).is_some_and(|value| !value.is_empty() && value != "0");
        Self {
            tmux: var("TMUX").is_some(),
            titles: !set("CLAUDE_CODE_DISABLE_TERMINAL_TITLE"),
            channel: channel.resolve(&var),
            focused: true,
            window: var("WINDOWID").filter(|id| !id.is_empty()),
            title: None,
            told: None,
            state: None,
        }
    }

    /// The terminal reported that it gained or lost the focus.
    pub(crate) fn focus(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Tells `message` once, as a wait is told, when the terminal does not have the focus: the
    /// state the session pushed.
    pub(crate) fn notify(&mut self, out: &mut impl Write, message: &str) -> io::Result<()> {
        if self.focused {
            return Ok(());
        }
        let message: String = message.chars().filter(|ch| !ch.is_control()).collect();
        match (self.channel, &self.window) {
            (Some(channel), _) => {
                for sequence in channel.sequences("tmrw", &message) {
                    out.write_all(through_tmux(&sequence, self.tmux).as_bytes())?;
                }
                out.flush()?;
            }
            (None, Some(window)) => raise_on_click(window, &message),
            (None, None) => {}
        }
        Ok(())
    }

    /// Writes what changed of `signal`: the title, and a notification for a new wait while the
    /// terminal does not have the focus.
    pub(crate) fn write(&mut self, out: &mut impl Write, signal: Signal) -> io::Result<()> {
        let mut written = false;
        if self.state != Some(signal.state) {
            write!(out, "\x1b]7501;state={}\x07", signal.state)?;
            self.state = Some(signal.state);
            written = true;
        }
        if self.titles && self.title.as_deref() != Some(signal.title.as_str()) {
            let clean: String = signal.title.chars().filter(|ch| !ch.is_control()).collect();
            write!(out, "\x1b]0;{clean}\x07")?;
            self.title = Some(signal.title);
            written = true;
        }
        if signal.waits != self.told {
            if let (Some(message), None, Some(window), false) =
                (&signal.waits, self.channel, &self.window, self.focused)
            {
                raise_on_click(window, message);
            }
            if let (Some(message), Some(channel), false) =
                (&signal.waits, self.channel, self.focused)
            {
                let message: String = message.chars().filter(|ch| !ch.is_control()).collect();
                for sequence in channel.sequences("tmrw", &message) {
                    out.write_all(through_tmux(&sequence, self.tmux).as_bytes())?;
                }
                written = true;
            }
            self.told = signal.waits;
        }
        if written {
            out.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(title: &str, waits: Option<&str>) -> Signal {
        Signal {
            title: title.to_owned(),
            waits: waits.map(str::to_owned),
            state: "idle",
        }
    }

    #[test]
    fn a_wait_is_told_once_and_only_away_from_the_terminal() {
        let mut attention = Attention::new(NotifChannel::Ghostty, |_| None);
        let mut out = Vec::new();
        attention.write(&mut out, signal("tmrw", None)).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out),
            "\x1b]7501;state=idle\x07\x1b]0;tmrw\x07"
        );

        out.clear();
        attention
            .write(&mut out, signal("● waits · tmrw", Some("needs you")))
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out),
            "\x1b]0;● waits · tmrw\x07",
            "focused"
        );

        attention.focus(false);
        out.clear();
        attention
            .write(&mut out, signal("● waits · tmrw", Some("asks")))
            .unwrap();
        attention
            .write(&mut out, signal("● waits · tmrw", Some("asks")))
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out),
            "\x1b]777;notify;tmrw;asks\x07"
        );
    }

    #[test]
    fn a_pushed_state_is_notified_only_away_from_the_terminal() {
        let mut attention = Attention::new(NotifChannel::Ghostty, |_| None);
        let mut out = Vec::new();
        attention.notify(&mut out, "Done: a").unwrap();
        assert!(out.is_empty(), "focused");
        attention.focus(false);
        attention.notify(&mut out, "Done: a").unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out),
            "\x1b]777;notify;tmrw;Done: a\x07"
        );
    }

    #[test]
    fn auto_takes_the_channel_of_the_terminal() {
        let kitty = |name: &str| (name == "TERM").then(|| "xterm-kitty".to_owned());
        assert_eq!(NotifChannel::Auto.resolve(kitty), Some(NotifChannel::Kitty));
        assert_eq!(NotifChannel::Auto.resolve(|_| None), None);
        assert_eq!(
            NotifChannel::named("terminal_bell"),
            Some(NotifChannel::TerminalBell)
        );
        assert_eq!(
            through_tmux("\x1b]9;x\x07", true),
            "\x1bPtmux;\x1b\x1b]9;x\x07\x1b\\"
        );
    }
}

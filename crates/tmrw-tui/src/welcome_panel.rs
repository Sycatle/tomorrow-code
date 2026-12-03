//! The screen of the first launch: the machine that was detected and the configuration that goes
//! with it, to accept or to adjust. The values are the `auto` ones of the schema of `tmrw-config`:
//! accepting writes nothing, they are worked out again at each start; adjusting opens `/config`.
//! Like [`ConfigPanel`](crate::config_panel::ConfigPanel), the panel knows neither the terminal nor
//! the keyboard: [`App`](crate::App) feeds it [`Action`]s and the view draws its [`Screen`].

use std::sync::Arc;

use tmrw_config::{Lang, Report};

use crate::app::Action;
use crate::config_panel::{Emphasis, Screen};
use crate::onboarding::{Detected, Onboarding};
use crate::words::welcome;

/// What the person chose.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Stay,
    /// Keep the proposal, import what is checked and log in if that is checked.
    Accept,
    /// Close without importing nor logging in.
    Skip,
    /// Look at the settings.
    Adjust,
}

#[derive(Debug)]
pub(crate) struct WelcomePanel {
    lang: Lang,
    lines: Vec<(String, Emphasis)>,
    offer: Option<Offer>,
}

/// The imports and the login the screen offers, all checked at first (decision L13-4).
#[derive(Debug)]
struct Offer {
    host: Arc<dyn Onboarding>,
    detected: Vec<Detected>,
    /// One per tool found, then one for the login when it is offered.
    checked: Vec<bool>,
    login: bool,
    focus: usize,
}

impl Offer {
    fn rows(&self) -> usize {
        self.checked.len()
    }
}

impl WelcomePanel {
    pub(crate) fn new(report: &Report<'_>) -> Self {
        let lang = report.lang();
        let mut lines = Vec::new();
        for section in report.sections() {
            let (heading, body) = if section.is_alert() {
                (Emphasis::Error, Emphasis::Error)
            } else {
                (Emphasis::Heading, Emphasis::Plain)
            };
            lines.push((section.title().to_owned(), heading));
            lines.extend(
                section
                    .lines()
                    .iter()
                    .map(|line| (format!("  {line}"), body)),
            );
            lines.push((String::new(), Emphasis::Plain));
        }
        lines.extend(welcome::notes(lang).map(|note| (note.to_owned(), Emphasis::Dim)));
        Self {
            lang,
            lines,
            offer: None,
        }
    }

    /// The same screen, offering what `host` found to import and, when no account is found, the
    /// login. Nothing to offer leaves the screen as it is.
    pub(crate) fn with_onboarding(mut self, host: Arc<dyn Onboarding>) -> Self {
        let detected = host.detected();
        let login = host.needs_login();
        if detected.is_empty() && !login {
            return self;
        }
        let checked = vec![true; detected.len() + usize::from(login)];
        self.offer = Some(Offer {
            host,
            detected,
            checked,
            login,
            focus: 0,
        });
        self
    }

    pub(crate) fn handle(&mut self, action: &Action) -> Choice {
        match (action, self.offer.as_mut()) {
            (Action::Submit, _) => Choice::Accept,
            (Action::Interrupt, Some(_)) => Choice::Skip,
            (Action::Interrupt, None) => Choice::Accept,
            (Action::Insert('c' | 'C'), _) => Choice::Adjust,
            (Action::Up, Some(offer)) => {
                offer.focus = offer.focus.saturating_sub(1);
                Choice::Stay
            }
            (Action::Down, Some(offer)) => {
                offer.focus = (offer.focus + 1).min(offer.rows().saturating_sub(1));
                Choice::Stay
            }
            (Action::Insert(' '), Some(offer)) => {
                if let Some(checked) = offer.checked.get_mut(offer.focus) {
                    *checked = !*checked;
                }
                Choice::Stay
            }
            _ => Choice::Stay,
        }
    }

    /// Imports what is checked; what was done, and whether the login is checked.
    pub(crate) fn run(&self) -> (Option<String>, bool) {
        let Some(offer) = &self.offer else {
            return (None, false);
        };
        let chosen = (0..offer.detected.len())
            .filter(|index| offer.checked[*index])
            .collect::<Vec<_>>();
        let done = (!chosen.is_empty()).then(|| offer.host.import(&chosen));
        let login = offer.login && offer.checked.last().copied().unwrap_or(false);
        (done, login)
    }

    pub(crate) fn screen(&self) -> Screen {
        let mut lines = self.lines.clone();
        let mut focus = 0;
        let mut keys = welcome::panel_keys(self.lang);
        if let Some(offer) = &self.offer {
            keys = welcome::onboarding_keys(self.lang);
            let mark = |row: usize| match offer.checked[row] {
                true => "[x]",
                false => "[ ]",
            };
            let emphasis = |row: usize| match row == offer.focus {
                true => Emphasis::Selected,
                false => Emphasis::Plain,
            };
            let mut offered = Vec::new();
            if !offer.detected.is_empty() {
                offered.push((welcome::import(self.lang).to_owned(), Emphasis::Heading));
            }
            for (row, tool) in offer.detected.iter().enumerate() {
                if row == offer.focus {
                    focus = offered.len();
                }
                offered.push((format!("  {} {}", mark(row), tool.name), emphasis(row)));
                offered.extend(
                    tool.items
                        .iter()
                        .map(|item| (format!("      {item}"), Emphasis::Dim)),
                );
            }
            if offer.login {
                let row = offer.detected.len();
                offered.push((String::new(), Emphasis::Plain));
                if row == offer.focus {
                    focus = offered.len();
                }
                offered.push((
                    format!("  {} {}", mark(row), welcome::login(self.lang)),
                    emphasis(row),
                ));
            }
            offered.push((String::new(), Emphasis::Plain));
            focus += lines.len();
            // The offer before the notes, which stay last.
            let notes = welcome::notes(self.lang).count();
            let at = lines.len().saturating_sub(notes);
            lines.splice(at..at, offered);
        }
        Screen {
            title: welcome::title(self.lang).to_owned(),
            lines,
            focus,
            keys,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tmrw_config::{Disk, Machine, Memory, Role, Tool, Tuning};

    use super::*;

    fn panel(lang: Lang, free_disk_mb: u64) -> WelcomePanel {
        let machine = Machine::new(
            8,
            Some(Memory::new(16_000, 9_000)),
            None,
            Some(Disk::new(PathBuf::from("/data"), 500_000, free_disk_mb)),
            vec![Tool::missing("bwrap", Role::Required)],
        );
        let tuning = Tuning::automatic(&machine);
        WelcomePanel::new(&Report::new(&machine, &tuning, lang))
    }

    #[test]
    fn the_screen_shows_the_machine_the_proposal_and_the_problems() {
        let screen = panel(Lang::En, 400_000).screen();

        assert_eq!(screen.title, "Welcome to tmrw");
        let text: Vec<&str> = screen.lines.iter().map(|(line, _)| line.as_str()).collect();
        assert_eq!(text[0], "Detected machine");
        assert!(text.contains(&"  CPU: 8 cores"));
        assert!(text.contains(&"  Concurrent subagents: 7"));
        let problems = text.iter().position(|line| *line == "Problems").unwrap();
        assert!(text[problems + 1].starts_with("  bwrap is not installed"));
        assert_eq!(screen.lines[problems].1, Emphasis::Error);
        assert_eq!(screen.lines[0].1, Emphasis::Heading);
    }

    #[test]
    fn without_a_problem_there_is_no_problems_section_and_the_words_follow_the_language() {
        let machine = Machine::new(2, None, None, None, vec![]);
        let tuning = Tuning::automatic(&machine);
        let panel = WelcomePanel::new(&Report::new(&machine, &tuning, Lang::Fr));

        let screen = panel.screen();

        assert_eq!(screen.title, "Bienvenue dans tmrw");
        assert!(screen.lines.iter().all(|(line, _)| line != "Problèmes"));
        assert!(screen.keys.starts_with("Entrée accepte"));
    }

    #[test]
    fn enter_and_escape_accept_and_c_adjusts_and_the_rest_does_nothing() {
        let mut panel = panel(Lang::En, 400_000);

        assert_eq!(panel.handle(&Action::Submit), Choice::Accept);
        assert_eq!(panel.handle(&Action::Interrupt), Choice::Accept);
        assert_eq!(panel.handle(&Action::Insert('c')), Choice::Adjust);
        assert_eq!(panel.handle(&Action::Insert('x')), Choice::Stay);
        assert_eq!(panel.handle(&Action::Down), Choice::Stay);
    }
}

//! The screen of the first launch: the machine that was detected and the configuration that goes
//! with it, to accept or to adjust. The values are the `auto` ones of the schema of `tmrw-config`:
//! accepting writes nothing, they are worked out again at each start; adjusting opens `/config`.
//! Like [`ConfigPanel`](crate::config_panel::ConfigPanel), the panel knows neither the terminal nor
//! the keyboard: [`App`](crate::App) feeds it [`Action`]s and the view draws its [`Screen`].

use tmrw_config::{Lang, Localized, Report};

use crate::app::Action;
use crate::config_panel::{Emphasis, Screen};

/// What the person chose.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Stay,
    /// Keep the proposal.
    Accept,
    /// Look at the settings.
    Adjust,
}

const TITLE: Localized = Localized::new("Bienvenue dans tmrw", "Welcome to tmrw");
const KEYS: Localized = Localized::new(
    "Entrée accepte · c ajuste dans /config · Échap ferme",
    "Enter accepts · c adjusts in /config · Esc closes",
);
const NOTES: [Localized; 2] = [
    Localized::new(
        "Les valeurs « auto » sont recalculées à chaque démarrage.",
        "The `auto` values are worked out again at each start.",
    ),
    Localized::new(
        "Une valeur posée à la main l'emporte. `tmrw doctor` redonne ce profil.",
        "A value set by hand wins. `tmrw doctor` shows this profile again.",
    ),
];

#[derive(Debug)]
pub(crate) struct WelcomePanel {
    lang: Lang,
    lines: Vec<(String, Emphasis)>,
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
        lines.extend(
            NOTES
                .iter()
                .map(|note| (note.get(lang).to_owned(), Emphasis::Dim)),
        );
        Self { lang, lines }
    }

    pub(crate) fn handle(&self, action: &Action) -> Choice {
        match action {
            Action::Submit | Action::Interrupt => Choice::Accept,
            Action::Insert('c' | 'C') => Choice::Adjust,
            _ => Choice::Stay,
        }
    }

    pub(crate) fn screen(&self) -> Screen {
        Screen {
            title: TITLE.get(self.lang).to_owned(),
            lines: self.lines.clone(),
            focus: 0,
            keys: KEYS.get(self.lang),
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
        let panel = panel(Lang::En, 400_000);

        assert_eq!(panel.handle(&Action::Submit), Choice::Accept);
        assert_eq!(panel.handle(&Action::Interrupt), Choice::Accept);
        assert_eq!(panel.handle(&Action::Insert('c')), Choice::Adjust);
        assert_eq!(panel.handle(&Action::Insert('x')), Choice::Stay);
        assert_eq!(panel.handle(&Action::Down), Choice::Stay);
    }
}

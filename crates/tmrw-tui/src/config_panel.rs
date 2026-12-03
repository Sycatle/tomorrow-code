//! `/config`: the settings of the schema of `tmrw-config`, grouped; the value of one is edited,
//! checked as it is entered, and saved in the scope the user picks. The panel knows neither the
//! terminal nor the keyboard: [`App`] feeds it [`Action`]s and the view draws its [`Screen`].
//!
//! [`App`]: crate::App

use std::sync::Arc;

use tmrw_config::{Effective, Lang, Localized, Origin, Scope, Setting, SettingsStore};

use crate::app::Action;

/// How a line of the panel stands out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Emphasis {
    Plain,
    Heading,
    Selected,
    Dim,
    Error,
}

/// What the view draws: a title, lines, the line to keep in sight, and a line of keys.
#[derive(Debug)]
pub(crate) struct Screen {
    pub title: String,
    pub lines: Vec<(String, Emphasis)>,
    pub focus: usize,
    pub keys: &'static str,
}

/// What became of an action, for the screen around the panel.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Stay,
    Close,
    /// A value was written: what to tell the user.
    Saved(String),
}

/// What the user is typing for one setting.
#[derive(Debug)]
struct Edit {
    setting: &'static Setting,
    input: String,
    error: Option<String>,
}

/// Where the checked value goes.
#[derive(Debug)]
struct Choice {
    edit: Edit,
    scopes: Vec<Scope>,
    selected: usize,
    error: Option<String>,
}

#[derive(Debug)]
enum Stage {
    Browse,
    Edit(Edit),
    Scope(Choice),
}

#[derive(Debug)]
pub(crate) struct ConfigPanel {
    store: Arc<SettingsStore>,
    lang: Lang,
    settings: Vec<Effective>,
    selected: usize,
    stage: Stage,
}

const TITLE: Localized = Localized::new("Réglages", "Settings");
const BROWSE_KEYS: Localized = Localized::new(
    "↑↓ choisir · Entrée modifier · Échap ferme",
    "↑↓ move · Enter edits · Esc closes",
);
const EDIT_KEYS: Localized = Localized::new(
    "Entrée valide · ←→ change un choix · Échap annule",
    "Enter checks · ←→ changes a choice · Esc cancels",
);
const SCOPE_KEYS: Localized = Localized::new(
    "↑↓ choisir · Entrée enregistre · Échap revient",
    "↑↓ move · Enter saves · Esc goes back",
);

impl ConfigPanel {
    /// # Errors
    /// A settings file cannot be read: the message says which.
    pub(crate) fn open(store: Arc<SettingsStore>, lang: Lang) -> Result<Self, String> {
        let mut panel = Self {
            store,
            lang,
            settings: Vec::new(),
            selected: 0,
            stage: Stage::Browse,
        };
        panel.refresh()?;
        Ok(panel)
    }

    fn refresh(&mut self) -> Result<(), String> {
        let groups = self.store.list(None).map_err(|error| error.to_string())?;
        self.settings = groups.into_iter().flat_map(|(_, list)| list).collect();
        self.selected = self.selected.min(self.settings.len().saturating_sub(1));
        Ok(())
    }

    pub(crate) fn handle(&mut self, action: &Action) -> Outcome {
        match std::mem::replace(&mut self.stage, Stage::Browse) {
            Stage::Browse => self.browse(action),
            Stage::Edit(edit) => self.edit(edit, action),
            Stage::Scope(choice) => self.choose(choice, action),
        }
    }

    fn browse(&mut self, action: &Action) -> Outcome {
        match action {
            Action::Up | Action::ScrollUp(_) => self.selected = self.selected.saturating_sub(1),
            Action::Down | Action::ScrollDown(_) => {
                self.selected = (self.selected + 1).min(self.settings.len().saturating_sub(1));
            }
            Action::Submit => {
                if let Some(effective) = self.settings.get(self.selected) {
                    self.stage = Stage::Edit(Edit {
                        setting: effective.setting(),
                        input: current_input(effective),
                        error: None,
                    });
                }
            }
            Action::Interrupt | Action::Insert('q') => return Outcome::Close,
            _ => {}
        }
        Outcome::Stay
    }

    fn edit(&mut self, mut edit: Edit, action: &Action) -> Outcome {
        match action {
            Action::Insert(ch) if !ch.is_control() => {
                edit.input.push(*ch);
                edit.error = None;
            }
            Action::Paste(text) => {
                edit.input
                    .extend(text.chars().filter(|ch| !ch.is_control()));
                edit.error = None;
            }
            Action::Backspace => {
                edit.input.pop();
                edit.error = None;
            }
            Action::Left => step(&mut edit, false),
            Action::Right => step(&mut edit, true),
            Action::Interrupt => return Outcome::Stay,
            Action::Submit => return self.check(edit),
            _ => {}
        }
        self.stage = Stage::Edit(edit);
        Outcome::Stay
    }

    /// The value typed is checked, then saved, or the scope is asked when several fit.
    fn check(&mut self, mut edit: Edit) -> Outcome {
        if let Err(error) = edit.setting.parse(&edit.input) {
            edit.error = Some(error.to_string());
            self.stage = Stage::Edit(edit);
            return Outcome::Stay;
        }
        // An objective is not known to the terminal: only the user and the project are offered.
        let scopes: Vec<Scope> = [Scope::User, Scope::Project]
            .into_iter()
            .filter(|scope| edit.setting.allows(scope))
            .collect();
        let decided = self
            .settings
            .iter()
            .find(|effective| effective.setting().key() == edit.setting.key())
            .and_then(Effective::decided_by);
        let selected = scopes
            .iter()
            .position(|scope| Some(scope) == decided)
            .unwrap_or(0);
        let choice = Choice {
            edit,
            scopes,
            selected,
            error: None,
        };
        if choice.scopes.len() <= 1 {
            self.save(choice)
        } else {
            self.stage = Stage::Scope(choice);
            Outcome::Stay
        }
    }

    fn choose(&mut self, mut choice: Choice, action: &Action) -> Outcome {
        match action {
            Action::Up => choice.selected = choice.selected.saturating_sub(1),
            Action::Down => {
                choice.selected = (choice.selected + 1).min(choice.scopes.len() - 1);
            }
            Action::Interrupt => {
                self.stage = Stage::Edit(choice.edit);
                return Outcome::Stay;
            }
            Action::Submit => return self.save(choice),
            _ => {}
        }
        self.stage = Stage::Scope(choice);
        Outcome::Stay
    }

    fn save(&mut self, mut choice: Choice) -> Outcome {
        let Some(scope) = choice.scopes.get(choice.selected).cloned() else {
            self.stage = Stage::Edit(choice.edit);
            return Outcome::Stay;
        };
        let key = choice.edit.setting.key();
        match self.store.set(key, &choice.edit.input, &scope) {
            Ok(()) => match self.refresh() {
                Ok(()) => Outcome::Saved(format!(
                    "{key} set in {scope}: {}",
                    self.store.file_of(&scope).display()
                )),
                Err(error) => Outcome::Saved(format!("{key} set in {scope}, but: {error}")),
            },
            Err(error) => {
                choice.error = Some(error.to_string());
                self.stage = Stage::Scope(choice);
                Outcome::Stay
            }
        }
    }

    pub(crate) fn screen(&self) -> Screen {
        let lang = self.lang;
        let (lines, focus, keys) = match &self.stage {
            Stage::Browse => {
                let (lines, focus) = self.list();
                (lines, focus, BROWSE_KEYS)
            }
            Stage::Edit(edit) => (self.form(edit), 0, EDIT_KEYS),
            Stage::Scope(choice) => (self.scopes(choice), 0, SCOPE_KEYS),
        };
        Screen {
            title: TITLE.get(lang).to_owned(),
            lines,
            focus,
            keys: keys.get(lang),
        }
    }

    /// The settings by group, the selected one marked, and what it is for below.
    fn list(&self) -> (Vec<(String, Emphasis)>, usize) {
        let lang = self.lang;
        let mut lines = Vec::new();
        let mut focus = 0;
        let mut group = None;
        for (at, effective) in self.settings.iter().enumerate() {
            let setting = effective.setting();
            if group != Some(setting.group()) {
                group = Some(setting.group());
                if !lines.is_empty() {
                    lines.push((String::new(), Emphasis::Plain));
                }
                lines.push((setting.group().name(lang).to_owned(), Emphasis::Heading));
            }
            let selected = at == self.selected;
            if selected {
                focus = lines.len();
            }
            lines.push((
                format!(
                    "{} {}  {} = {}  [{}]",
                    if selected { "›" } else { " " },
                    setting.label(lang),
                    setting.key(),
                    effective.shown(),
                    origin(effective),
                ),
                if selected {
                    Emphasis::Selected
                } else {
                    Emphasis::Plain
                },
            ));
        }
        if let Some(effective) = self.settings.get(self.selected) {
            lines.push((String::new(), Emphasis::Plain));
            lines.push((
                effective.setting().description(lang).to_owned(),
                Emphasis::Dim,
            ));
        }
        (lines, focus)
    }

    fn form(&self, edit: &Edit) -> Vec<(String, Emphasis)> {
        let lang = self.lang;
        let setting = edit.setting;
        let mut lines = vec![
            (
                format!("{} ({})", setting.label(lang), setting.key()),
                Emphasis::Heading,
            ),
            (setting.description(lang).to_owned(), Emphasis::Dim),
            (String::new(), Emphasis::Plain),
            (
                format!("{} {}", expects(lang), setting.kind().expects()),
                Emphasis::Dim,
            ),
            (format!("› {}▏", edit.input), Emphasis::Selected),
        ];
        if let Some(error) = &edit.error {
            lines.push((error.clone(), Emphasis::Error));
        }
        lines
    }

    fn scopes(&self, choice: &Choice) -> Vec<(String, Emphasis)> {
        let lang = self.lang;
        let mut lines = vec![
            (
                format!("{} = {}", choice.edit.setting.key(), choice.edit.input),
                Emphasis::Heading,
            ),
            (save_in(lang).to_owned(), Emphasis::Dim),
        ];
        for (at, scope) in choice.scopes.iter().enumerate() {
            let selected = at == choice.selected;
            lines.push((
                format!(
                    "{} {scope}  {}",
                    if selected { "›" } else { " " },
                    self.store.file_of(scope).display()
                ),
                if selected {
                    Emphasis::Selected
                } else {
                    Emphasis::Plain
                },
            ));
        }
        if let Some(error) = &choice.error {
            lines.push((error.clone(), Emphasis::Error));
        }
        lines
    }
}

fn expects(lang: Lang) -> &'static str {
    Localized::new("Attendu :", "Expects:").get(lang)
}

fn save_in(lang: Lang) -> &'static str {
    Localized::new("Enregistrer dans :", "Save in:").get(lang)
}

/// The text a setting starts from when it is edited.
fn current_input(effective: &Effective) -> String {
    match effective.value() {
        None => String::new(),
        Some(_) => effective.typed(),
    }
}

/// The next (or previous) word of a closed list, for a setting that has one.
fn step(edit: &mut Edit, forward: bool) {
    let Some(options) = edit.setting.kind().options() else {
        return;
    };
    let at = options.iter().position(|option| *option == edit.input);
    let next = match (at, forward) {
        (None, _) => 0,
        (Some(at), true) => (at + 1) % options.len(),
        (Some(at), false) => (at + options.len() - 1) % options.len(),
    };
    edit.input = options[next].to_owned();
    edit.error = None;
}

fn origin(effective: &Effective) -> String {
    match effective.origin() {
        Origin::Default => "default".to_owned(),
        Origin::Scopes(scopes) => scopes
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" + "),
    }
}

#[cfg(test)]
mod tests {
    use tmrw_config::Schema;

    use super::*;

    struct Fixture {
        user: tempfile::TempDir,
        project: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                user: tempfile::tempdir().unwrap(),
                project: tempfile::tempdir().unwrap(),
            }
        }

        fn panel(&self) -> ConfigPanel {
            let store =
                SettingsStore::open(Schema::builtin(), self.project.path(), self.user.path());
            ConfigPanel::open(Arc::new(store), Lang::En).unwrap()
        }
    }

    fn type_text(panel: &mut ConfigPanel, text: &str) {
        for ch in text.chars() {
            panel.handle(&Action::Insert(ch));
        }
    }

    fn texts(panel: &ConfigPanel) -> Vec<String> {
        panel
            .screen()
            .lines
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    #[test]
    fn the_list_is_grouped_and_marks_the_selected_setting() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel();

        let lines = texts(&panel);
        assert_eq!(lines[0], "Accounts");
        assert_eq!(
            lines[1],
            "› Default account  account = (not set)  [default]"
        );
        assert_eq!(lines[2], "");
        let setting = |line: &str| line.starts_with("  ") || line.starts_with('›');
        // The list ends at its last setting; the description of the selected one follows.
        let end = lines.iter().rposition(|line| setting(line)).unwrap();
        let groups: Vec<&str> = lines[..end]
            .iter()
            .filter(|line| !line.is_empty() && !line.starts_with(' ') && !line.starts_with('›'))
            .map(String::as_str)
            .collect();
        assert_eq!(
            groups,
            [
                "Accounts",
                "Models and endpoints",
                "Context",
                "Agents and parallelism",
                "Advanced",
                "Interface"
            ]
        );
        assert_eq!(panel.screen().focus, 1);

        // Down goes from setting to setting over the group titles and stops at the last one.
        let settings: Vec<usize> = (0..=end).filter(|&at| setting(&lines[at])).collect();
        for &focus in &settings[1..] {
            panel.handle(&Action::Down);
            assert_eq!(panel.screen().focus, focus);
        }
        panel.handle(&Action::Down);
        assert_eq!(
            panel.screen().focus,
            *settings.last().unwrap(),
            "it stops at the last setting"
        );
    }

    #[test]
    fn a_value_is_checked_then_saved_in_the_chosen_scope() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel();

        panel.handle(&Action::Submit);
        // An empty text is refused, with the reason, and the form stays.
        assert_eq!(panel.handle(&Action::Submit), Outcome::Stay);
        let lines = texts(&panel);
        assert!(
            lines.iter().any(|line| line.contains("expected a text")),
            "{lines:?}"
        );

        type_text(&mut panel, "max");
        panel.handle(&Action::Submit);
        // The user and the project both fit: the scope is asked, the user first.
        let lines = texts(&panel);
        assert!(lines[2].starts_with("› user"), "{lines:?}");
        panel.handle(&Action::Down);
        let Outcome::Saved(told) = panel.handle(&Action::Submit) else {
            panic!("not saved: {:?}", texts(&panel));
        };

        assert!(told.starts_with("account set in project: "), "{told}");
        let saved =
            std::fs::read_to_string(fixture.project.path().join(".tmrw/tmrw.jsonc")).unwrap();
        assert_eq!(saved, "{\n  \"account\": \"max\"\n}\n");
        assert!(texts(&panel)[1].contains("account = max  [project]"));
    }

    #[test]
    fn escape_goes_back_one_step_then_closes() {
        let fixture = Fixture::new();
        let mut panel = fixture.panel();

        panel.handle(&Action::Submit);
        type_text(&mut panel, "max");
        panel.handle(&Action::Submit);
        assert_eq!(panel.handle(&Action::Interrupt), Outcome::Stay);
        assert!(texts(&panel).iter().any(|line| line.contains("› max")));
        assert_eq!(panel.handle(&Action::Interrupt), Outcome::Stay);
        assert_eq!(texts(&panel)[0], "Accounts");
        assert_eq!(panel.handle(&Action::Interrupt), Outcome::Close);
        assert!(!fixture.user.path().join("tmrw.jsonc").exists());
    }

    #[test]
    fn editing_starts_from_the_current_value_and_keeps_the_comments() {
        let fixture = Fixture::new();
        std::fs::write(
            fixture.user.path().join("tmrw.jsonc"),
            "{\n  // mine\n  \"account\": \"old\"\n}\n",
        )
        .unwrap();
        let mut panel = fixture.panel();

        panel.handle(&Action::Submit);
        assert!(texts(&panel).iter().any(|line| line == "› old▏"));
        for _ in 0..3 {
            panel.handle(&Action::Backspace);
        }
        type_text(&mut panel, "new");
        panel.handle(&Action::Submit);
        // The scope that decides the value is the one offered first.
        let Outcome::Saved(_) = panel.handle(&Action::Submit) else {
            panic!("not saved");
        };

        let saved = std::fs::read_to_string(fixture.user.path().join("tmrw.jsonc")).unwrap();
        assert_eq!(saved, "{\n  // mine\n  \"account\": \"new\"\n}\n");
    }

    #[test]
    fn a_broken_file_keeps_the_panel_from_opening() {
        let fixture = Fixture::new();
        std::fs::write(fixture.user.path().join("tmrw.jsonc"), "{ nope").unwrap();
        let store = SettingsStore::open(
            Schema::builtin(),
            fixture.project.path(),
            fixture.user.path(),
        );

        let error = ConfigPanel::open(Arc::new(store), Lang::En).unwrap_err();

        assert!(error.contains("not valid JSONC"), "{error}");
    }

    #[test]
    fn the_labels_follow_the_language() {
        let fixture = Fixture::new();
        let store = SettingsStore::open(
            Schema::builtin(),
            fixture.project.path(),
            fixture.user.path(),
        );
        let panel = ConfigPanel::open(Arc::new(store), Lang::Fr).unwrap();

        let screen = panel.screen();

        assert_eq!(screen.title, "Réglages");
        assert_eq!(screen.lines[0].0, "Comptes et bascule");
    }
}

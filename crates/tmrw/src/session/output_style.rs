//! The output style of a session: `outputStyle` of the settings, which `/output-style` lists and
//! changes as Claude Code 2.1.330 does, saving the choice in the project's local settings.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use tmrw_context::{DEFAULT_STYLE, OutputStyles, StyleTeller};
use tmrw_core::{Recalled, Reminders, Step};
use tmrw_policy::SettingsFiles;

/// The words that list the styles instead of naming one, as in Claude Code.
const LISTING: [&str; 16] = [
    "help", "-h", "--help", "list", "show", "display", "current", "view", "get", "check",
    "describe", "print", "version", "about", "status", "?",
];

/// The styles of the session and the one its settings choose, shared by `/output-style` and
/// what the model is told after each step.
#[derive(Debug, Clone)]
pub struct StyleChoice {
    styles: Arc<OutputStyles>,
    chosen: Arc<Mutex<String>>,
    /// Where `/output-style` saves the choice: `.claude/settings.local.json` of the project.
    local: PathBuf,
    /// Where the settings are read again: a change made outside the session counts at the next
    /// step.
    source: Option<(PathBuf, PathBuf, tmrw_policy::SettingLayers)>,
}

impl StyleChoice {
    /// `outputStyle` of the most specific settings file of the project `root` and of the user's
    /// `config_dir` that sets it, else `default`.
    pub fn read(
        styles: OutputStyles,
        root: &Path,
        config_dir: Option<&Path>,
        layers: &tmrw_policy::SettingLayers,
    ) -> Self {
        let source = config_dir.map(|dir| (root.to_owned(), dir.to_owned(), layers.clone()));
        let chosen =
            Self::settings_choice(source.as_ref()).unwrap_or_else(|| DEFAULT_STYLE.to_owned());
        Self {
            styles: Arc::new(styles),
            chosen: Arc::new(Mutex::new(chosen)),
            local: root.join(".claude").join("settings.local.json"),
            source,
        }
    }

    fn settings_choice(
        source: Option<&(PathBuf, PathBuf, tmrw_policy::SettingLayers)>,
    ) -> Option<String> {
        let (root, config_dir, layers) = source?;
        let found = layers.apply(SettingsFiles::read(root, config_dir));
        found.files().iter().rev().find_map(|file| {
            let json = serde_json::from_str::<Value>(file.json()).ok()?;
            json.get("outputStyle")?
                .as_str()
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
    }

    /// Takes the style the settings now choose, `default` when none does.
    fn refresh(&self) {
        if self.source.is_none() {
            return;
        }
        let name =
            Self::settings_choice(self.source.as_ref()).unwrap_or_else(|| DEFAULT_STYLE.to_owned());
        *self.chosen.lock().unwrap_or_else(PoisonError::into_inner) = name;
    }

    /// The name the settings choose.
    pub fn chosen(&self) -> String {
        self.chosen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `/output-style args`: the styles listed, or the one named chosen and saved.
    pub fn command(&self, args: &str) -> String {
        let current = self.chosen();
        let typed = args.trim();
        let Some(name) = (!typed.is_empty())
            .then(|| self.styles.named(typed))
            .flatten()
        else {
            let lowered = typed.to_lowercase();
            if !typed.is_empty() && !LISTING.contains(&lowered.as_str()) {
                return format!(
                    "Unknown output style \"{typed}\". Available styles: {}",
                    self.styles.names().collect::<Vec<_>>().join(", ")
                );
            }
            return self.listing(&current);
        };
        if name == current {
            return format!("Output style is already {name}");
        }
        if let Err(error) = self.save(name) {
            return format!("Couldn't save output style: {error}");
        }
        name.clone_into(&mut self.chosen.lock().unwrap_or_else(PoisonError::into_inner));
        format!("Output style set to {name}")
    }

    fn listing(&self, current: &str) -> String {
        let rows = self
            .styles
            .described()
            .map(|(name, description)| {
                let mark = match name == current {
                    true => " (current)",
                    false => "",
                };
                match description {
                    Some(description) => format!("- {name}{mark}: {description}"),
                    None => format!("- {name}{mark}"),
                }
            })
            .collect::<Vec<_>>();
        format!(
            "Output style: {current}\n\nAvailable styles:\n{}\n\nUsage: /output-style <style>",
            rows.join("\n")
        )
    }

    /// Writes `outputStyle` into the local settings, the rest of the file as it was.
    fn save(&self, name: &str) -> Result<(), String> {
        let text = match std::fs::read_to_string(&self.local) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
            Err(error) => return Err(error.to_string()),
        };
        let text = match text.trim() {
            "" => "{}".to_owned(),
            _ => text,
        };
        let mut document = tmrw_config::Document::new(text);
        document
            .set(&["outputStyle"], &Value::from(name))
            .map_err(|error| error.to_string())?;
        if let Some(dir) = self.local.parent() {
            std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        }
        std::fs::write(&self.local, document.text()).map_err(|error| error.to_string())
    }

    /// What tells the model the style of a conversation whose past is `past`.
    pub fn reminders(&self, past: &[Recalled]) -> StyleReminders {
        let notices = past.iter().filter_map(|recalled| match recalled {
            Recalled::Notice(text) => Some(text.as_str()),
            Recalled::Prompt => None,
        });
        StyleReminders {
            choice: self.clone(),
            teller: StyleTeller::new(notices),
        }
    }
}

/// The style's instructions when it changes, and its line after each step.
pub struct StyleReminders {
    choice: StyleChoice,
    teller: StyleTeller,
}

impl Reminders for StyleReminders {
    fn after(&mut self, _step: Step<'_>) -> Option<String> {
        self.choice.refresh();
        let parts = self.teller.tell(&self.choice.styles, &self.choice.chosen());
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_style_lists_the_styles_then_saves_the_one_named_in_the_local_settings() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join(".claude/settings.local.json");
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, "{\n  \"model\": \"opus\"\n}\n").unwrap();
        let choice = StyleChoice::read(
            OutputStyles::builtin(),
            dir.path(),
            Some(&dir.path().join("home")),
            &Default::default(),
        );

        let listing = choice.command("");
        assert!(
            listing.starts_with(
                "Output style: default\n\nAvailable styles:\n- default (current)\n- Proactive: \
                 Claude executes immediately"
            ),
            "{listing}"
        );
        assert!(listing.ends_with("\n\nUsage: /output-style <style>"));
        assert_eq!(choice.command("list"), listing);
        assert_eq!(
            choice.command("pirate"),
            "Unknown output style \"pirate\". Available styles: default, Proactive, Concise, \
             Explanatory, Learning"
        );
        assert_eq!(
            choice.command("explanatory"),
            "Output style set to Explanatory"
        );
        assert_eq!(choice.chosen(), "Explanatory");
        let saved = std::fs::read_to_string(&local).unwrap();
        assert!(saved.contains("\"model\": \"opus\""), "{saved}");
        assert!(
            saved.contains("\"outputStyle\": \"Explanatory\""),
            "{saved}"
        );
        assert_eq!(
            choice.command("Explanatory"),
            "Output style is already Explanatory"
        );
        let again = StyleChoice::read(
            OutputStyles::builtin(),
            dir.path(),
            Some(&dir.path().join("home")),
            &Default::default(),
        );
        assert_eq!(again.chosen(), "Explanatory");
    }
}

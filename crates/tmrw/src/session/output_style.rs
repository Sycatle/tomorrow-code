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
        let chosen = config_dir
            .map(|config_dir| layers.apply(SettingsFiles::read(root, config_dir)))
            .and_then(|found| {
                found.files().iter().rev().find_map(|file| {
                    let json = serde_json::from_str::<Value>(file.json()).ok()?;
                    json.get("outputStyle")?
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                })
            })
            .unwrap_or_else(|| DEFAULT_STYLE.to_owned());
        Self {
            styles: Arc::new(styles),
            chosen: Arc::new(Mutex::new(chosen)),
            local: root.join(".claude").join("settings.local.json"),
        }
    }

    /// What `initialize` tells before the session is opened: the style the settings of `cwd`
    /// choose among the styles of the user and the project (the plugins are not loaded yet).
    pub fn early(
        cwd: &Path,
        vars: &std::collections::HashMap<String, String>,
        layers: &tmrw_policy::SettingLayers,
    ) -> Value {
        let set = |name: &str| {
            vars.get(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = set("HOME");
        let config_dir =
            set("CLAUDE_CONFIG_DIR").or_else(|| home.as_ref().map(|home| home.join(".claude")));
        let root = tmrw_config::project_root(cwd, home.as_deref());
        Self::read(
            OutputStyles::load(&tmrw_context::StyleFolders::new(
                config_dir.as_deref(),
                &root,
                cwd,
                Vec::new(),
            )),
            &root,
            config_dir.as_deref(),
            layers,
        )
        .told()
    }

    /// The name the settings choose.
    pub fn chosen(&self) -> String {
        self.chosen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The style in force and the names a client may choose, as `initialize` tells them.
    pub fn told(&self) -> Value {
        serde_json::json!({
            "output_style": self.chosen(),
            "available_output_styles": self.styles.names().collect::<Vec<_>>(),
        })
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
            waiting: None,
        }
    }
}

/// The style's instructions when it changes, and its line after each step.
pub struct StyleReminders {
    choice: StyleChoice,
    teller: StyleTeller,
    /// The background tasks of the tree, and the session whose tasks count.
    waiting: Option<(std::sync::Arc<tmrw_tools::Background>, String)>,
}

impl StyleReminders {
    /// The line after each step says to wait for the notification while a background task or a
    /// monitor of `session` runs, as Claude Code's Proactive says it.
    #[must_use]
    pub fn waiting_on(
        mut self,
        background: std::sync::Arc<tmrw_tools::Background>,
        session: String,
    ) -> Self {
        self.waiting = Some((background, session));
        self
    }
}

impl Reminders for StyleReminders {
    fn after(&mut self, _step: Step<'_>) -> Option<String> {
        let waiting = self
            .waiting
            .as_ref()
            .is_some_and(|(background, session)| background.running(session) > 0);
        let parts = self
            .teller
            .tell(&self.choice.styles, &self.choice.chosen(), waiting);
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

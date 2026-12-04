//! How the terminal client looks and answers: its language, its theme, its keys and the command of
//! its status line. Each comes from a setting of tmrw (`lang`, `theme`, `keybindings`, `statusLine`,
//! in `tmrw.jsonc`)
//! and, under it, from the file of Claude Code that says the same thing (ADR 0019: tmrw reads
//! those and writes none). Read once, when the client starts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tmrw_config::{Lang, Origin, Scope, SettingsStore};

use crate::trust::FolderTrust;
use tmrw_tui::{Keymap, NotifChannel, Spinner, StatusCommand, Theme};

/// What the screen is given at the start.
pub struct Interface {
    /// The `lang` setting, else the locale of the run.
    pub lang: Lang,
    pub theme: Theme,
    /// The theme's name, for `/theme` to mark.
    pub theme_name: String,
    /// The folders of the custom themes: tmrw's own, then `~/.claude/themes`.
    pub theme_dirs: Vec<PathBuf>,
    pub keymap: Keymap,
    pub status_command: Option<StatusCommand>,
    /// `discordPresence`: the adapter that gets the activity of the session, off when unset.
    pub presence_command: Option<String>,
    /// `verbose` of `~/.claude.json`: the turns that end stay open on the screen.
    pub verbose: bool,
    /// `awaySummaryEnabled` of Claude Code's settings: a recap greets the person who comes back.
    pub away_recap: bool,
    /// `promptSuggestionEnabled` of Claude Code's settings: the next prompt is suggested.
    pub prompt_suggestion: bool,
    /// `preferredNotifChannel` of `~/.claude.json`: how a notification reaches the person.
    pub notif_channel: NotifChannel,
    /// The verbs, tips and motion of the wait (`spinnerVerbs`, `spinnerTipsEnabled`,
    /// `spinnerTipsOverride`, `prefersReducedMotion`, `CLAUDE_CODE_ACCESSIBILITY`).
    pub spinner: Spinner,
    /// `scrollSpeed`: lines a notch of the wheel scrolls.
    pub scroll_speed: Option<u64>,
    /// `voiceEnabled` and `voice`: the dictation.
    pub voice: tmrw_tui::VoiceSettings,
    /// `showThinkingSummaries`: the thoughts show their text.
    pub thinking_summaries: bool,
    /// `editorMode: "vim"` of tmrw, else of `~/.claude.json`: the input starts in vim mode.
    pub vim: bool,
    /// `hideVimModeIndicator`: no `-- INSERT --` under the input.
    pub hide_vim_indicator: bool,
    /// What could not be read: a file that is not JSON, a key that is not one, an unknown theme.
    pub warnings: Vec<String>,
}

/// Where Claude Code keeps what the interface reads.
struct ClaudeFiles {
    /// `$CLAUDE_CONFIG_DIR` or `~/.claude`: `settings.json`, `keybindings.json`.
    dir: Option<PathBuf>,
    /// `~/.claude.json`, or the one of `$CLAUDE_CONFIG_DIR`: the theme.
    global: Option<PathBuf>,
}

impl ClaudeFiles {
    fn of(vars: &HashMap<String, String>) -> Self {
        let var = |name: &str| vars.get(name).filter(|value| !value.is_empty());
        let home = var("HOME").map(PathBuf::from);
        let configured = var("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        Self {
            global: match &configured {
                Some(dir) => Some(dir.join(".claude.json")),
                None => home.as_ref().map(|home| home.join(".claude.json")),
            },
            dir: configured.or_else(|| home.map(|home| home.join(".claude"))),
        }
    }
}

/// The JSON file at `path`; `None` when there is none.
fn read_json(path: &Path) -> Result<Option<Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

impl Interface {
    /// Reads the settings of tmrw (`settings`, when the client has a place for them) and the files
    /// of Claude Code. `vars` are the variables of the run, `cwd` the project. A `statusLine` a
    /// file of the project sets runs only if `trust` lets it.
    pub fn load(
        vars: &HashMap<String, String>,
        cwd: &Path,
        settings: Option<&SettingsStore>,
        trust: &FolderTrust,
    ) -> Self {
        let claude = ClaudeFiles::of(vars);
        let mut warnings = Vec::new();
        let own = |key: &str, warnings: &mut Vec<String>| {
            let effective = match settings?.get(key, None) {
                Ok(effective) => effective,
                Err(error) => {
                    if !warnings.iter().any(|seen| seen == &error.to_string()) {
                        warnings.push(error.to_string());
                    }
                    return None;
                }
            };
            let from_project = match effective.origin() {
                Origin::Default => return None,
                Origin::Scopes(scopes) => scopes.iter().any(|scope| *scope != Scope::User),
            };
            let value = effective.value().cloned()?;
            let command = value.get("command").and_then(Value::as_str);
            match (key, from_project, command) {
                ("statusLine", true, Some(command)) if !trust.runs_status_line(command) => None,
                _ => Some(value),
            }
        };
        // `lang` forces the language; without it, the one the answers are asked in (Claude
        // Code's `language`), then the locale.
        let forced = own("lang", &mut warnings);
        let forced = forced.as_ref().and_then(Value::as_str);
        let spoken = Self::claude_str(cwd, &claude, "language")
            .as_deref()
            .and_then(Lang::spoken);
        let lang = match (forced, spoken) {
            (Some("fr" | "en"), _) | (_, None) => {
                Lang::chosen(forced, |var| vars.get(var).cloned())
            }
            (_, Some(spoken)) => spoken,
        };
        let theme_dirs: Vec<PathBuf> = settings
            .and_then(|store| {
                store
                    .file_of(&Scope::User)
                    .parent()
                    .map(|dir| dir.join("themes"))
            })
            .into_iter()
            .chain(claude.dir.as_ref().map(|dir| dir.join("themes")))
            .collect();
        let (mut theme, theme_name) = Self::theme(
            own("theme", &mut warnings),
            &claude,
            vars.get("COLORFGBG").map(String::as_str),
            &theme_dirs,
            &mut warnings,
        );
        let uncoloured = match own("syntaxHighlightingDisabled", &mut warnings) {
            Some(value) => value.as_bool() == Some(true),
            None => Self::claude_bool(cwd, &claude, "syntaxHighlightingDisabled") == Some(true),
        };
        theme.syntax = !uncoloured
            && !tmrw_tui::syntax_disabled_by_env(
                vars.get("CLAUDE_CODE_SYNTAX_HIGHLIGHT").map(String::as_str),
            );
        let keymap = Self::keymap(own("keybindings", &mut warnings), &claude, &mut warnings);
        let status_command = Self::status_command(
            own("statusLine", &mut warnings),
            cwd,
            &claude,
            trust,
            &mut warnings,
        );
        let presence_command = own("discordPresence", &mut warnings)
            .and_then(|value| value.as_str().map(str::to_owned))
            .filter(|command| !command.trim().is_empty());
        let global = claude
            .global
            .as_deref()
            .and_then(|global| read_json(global).ok().flatten());
        let verbose = global
            .as_ref()
            .and_then(|file| file.get("verbose")?.as_bool())
            .unwrap_or(false);
        let away_recap = Self::flag(cwd, &claude, "awaySummaryEnabled");
        let prompt_suggestion = Self::flag(cwd, &claude, "promptSuggestionEnabled");
        let notif_channel = global
            .as_ref()
            .and_then(|file| file.get("preferredNotifChannel")?.as_str())
            .and_then(NotifChannel::named)
            .unwrap_or_default();
        let claude_setting = |key: &str| {
            [
                Some(cwd.join(".claude").join("settings.local.json")),
                Some(cwd.join(".claude").join("settings.json")),
                claude.dir.as_ref().map(|dir| dir.join("settings.json")),
            ]
            .into_iter()
            .flatten()
            .find_map(|file| read_json(&file).ok().flatten()?.get(key).cloned())
        };
        let mut setting = |key: &str| own(key, &mut warnings).or_else(|| claude_setting(key));
        let truthy = |var: &str| {
            vars.get(var)
                .is_some_and(|value| !matches!(value.as_str(), "" | "0" | "false"))
        };
        let spinner = Spinner::default()
            .with_verbs(setting("spinnerVerbs").as_ref())
            .with_tips(
                setting("spinnerTipsEnabled")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true),
                setting("spinnerTipsOverride").as_ref(),
            )
            .with_motion(
                setting("prefersReducedMotion")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false),
                truthy("CLAUDE_CODE_ACCESSIBILITY")
                    || setting("axScreenReader")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false),
            );
        let thinking_summaries = setting("showThinkingSummaries")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let scroll_speed = own("scrollSpeed", &mut warnings).and_then(|value| value.as_u64());
        let voice = tmrw_tui::VoiceSettings::from_settings(
            own("voiceEnabled", &mut warnings).as_ref(),
            own("voice", &mut warnings).as_ref(),
        );
        let vim = own("editorMode", &mut warnings)
            .or_else(|| global.as_ref()?.get("editorMode").cloned())
            .as_ref()
            .and_then(Value::as_str)
            == Some("vim");
        let hide_vim_indicator = own("hideVimModeIndicator", &mut warnings)
            .or_else(|| {
                let file = read_json(&claude.dir.as_ref()?.join("settings.json")).ok()??;
                file.get("hideVimModeIndicator").cloned()
            })
            .or_else(|| global.as_ref()?.get("hideVimModeIndicator").cloned())
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        Self {
            lang,
            theme,
            theme_name,
            theme_dirs,
            keymap,
            status_command,
            presence_command,
            verbose,
            away_recap,
            prompt_suggestion,
            notif_channel,
            spinner,
            scroll_speed,
            voice,
            thinking_summaries,
            vim,
            hide_vim_indicator,
            warnings,
        }
    }

    /// The boolean `key` of the first of Claude Code's settings that sets it (the project's
    /// local file, the project's, the user's); on by default, as in Claude Code.
    fn flag(cwd: &Path, claude: &ClaudeFiles, key: &str) -> bool {
        Self::claude_bool(cwd, claude, key).unwrap_or(true)
    }

    /// A text of Claude Code's settings, found as [`Self::claude_bool`] finds a boolean.
    fn claude_str(cwd: &Path, claude: &ClaudeFiles, key: &str) -> Option<String> {
        let files = [
            Some(cwd.join(".claude").join("settings.local.json")),
            Some(cwd.join(".claude").join("settings.json")),
            claude.dir.as_ref().map(|dir| dir.join("settings.json")),
        ];
        files.into_iter().flatten().find_map(|file| {
            Some(
                read_json(&file)
                    .ok()
                    .flatten()?
                    .get(key)?
                    .as_str()?
                    .to_owned(),
            )
        })
    }

    /// A boolean of Claude Code's settings: the local ones of the project, its shared ones, then
    /// the user's.
    fn claude_bool(cwd: &Path, claude: &ClaudeFiles, key: &str) -> Option<bool> {
        let files = [
            Some(cwd.join(".claude").join("settings.local.json")),
            Some(cwd.join(".claude").join("settings.json")),
            claude.dir.as_ref().map(|dir| dir.join("settings.json")),
        ];
        files
            .into_iter()
            .flatten()
            .find_map(|file| read_json(&file).ok().flatten()?.get(key)?.as_bool())
    }

    /// No customization (`--safe-mode`): the language of the run, the dark theme, the default
    /// keys, no status line.
    pub fn plain(vars: &HashMap<String, String>) -> Self {
        Self {
            lang: Lang::chosen(None, |var| vars.get(var).cloned()),
            theme: Theme::default(),
            theme_name: "dark".to_owned(),
            theme_dirs: Vec::new(),
            keymap: Keymap::default(),
            status_command: None,
            presence_command: None,
            verbose: false,
            away_recap: true,
            prompt_suggestion: false,
            notif_channel: NotifChannel::default(),
            spinner: Spinner::default().with_motion(
                false,
                vars.get("CLAUDE_CODE_ACCESSIBILITY")
                    .is_some_and(|value| !matches!(value.as_str(), "" | "0" | "false")),
            ),
            scroll_speed: None,
            voice: tmrw_tui::VoiceSettings::default(),
            thinking_summaries: false,
            vim: false,
            hide_vim_indicator: false,
            warnings: Vec::new(),
        }
    }

    /// The `theme` of tmrw, else the one of `~/.claude.json`, else the dark one, with its name.
    /// `auto` follows the background `COLORFGBG` tells; a custom theme is a file of `dirs`.
    fn theme(
        own: Option<Value>,
        claude: &ClaudeFiles,
        colorfgbg: Option<&str>,
        dirs: &[PathBuf],
        warnings: &mut Vec<String>,
    ) -> (Theme, String) {
        let dark = || (Theme::default(), "dark".to_owned());
        let (name, source) = match own.as_ref().and_then(Value::as_str) {
            Some(name) => (name.to_owned(), "theme".to_owned()),
            None => {
                let Some(global) = &claude.global else {
                    return dark();
                };
                let found = match read_json(global) {
                    Ok(file) => file,
                    Err(message) => {
                        warnings.push(message);
                        None
                    }
                };
                match found.as_ref().and_then(|file| file.get("theme")?.as_str()) {
                    Some(name) => (name.to_owned(), global.display().to_string()),
                    None => return dark(),
                }
            }
        };
        match Theme::resolve(&name, colorfgbg, dirs) {
            Ok(theme) => (theme, name),
            Err(error) => {
                warnings.push(format!("{source}: {error}, using dark"));
                dark()
            }
        }
    }

    /// The keys of the screen, then `keybindings.json` of Claude Code, then the `keybindings`
    /// setting of tmrw.
    fn keymap(own: Option<Value>, claude: &ClaudeFiles, warnings: &mut Vec<String>) -> Keymap {
        let mut keymap = Keymap::default();
        if let Some(dir) = &claude.dir {
            keymap = keymap.with_file(dir.join("keybindings.json"));
            match read_json(&dir.join("keybindings.json")) {
                Ok(Some(file)) => {
                    keymap = keymap.with_claude_file(&file, "keybindings.json", warnings)
                }
                Ok(None) => {}
                Err(message) => warnings.push(message),
            }
        }
        match own {
            Some(Value::Object(table)) => keymap.with_table(&table, "tmrw.jsonc", warnings),
            _ => keymap,
        }
    }

    /// The `statusLine` of tmrw, else the first of Claude Code's settings that has one: the
    /// project's local file, the project's, the user's.
    fn status_command(
        own: Option<Value>,
        cwd: &Path,
        claude: &ClaudeFiles,
        trust: &FolderTrust,
        warnings: &mut Vec<String>,
    ) -> Option<StatusCommand> {
        if let Some(value) = own {
            match StatusCommand::from_setting(&value) {
                Some(command) => return Some(command),
                None => warnings.push(
                    "statusLine: expected { \"type\": \"command\", \"command\": \"…\" }, \
                     ignored"
                        .to_owned(),
                ),
            }
        }
        let files = [
            Some((cwd.join(".claude").join("settings.local.json"), true)),
            Some((cwd.join(".claude").join("settings.json"), true)),
            claude
                .dir
                .as_ref()
                .map(|dir| (dir.join("settings.json"), false)),
        ];
        files.into_iter().flatten().find_map(|(file, project)| {
            // Claude Code's own files: the policy reads them and tells what is wrong with them.
            let settings = read_json(&file).ok().flatten()?;
            let line = settings.get("statusLine")?;
            let command = line.get("command").and_then(Value::as_str).unwrap_or("");
            if project && !trust.runs_status_line(command) {
                return None;
            }
            StatusCommand::from_setting(line)
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tmrw_config::{Schema, Scope};

    use super::*;

    /// A user, a project and a Claude Code home, each in its own directory.
    struct Setup {
        user: tempfile::TempDir,
        project: tempfile::TempDir,
        home: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                user: tempfile::tempdir().unwrap(),
                project: tempfile::tempdir().unwrap(),
                home: tempfile::tempdir().unwrap(),
            }
        }

        fn store(&self) -> SettingsStore {
            SettingsStore::open(Schema::builtin(), self.project.path(), self.user.path())
        }

        fn write(&self, relative: &str, content: &Value) {
            let path = self.home.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content.to_string()).unwrap();
        }

        fn write_project(&self, relative: &str, content: &Value) {
            let path = self.project.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content.to_string()).unwrap();
        }

        fn load(&self) -> Interface {
            let vars = HashMap::from([("HOME".to_owned(), self.home.path().display().to_string())]);
            Interface::load(
                &vars,
                self.project.path(),
                Some(&self.store()),
                &FolderTrust::default(),
            )
        }
    }

    #[test]
    fn nothing_set_is_the_dark_theme_the_default_keys_and_no_status_command() {
        let setup = Setup::new();

        let interface = setup.load();

        assert_eq!(interface.theme, Theme::default());
        let file = setup.home.path().join(".claude/keybindings.json");
        assert_eq!(interface.keymap, Keymap::default().with_file(file));
        assert_eq!(interface.status_command, None);
        assert!(interface.warnings.is_empty(), "{:?}", interface.warnings);
    }

    #[test]
    fn the_theme_of_claude_code_applies_until_tmrw_sets_its_own() {
        let setup = Setup::new();
        setup.write(".claude.json", &json!({ "theme": "light-daltonized" }));
        assert_eq!(
            setup.load().theme,
            Theme::named("light-daltonized").unwrap()
        );

        setup
            .store()
            .set("theme", "dark-daltonized", &Scope::User)
            .unwrap();

        assert_eq!(setup.load().theme, Theme::named("dark-daltonized").unwrap());
    }

    #[test]
    fn the_language_follows_the_locale_until_the_lang_setting_forces_it() {
        let setup = Setup::new();
        let vars = HashMap::from([("LANG".to_owned(), "fr_FR.UTF-8".to_owned())]);
        let load = || {
            Interface::load(
                &vars,
                setup.project.path(),
                Some(&setup.store()),
                &FolderTrust::default(),
            )
        };
        assert_eq!(load().lang, Lang::Fr);
        assert_eq!(setup.load().lang, Lang::En);
        let claude = setup.project.path().join(".claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(claude.join("settings.json"), r#"{"language": "Français"}"#).unwrap();
        assert_eq!(setup.load().lang, Lang::Fr);

        setup.store().set("lang", "en", &Scope::User).unwrap();

        assert_eq!(load().lang, Lang::En);
    }

    #[test]
    fn an_unknown_theme_is_a_warning_and_auto_is_not() {
        let setup = Setup::new();
        setup.write(".claude.json", &json!({ "theme": "neon" }));
        let interface = setup.load();
        assert_eq!(interface.theme, Theme::default());
        assert_eq!(interface.warnings.len(), 1);
        assert!(interface.warnings[0].contains("unknown theme `neon`"));

        setup.write(".claude.json", &json!({ "theme": "auto" }));
        assert!(setup.load().warnings.is_empty());
    }

    #[test]
    fn the_status_line_of_tmrw_beats_the_local_then_shared_then_user_files_of_claude_code() {
        let setup = Setup::new();
        let line =
            |command: &str| json!({ "statusLine": { "type": "command", "command": command } });
        let command = |setup: &Setup| setup.load().status_command;
        assert_eq!(command(&setup), None);

        setup.write(".claude/settings.json", &line("user"));
        assert_eq!(command(&setup), Some(StatusCommand::new("user")));
        setup.write_project(".claude/settings.json", &line("shared"));
        assert_eq!(command(&setup), Some(StatusCommand::new("shared")));
        setup.write_project(".claude/settings.local.json", &line("local"));
        assert_eq!(command(&setup), Some(StatusCommand::new("local")));
        setup
            .store()
            .set(
                "statusLine",
                r#"{"type":"command","command":"tmrw"}"#,
                &Scope::Project,
            )
            .unwrap();
        assert_eq!(command(&setup), Some(StatusCommand::new("tmrw")));
    }

    #[test]
    fn a_status_line_of_tmrw_that_is_not_a_command_is_reported_and_claude_codes_is_used() {
        let setup = Setup::new();
        setup.write(
            ".claude/settings.json",
            &json!({ "statusLine": { "type": "command", "command": "user" } }),
        );
        setup
            .store()
            .set("statusLine", r#"{"type":"text"}"#, &Scope::User)
            .unwrap();

        let interface = setup.load();

        assert_eq!(interface.status_command, Some(StatusCommand::new("user")));
        assert_eq!(interface.warnings.len(), 1, "{:?}", interface.warnings);
        assert!(interface.warnings[0].starts_with("statusLine:"));
    }

    #[test]
    fn the_keys_come_from_claude_codes_file_then_from_the_setting_of_tmrw() {
        let setup = Setup::new();
        setup.write(
            ".claude/keybindings.json",
            &json!({ "bindings": [{ "context": "Chat", "bindings": { "ctrl+s": "chat:submit" } }] }),
        );
        setup
            .store()
            .set(
                "keybindings",
                r#"{"ctrl+s":"chat:newline","ctrl+y":"nonsense"}"#,
                &Scope::User,
            )
            .unwrap();

        let interface = setup.load();

        let mut expected_warnings = Vec::new();
        let table = json!({ "ctrl+s": "chat:newline" });
        let expected = Keymap::default()
            .with_file(setup.home.path().join(".claude/keybindings.json"))
            .with_claude_file(
                &json!({ "bindings": [{ "context": "Chat", "bindings": { "ctrl+s": "chat:submit" } }] }),
                "keybindings.json",
                &mut expected_warnings,
            )
            .with_table(table.as_object().unwrap(), "tmrw.jsonc", &mut expected_warnings);
        assert_eq!(interface.keymap, expected);
        assert_eq!(interface.warnings.len(), 1, "{:?}", interface.warnings);
        assert!(interface.warnings[0].contains("`ctrl+y`"));
    }

    #[test]
    fn a_keybindings_file_that_is_not_json_is_a_warning() {
        let setup = Setup::new();
        let path = setup.home.path().join(".claude/keybindings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();

        let interface = setup.load();

        assert_eq!(interface.keymap, Keymap::default().with_file(path));
        assert_eq!(interface.warnings.len(), 1);
        assert!(interface.warnings[0].contains("keybindings.json"));
    }
}

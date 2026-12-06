//! Which key does what. The defaults are the keys the screen always had; the user's bindings come
//! over them, from the `keybindings.json` of Claude Code and from the `keybindings` setting of
//! `tmrw.jsonc` (the setting wins). Both write a key as Claude Code does (`ctrl+e`, `shift+tab`,
//! `alt+enter`) and an action by its name (`chat:submit`); `null` frees the key.
//!
//! The defaults are those of Claude Code 2.1.330 where the screen has the action. Only the
//! `Chat`, `Global`, `Scroll`, `Transcript`, `Select`, `Footer`, `Attachments` and `HistorySearch` contexts of `keybindings.json` apply, each with the actions the screen has. A sequence of keys
//! (`ctrl+x ctrl+k`) waits for its next key after the first one; a key that ends no sequence is
//! dropped, as in Claude Code.

use std::fmt;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Map, Value, json};
use tmrw_config::Lang;

use crate::app::Action;
use crate::words;

/// The names of the actions. Those Claude Code has keep its name.
const ACTIONS: &[(&str, Action)] = &[
    ("chat:submit", Action::Submit),
    ("chat:openQuestions", Action::OpenQuestions),
    ("chat:sendNow", Action::SendNow),
    ("chat:queueAfterTurn", Action::QueueAfterTurn),
    ("chat:queueSubmit", Action::QueueAfterTurn),
    ("chat:queueToFront", Action::QueueToFront),
    ("chat:killAgents", Action::KillAgents),
    ("chat:externalEditor", Action::ExternalEditor),
    ("chat:clearInput", Action::ClearInput),
    ("chat:stash", Action::Stash),
    ("chat:undo", Action::Undo),
    ("chat:increaseEffort", Action::Effort(true)),
    ("chat:decreaseEffort", Action::Effort(false)),
    ("chat:modelPicker", Action::ModelPicker),
    ("theme:editCustom", Action::EditTheme),
    ("app:palette", Action::Palette),
    ("app:toggleSidePanel", Action::SidePanel),
    ("app:toggleTodos", Action::Details),
    ("app:toggleTranscript", Action::Transcript),
    ("chat:newline", Action::Newline),
    ("chat:cycleMode", Action::CycleMode),
    ("chat:imagePaste", Action::PasteImage),
    ("voice:pushToTalk", Action::Voice),
    ("chat:cancel", Action::Interrupt),
    ("chat:fullHistory", Action::FullHistory),
    ("chat:toggleDepth", Action::ToggleDepth),
    ("chat:togglePilot", Action::TogglePilot),
    ("chat:backspace", Action::Backspace),
    ("chat:delete", Action::Delete),
    ("chat:lineStart", Action::LineStart),
    ("chat:lineEnd", Action::LineEnd),
    ("chat:cursorLeft", Action::Left),
    ("chat:cursorRight", Action::Right),
    ("chat:pageUp", Action::PageUp),
    ("chat:pageDown", Action::PageDown),
    ("scroll:pageUp", Action::PageUp),
    ("scroll:pageDown", Action::PageDown),
    ("history:previous", Action::Up),
    ("history:next", Action::Down),
    ("history:search", Action::SearchHistory),
    ("autocomplete:accept", Action::Complete),
    ("app:interrupt", Action::Quit),
    ("app:exit", Action::EndOfInput),
];

/// The keys of the screen before anyone changes them: Claude Code's, then tmrw's own.
const DEFAULTS: &[(&str, &str)] = &[
    ("enter", "chat:submit"),
    ("ctrl+enter", "chat:sendNow"),
    ("ctrl+x ctrl+s", "chat:sendNow"),
    ("ctrl+x enter", "chat:queueSubmit"),
    ("ctrl+q", "chat:queueAfterTurn"),
    ("alt+up", "chat:queueToFront"),
    ("ctrl+x ctrl+k", "chat:killAgents"),
    ("ctrl+x ctrl+e", "chat:externalEditor"),
    ("ctrl+g", "chat:externalEditor"),
    ("ctrl+l", "chat:clearInput"),
    ("ctrl+s", "chat:stash"),
    ("ctrl+_", "chat:undo"),
    ("ctrl+shift+-", "chat:undo"),
    ("meta+p", "chat:modelPicker"),
    ("ctrl+k", "app:palette"),
    // Ctrl+\ reaches the program as Ctrl+4 on a terminal without the keyboard protocol.
    ("ctrl+\\", "app:toggleSidePanel"),
    ("ctrl+4", "app:toggleSidePanel"),
    ("shift+up", "chat:increaseEffort"),
    ("shift+down", "chat:decreaseEffort"),
    ("ctrl+x =", "chat:increaseEffort"),
    ("ctrl+x -", "chat:decreaseEffort"),
    ("ctrl+t", "app:toggleTodos"),
    ("ctrl+o", "app:toggleTranscript"),
    ("shift+enter", "chat:newline"),
    ("alt+enter", "chat:newline"),
    ("ctrl+j", "chat:newline"),
    ("ctrl+c", "app:interrupt"),
    ("ctrl+d", "app:exit"),
    ("ctrl+a", "chat:lineStart"),
    ("ctrl+e", "chat:lineEnd"),
    ("ctrl+v", "chat:imagePaste"),
    ("meta+v", "voice:pushToTalk"),
    ("escape", "chat:cancel"),
    ("ctrl+f", "chat:fullHistory"),
    ("meta+d", "chat:toggleDepth"),
    ("meta+a", "chat:togglePilot"),
    ("shift+tab", "chat:cycleMode"),
    ("tab", "autocomplete:accept"),
    ("backspace", "chat:backspace"),
    ("delete", "chat:delete"),
    ("left", "chat:cursorLeft"),
    ("right", "chat:cursorRight"),
    ("up", "history:previous"),
    ("down", "history:next"),
    ("ctrl+r", "history:search"),
    ("home", "chat:lineStart"),
    ("end", "chat:lineEnd"),
    ("pageup", "chat:pageUp"),
    ("pagedown", "chat:pageDown"),
];

/// A key with the modifiers that count: Ctrl, Alt and Shift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Chord {
    code: KeyCode,
    modifiers: KeyModifiers,
}

const COUNTED: KeyModifiers = KeyModifiers::CONTROL
    .union(KeyModifiers::ALT)
    .union(KeyModifiers::SHIFT);

impl Chord {
    /// What the terminal reported. Shift+Tab arrives as its own key code.
    fn of(key: &KeyEvent) -> Self {
        let mut modifiers = key.modifiers & COUNTED;
        let code = match key.code {
            KeyCode::BackTab => {
                modifiers |= KeyModifiers::SHIFT;
                KeyCode::Tab
            }
            KeyCode::Char(ch) if modifiers.contains(KeyModifiers::CONTROL) => {
                KeyCode::Char(ch.to_ascii_lowercase())
            }
            code => code,
        };
        Self { code, modifiers }
    }

    /// `ctrl+e`, `shift+tab`, `alt+enter`, `f5`.
    fn parse(text: &str) -> Result<Self, String> {
        let lowered = text.to_lowercase();
        let mut parts = lowered.split('+').collect::<Vec<_>>();
        let name = parts.pop().filter(|name| !name.is_empty());
        let Some(name) = name else {
            return Err("it names no key".to_owned());
        };
        let mut modifiers = KeyModifiers::NONE;
        for part in parts {
            modifiers |= match part {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                "alt" | "opt" | "option" | "meta" => KeyModifiers::ALT,
                "shift" => KeyModifiers::SHIFT,
                other => return Err(format!("`{other}` is not a modifier it can use")),
            };
        }
        let code = match name {
            "enter" | "return" => KeyCode::Enter,
            "escape" | "esc" => KeyCode::Esc,
            "tab" => KeyCode::Tab,
            "backspace" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" => KeyCode::PageUp,
            "pagedown" => KeyCode::PageDown,
            "space" => KeyCode::Char(' '),
            _ => match (
                name.strip_prefix('f').map(str::parse::<u8>),
                name.chars().count(),
            ) {
                (Some(Ok(number @ 1..=12)), _) => KeyCode::F(number),
                (_, 1) => KeyCode::Char(name.chars().next().unwrap_or_default()),
                _ => return Err(format!("`{name}` is not a key it knows")),
            },
        };
        Ok(Self { code, modifiers })
    }

    /// Whether the key types text: a character without Ctrl or Alt.
    fn types_text(self) -> bool {
        matches!(self.code, KeyCode::Char(_))
            && !self
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    }
}

impl fmt::Display for Chord {
    /// As Claude Code writes it: `ctrl+x`, `shift+↑`, `meta+p`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (modifier, name) in [
            (KeyModifiers::CONTROL, "ctrl+"),
            (KeyModifiers::ALT, "meta+"),
            (KeyModifiers::SHIFT, "shift+"),
        ] {
            if self.modifiers.contains(modifier) {
                f.write_str(name)?;
            }
        }
        match self.code {
            KeyCode::Enter => f.write_str("enter"),
            KeyCode::Esc => f.write_str("esc"),
            KeyCode::Tab => f.write_str("tab"),
            KeyCode::Backspace => f.write_str("backspace"),
            KeyCode::Delete => f.write_str("delete"),
            KeyCode::Up => f.write_str("↑"),
            KeyCode::Down => f.write_str("↓"),
            KeyCode::Left => f.write_str("←"),
            KeyCode::Right => f.write_str("→"),
            KeyCode::Home => f.write_str("home"),
            KeyCode::End => f.write_str("end"),
            KeyCode::PageUp => f.write_str("pgup"),
            KeyCode::PageDown => f.write_str("pgdn"),
            KeyCode::Char(' ') => f.write_str("space"),
            KeyCode::Char(ch) => write!(f, "{ch}"),
            KeyCode::F(number) => write!(f, "f{number}"),
            _ => f.write_str("?"),
        }
    }
}

/// A key, or a sequence of them: `ctrl+x ctrl+k`.
fn parse_keys(text: &str) -> Result<Vec<Chord>, String> {
    let keys = text
        .split_whitespace()
        .map(Chord::parse)
        .collect::<Result<Vec<_>, _>>()?;
    match keys.first() {
        None => Err("it names no key".to_owned()),
        Some(first) if first.types_text() => {
            Err("a character without Ctrl or Alt types text: it cannot be bound".to_owned())
        }
        Some(_) => Ok(keys),
    }
}

fn label(keys: &[Chord]) -> String {
    keys.iter()
        .map(Chord::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The actions the help bar names, in its order.
const HELP: &[Action] = &[
    Action::Newline,
    Action::QueueAfterTurn,
    Action::ExternalEditor,
    Action::Stash,
    Action::ClearInput,
    Action::ModelPicker,
    Action::Effort(true),
    Action::CycleMode,
    Action::ToggleDepth,
    Action::TogglePilot,
    Action::Transcript,
    Action::Details,
    Action::KillAgents,
    Action::PasteImage,
    Action::Palette,
    Action::SidePanel,
];

/// The keys of the screen and what they do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    /// In the order they were set: the last one for a key is the one that counts. `None` frees
    /// the key.
    bindings: Vec<(Vec<Chord>, Option<Action>)>,
    /// The first keys of a sequence, while it waits for the next one.
    pending: Vec<Chord>,
    /// The `keybindings.json` of Claude Code that `/keybindings` opens.
    file: Option<PathBuf>,
}

impl Default for Keymap {
    fn default() -> Self {
        let bindings = DEFAULTS
            .iter()
            .filter_map(|(key, action)| Some((parse_keys(key).ok()?, action_named(action))))
            .collect();
        Self {
            bindings,
            pending: Vec::new(),
            file: None,
        }
    }
}

fn action_named(name: &str) -> Option<Action> {
    ACTIONS
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, action)| action.clone())
}

impl Keymap {
    /// What `key` asks for: the action bound to it, else the text it types. The first key of a
    /// sequence asks for nothing and waits for the next.
    pub fn action(&mut self, key: &KeyEvent) -> Option<Action> {
        let chord = Chord::of(key);
        if !self.pending.is_empty() {
            let mut keys = std::mem::take(&mut self.pending);
            keys.push(chord);
            if let Some(bound) = self.bound(&keys) {
                return bound;
            }
            if self.starts(&keys) {
                self.pending = keys;
            }
            return None;
        }
        if let Some(bound) = self.bound(&[chord]) {
            return bound;
        }
        if self.starts(&[chord]) {
            self.pending = vec![chord];
            return None;
        }
        match chord.code {
            KeyCode::Char(ch)
                if !chord
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                Some(Action::Insert(match key.code {
                    KeyCode::Char(typed) => typed,
                    _ => ch,
                }))
            }
            // Ctrl+Left, Alt+Backspace…: what the bare key does, as the keys always did.
            KeyCode::Char(_) | KeyCode::Tab => None,
            code => self
                .bound(&[Chord {
                    code,
                    modifiers: KeyModifiers::NONE,
                }])
                .flatten(),
        }
    }

    /// `Some(None)`: the keys are bound to nothing on purpose.
    fn bound(&self, keys: &[Chord]) -> Option<Option<Action>> {
        self.bindings
            .iter()
            .rev()
            .find(|(bound, _)| bound == keys)
            .map(|(_, action)| action.clone())
    }

    /// Whether `keys` begin a longer sequence that still does something.
    fn starts(&self, keys: &[Chord]) -> bool {
        self.bindings.iter().any(|(bound, _)| {
            bound.len() > keys.len()
                && bound.starts_with(keys)
                && matches!(self.bound(bound), Some(Some(_)))
        })
    }

    /// `ctrl+x`, while a sequence waits for its next key.
    pub fn pending(&self) -> Option<String> {
        (!self.pending.is_empty()).then(|| label(&self.pending))
    }

    /// The keys that do `action` now, the first one set; `None` when no key does.
    fn key_for(&self, action: &Action) -> Option<String> {
        self.bindings
            .iter()
            .filter(|(keys, bound)| {
                bound.as_ref() == Some(action)
                    && self.bound(keys).flatten().as_ref() == Some(action)
            })
            .map(|(keys, _)| label(keys))
            .next()
    }

    /// The help bar: the main keys of the input as they are bound now.
    pub fn help(&self, lang: Lang) -> String {
        HELP.iter()
            .filter_map(|action| {
                let key = self.key_for(action)?;
                Some(format!("{key} {}", words::keys::name(lang, action)?))
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Where `/keybindings` finds the file of Claude Code.
    #[must_use]
    pub fn with_file(mut self, path: PathBuf) -> Self {
        self.file = Some(path);
        self
    }

    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// What `/keybindings` writes in a file that does not exist yet, as Claude Code does: the
    /// default keys, by context.
    pub fn template() -> String {
        let mut chat = Map::new();
        for (key, action) in DEFAULTS {
            chat.insert((*key).to_owned(), Value::String((*action).to_owned()));
        }
        let file = json!({
            "$schema": "https://www.schemastore.org/claude-code-keybindings.json",
            "$docs": "https://code.claude.com/docs/en/keybindings",
            "bindings": [{ "context": "Chat", "bindings": chat }],
        });
        format!(
            "{}\n",
            serde_json::to_string_pretty(&file).unwrap_or_default()
        )
    }

    /// Lays over the keys the `keybindings.json` of Claude Code: `{ "bindings": [ { "context":
    /// "Chat", "bindings": { "ctrl+e": "chat:lineEnd" } } ] }`. What cannot be read goes to
    /// `warnings`, named after `source`.
    #[must_use]
    pub fn with_claude_file(
        mut self,
        file: &Value,
        source: &str,
        warnings: &mut Vec<String>,
    ) -> Self {
        let blocks = match file {
            Value::Array(blocks) => blocks.as_slice(),
            _ => file
                .get("bindings")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice),
        };
        for block in blocks {
            let context = block.get("context").and_then(Value::as_str);
            if !matches!(
                context,
                Some(
                    "Chat"
                        | "Global"
                        | "Scroll"
                        | "Transcript"
                        | "Select"
                        | "Footer"
                        | "Attachments"
                        | "HistorySearch"
                )
            ) {
                continue;
            }
            if let Some(table) = block.get("bindings").and_then(Value::as_object) {
                self.apply(table, source, warnings);
            }
        }
        self
    }

    /// Lays over the keys the `keybindings` setting of `tmrw.jsonc`: a key and its action.
    #[must_use]
    pub fn with_table(
        mut self,
        table: &Map<String, Value>,
        source: &str,
        warnings: &mut Vec<String>,
    ) -> Self {
        self.apply(table, source, warnings);
        self
    }

    fn apply(&mut self, table: &Map<String, Value>, source: &str, warnings: &mut Vec<String>) {
        for (key, value) in table {
            let chord = match parse_keys(key) {
                Ok(keys) => keys,
                Err(why) => {
                    warnings.push(format!("{source}: key binding `{key}` ignored: {why}"));
                    continue;
                }
            };
            let action = match value {
                Value::Null => None,
                Value::String(name) => match action_named(name) {
                    Some(action) => Some(action),
                    None => {
                        warnings.push(format!(
                            "{source}: key binding `{key}` ignored: `{name}` is not an action \
                             of tmrw"
                        ));
                        continue;
                    }
                },
                _ => {
                    warnings.push(format!(
                        "{source}: key binding `{key}` ignored: expected an action name or null"
                    ));
                    continue;
                }
            };
            self.bindings.push((chord, action));
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyEventKind, KeyEventState};
    use serde_json::json;

    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    fn press(map: &mut Keymap, code: KeyCode, modifiers: KeyModifiers) -> Option<Action> {
        map.action(&key(code, modifiers))
    }

    #[test]
    fn every_default_key_and_action_is_readable() {
        for (key, action) in DEFAULTS {
            assert!(parse_keys(key).is_ok(), "{key}");
            assert!(action_named(action).is_some(), "{action}");
        }
        assert_eq!(Keymap::default().bindings.len(), DEFAULTS.len());
    }

    #[test]
    fn the_defaults_are_the_keys_the_screen_always_had() {
        let mut map = Keymap::default();
        let ctrl = KeyModifiers::CONTROL;
        let none = KeyModifiers::NONE;
        assert_eq!(press(&mut map, KeyCode::Enter, none), Some(Action::Submit));
        assert_eq!(press(&mut map, KeyCode::Enter, ctrl), Some(Action::SendNow));
        assert_eq!(
            press(&mut map, KeyCode::Enter, KeyModifiers::SHIFT),
            Some(Action::Newline)
        );
        assert_eq!(
            press(&mut map, KeyCode::Enter, KeyModifiers::ALT),
            Some(Action::Newline)
        );
        assert_eq!(
            press(&mut map, KeyCode::Char('j'), ctrl),
            Some(Action::Newline)
        );
        assert_eq!(
            press(&mut map, KeyCode::Char('c'), ctrl),
            Some(Action::Quit)
        );
        assert_eq!(
            press(&mut map, KeyCode::Char('C'), ctrl),
            Some(Action::Quit)
        );
        assert_eq!(
            press(&mut map, KeyCode::Char('d'), ctrl),
            Some(Action::EndOfInput)
        );
        assert_eq!(
            press(&mut map, KeyCode::Char('v'), ctrl),
            Some(Action::PasteImage)
        );
        assert_eq!(
            press(&mut map, KeyCode::BackTab, KeyModifiers::SHIFT),
            Some(Action::CycleMode)
        );
        assert_eq!(
            press(&mut map, KeyCode::Tab, KeyModifiers::SHIFT),
            Some(Action::CycleMode)
        );
        assert_eq!(press(&mut map, KeyCode::Tab, none), Some(Action::Complete));
        assert_eq!(press(&mut map, KeyCode::Tab, ctrl), None);
        assert_eq!(press(&mut map, KeyCode::Esc, none), Some(Action::Interrupt));
        assert_eq!(
            press(&mut map, KeyCode::Left, ctrl),
            Some(Action::Left),
            "bare key's action"
        );
        assert_eq!(press(&mut map, KeyCode::Char('x'), ctrl), None);
        assert_eq!(press(&mut map, KeyCode::F(5), none), None);
    }

    #[test]
    fn a_character_types_itself_with_or_without_shift() {
        let mut map = Keymap::default();
        assert_eq!(
            press(&mut map, KeyCode::Char('a'), KeyModifiers::NONE),
            Some(Action::Insert('a'))
        );
        assert_eq!(
            press(&mut map, KeyCode::Char('A'), KeyModifiers::SHIFT),
            Some(Action::Insert('A'))
        );
        assert_eq!(press(&mut map, KeyCode::Char('x'), KeyModifiers::ALT), None);
    }

    #[test]
    fn keys_are_written_as_claude_code_writes_them() {
        let ctrl_e = Chord {
            code: KeyCode::Char('e'),
            modifiers: KeyModifiers::CONTROL,
        };
        assert_eq!(Chord::parse("Ctrl+E"), Ok(ctrl_e));
        assert_eq!(Chord::parse("control+e"), Ok(ctrl_e));
        assert_eq!(
            Chord::parse("meta+enter"),
            Ok(Chord {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::ALT
            })
        );
        assert_eq!(
            Chord::parse("shift+tab"),
            Ok(Chord {
                code: KeyCode::Tab,
                modifiers: KeyModifiers::SHIFT
            })
        );
        assert_eq!(
            Chord::parse("f5"),
            Ok(Chord {
                code: KeyCode::F(5),
                modifiers: KeyModifiers::NONE
            })
        );
        assert_eq!(parse_keys("ctrl+x ctrl+k").map(|keys| keys.len()), Ok(2));
        assert!(parse_keys("x").unwrap_err().contains("types text"));
        assert!(Chord::parse("cmd+x").unwrap_err().contains("modifier"));
        assert!(Chord::parse("ctrl+").is_err());
        assert!(Chord::parse("ctrl+banana").is_err());
        assert!(Chord::parse("f13").is_err());
    }

    #[test]
    fn the_file_of_claude_code_rebinds_keys_in_the_chat_and_global_contexts_only() {
        let file = json!({
            "$schema": "https://example.invalid/keybindings.json",
            "bindings": [
                { "context": "Chat", "bindings": { "ctrl+s": "chat:submit", "ctrl+d": null } },
                { "context": "Global", "bindings": { "alt+q": "app:exit" } },
                { "context": "Settings", "bindings": { "ctrl+x": "chat:submit" } },
            ]
        });
        let mut warnings = Vec::new();

        let mut map = Keymap::default().with_claude_file(&file, "keybindings.json", &mut warnings);

        assert!(warnings.is_empty(), "{warnings:?}");
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(
            press(&mut map, KeyCode::Char('s'), ctrl),
            Some(Action::Submit)
        );
        assert_eq!(press(&mut map, KeyCode::Char('d'), ctrl), None, "freed");
        assert_eq!(
            press(&mut map, KeyCode::Char('q'), KeyModifiers::ALT),
            Some(Action::EndOfInput)
        );
        assert_eq!(
            press(&mut map, KeyCode::Enter, KeyModifiers::NONE),
            Some(Action::Submit)
        );
        // `ctrl+x` of another context leaves it to the default sequences it starts.
        assert_eq!(
            press(&mut map, KeyCode::Char('x'), ctrl),
            None,
            "another context"
        );
    }

    #[test]
    fn the_setting_of_tmrw_wins_over_the_file_and_what_cannot_be_read_is_reported() {
        let file =
            json!({ "bindings": [{ "context": "Chat", "bindings": { "ctrl+s": "chat:submit" } }] });
        let table = json!({
            "ctrl+s": "chat:newline",
            "ctrl+k ctrl+s": "chat:submit",
            "ctrl+y": "chat:nothing",
            "ctrl+z": 3,
            "q": "chat:submit",
        });
        let mut warnings = Vec::new();

        let mut map = Keymap::default()
            .with_claude_file(&file, "keybindings.json", &mut warnings)
            .with_table(table.as_object().unwrap(), "tmrw.jsonc", &mut warnings);

        assert_eq!(
            press(&mut map, KeyCode::Char('s'), KeyModifiers::CONTROL),
            Some(Action::Newline)
        );
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(
            warnings
                .iter()
                .all(|warning| warning.starts_with("tmrw.jsonc: key binding"))
        );
        assert_eq!(
            press(&mut map, KeyCode::Char('q'), KeyModifiers::NONE),
            Some(Action::Insert('q'))
        );
    }
}

#[cfg(test)]
mod sequences {
    use crossterm::event::{KeyEventKind, KeyEventState};

    use super::*;

    fn press(map: &mut Keymap, code: KeyCode, modifiers: KeyModifiers) -> Option<Action> {
        map.action(&KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        })
    }

    #[test]
    fn a_sequence_waits_for_its_second_key_and_a_stray_one_is_dropped() {
        let mut map = Keymap::default();
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(press(&mut map, KeyCode::Char('x'), ctrl), None);
        assert_eq!(map.pending().as_deref(), Some("ctrl+x"));
        assert_eq!(
            press(&mut map, KeyCode::Char('k'), ctrl),
            Some(Action::KillAgents)
        );
        assert_eq!(map.pending(), None);
        press(&mut map, KeyCode::Char('x'), ctrl);
        assert_eq!(press(&mut map, KeyCode::Char('z'), ctrl), None);
        assert_eq!(
            press(&mut map, KeyCode::Char('a'), KeyModifiers::NONE),
            Some(Action::Insert('a'))
        );
    }

    #[test]
    fn the_help_bar_names_the_keys_as_they_are_bound() {
        let table = serde_json::json!({ "ctrl+s": null, "ctrl+b": "chat:stash" });
        let map = Keymap::default().with_table(table.as_object().unwrap(), "t", &mut Vec::new());
        let help = map.help(Lang::En);
        assert!(help.contains("ctrl+b stash"), "{help}");
        assert!(help.contains("ctrl+x ctrl+e edit in $EDITOR"), "{help}");
        assert!(Keymap::template().contains("\"ctrl+x ctrl+k\": \"chat:killAgents\""));
    }
}

//! Which key does what. The defaults are the keys the screen always had; the user's bindings come
//! over them, from the `keybindings.json` of Claude Code and from the `keybindings` setting of
//! `tmrw.jsonc` (the setting wins). Both write a key as Claude Code does (`ctrl+e`, `shift+tab`,
//! `alt+enter`) and an action by its name (`chat:submit`); `null` frees the key.
//!
//! Only the `Chat` and `Global` contexts of `keybindings.json` apply: the screen has no others.
//! A sequence of keys (`ctrl+k ctrl+s`) is not supported and is reported, like every binding that
//! cannot be read.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Map, Value};

use crate::app::Action;

/// The names of the actions. Those Claude Code has keep its name.
const ACTIONS: &[(&str, Action)] = &[
    ("chat:submit", Action::Submit),
    ("chat:openQuestions", Action::OpenQuestions),
    ("chat:queueAfterTurn", Action::QueueAfterTurn),
    ("app:toggleTodos", Action::Details),
    ("app:toggleTranscript", Action::Transcript),
    ("chat:newline", Action::Newline),
    ("chat:cycleMode", Action::CycleMode),
    ("chat:imagePaste", Action::PasteImage),
    ("chat:cancel", Action::Interrupt),
    ("chat:fullHistory", Action::FullHistory),
    ("chat:backspace", Action::Backspace),
    ("chat:delete", Action::Delete),
    ("chat:lineStart", Action::LineStart),
    ("chat:lineEnd", Action::LineEnd),
    ("chat:cursorLeft", Action::Left),
    ("chat:cursorRight", Action::Right),
    ("chat:pageUp", Action::PageUp),
    ("chat:pageDown", Action::PageDown),
    ("history:previous", Action::Up),
    ("history:next", Action::Down),
    ("autocomplete:accept", Action::Complete),
    ("app:interrupt", Action::Quit),
    ("app:exit", Action::EndOfInput),
];

/// The keys of the screen before anyone changes them.
const DEFAULTS: &[(&str, &str)] = &[
    ("enter", "chat:submit"),
    ("ctrl+enter", "chat:openQuestions"),
    ("ctrl+q", "chat:queueAfterTurn"),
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
    ("escape", "chat:cancel"),
    ("ctrl+f", "chat:fullHistory"),
    ("shift+tab", "chat:cycleMode"),
    ("tab", "autocomplete:accept"),
    ("backspace", "chat:backspace"),
    ("delete", "chat:delete"),
    ("left", "chat:cursorLeft"),
    ("right", "chat:cursorRight"),
    ("up", "history:previous"),
    ("down", "history:next"),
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
        if text.split_whitespace().count() > 1 {
            return Err("a sequence of keys is not supported".to_owned());
        }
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
        if matches!(code, KeyCode::Char(_))
            && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return Err(
                "a character without Ctrl or Alt types text: it cannot be bound".to_owned(),
            );
        }
        Ok(Self { code, modifiers })
    }
}

/// The keys of the screen and what they do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    /// In the order they were set: the last one for a key is the one that counts. `None` frees
    /// the key.
    bindings: Vec<(Chord, Option<Action>)>,
}

impl Default for Keymap {
    fn default() -> Self {
        let bindings = DEFAULTS
            .iter()
            .filter_map(|(key, action)| Some((Chord::parse(key).ok()?, action_named(action))))
            .collect();
        Self { bindings }
    }
}

fn action_named(name: &str) -> Option<Action> {
    ACTIONS
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, action)| action.clone())
}

impl Keymap {
    /// What `key` asks for: the action bound to it, else the text it types.
    pub fn action(&self, key: &KeyEvent) -> Option<Action> {
        let chord = Chord::of(key);
        if let Some(bound) = self.bound(&chord) {
            return bound;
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
                .bound(&Chord {
                    code,
                    modifiers: KeyModifiers::NONE,
                })
                .flatten(),
        }
    }

    /// `Some(None)`: the key is bound to nothing on purpose.
    fn bound(&self, chord: &Chord) -> Option<Option<Action>> {
        self.bindings
            .iter()
            .rev()
            .find(|(bound, _)| bound == chord)
            .map(|(_, action)| action.clone())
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
            if !matches!(context, Some("Chat" | "Global")) {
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
            let chord = match Chord::parse(key) {
                Ok(chord) => chord,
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

    fn press(map: &Keymap, code: KeyCode, modifiers: KeyModifiers) -> Option<Action> {
        map.action(&key(code, modifiers))
    }

    #[test]
    fn every_default_key_and_action_is_readable() {
        for (key, action) in DEFAULTS {
            assert!(Chord::parse(key).is_ok(), "{key}");
            assert!(action_named(action).is_some(), "{action}");
        }
        assert_eq!(Keymap::default().bindings.len(), DEFAULTS.len());
    }

    #[test]
    fn the_defaults_are_the_keys_the_screen_always_had() {
        let map = Keymap::default();
        let ctrl = KeyModifiers::CONTROL;
        let none = KeyModifiers::NONE;
        assert_eq!(press(&map, KeyCode::Enter, none), Some(Action::Submit));
        assert_eq!(
            press(&map, KeyCode::Enter, ctrl),
            Some(Action::OpenQuestions)
        );
        assert_eq!(
            press(&map, KeyCode::Enter, KeyModifiers::SHIFT),
            Some(Action::Newline)
        );
        assert_eq!(
            press(&map, KeyCode::Enter, KeyModifiers::ALT),
            Some(Action::Newline)
        );
        assert_eq!(press(&map, KeyCode::Char('j'), ctrl), Some(Action::Newline));
        assert_eq!(press(&map, KeyCode::Char('c'), ctrl), Some(Action::Quit));
        assert_eq!(press(&map, KeyCode::Char('C'), ctrl), Some(Action::Quit));
        assert_eq!(
            press(&map, KeyCode::Char('d'), ctrl),
            Some(Action::EndOfInput)
        );
        assert_eq!(
            press(&map, KeyCode::Char('v'), ctrl),
            Some(Action::PasteImage)
        );
        assert_eq!(
            press(&map, KeyCode::BackTab, KeyModifiers::SHIFT),
            Some(Action::CycleMode)
        );
        assert_eq!(
            press(&map, KeyCode::Tab, KeyModifiers::SHIFT),
            Some(Action::CycleMode)
        );
        assert_eq!(press(&map, KeyCode::Tab, none), Some(Action::Complete));
        assert_eq!(press(&map, KeyCode::Tab, ctrl), None);
        assert_eq!(press(&map, KeyCode::Esc, none), Some(Action::Interrupt));
        assert_eq!(
            press(&map, KeyCode::Left, ctrl),
            Some(Action::Left),
            "bare key's action"
        );
        assert_eq!(press(&map, KeyCode::Char('x'), ctrl), None);
        assert_eq!(press(&map, KeyCode::F(5), none), None);
    }

    #[test]
    fn a_character_types_itself_with_or_without_shift() {
        let map = Keymap::default();
        assert_eq!(
            press(&map, KeyCode::Char('a'), KeyModifiers::NONE),
            Some(Action::Insert('a'))
        );
        assert_eq!(
            press(&map, KeyCode::Char('A'), KeyModifiers::SHIFT),
            Some(Action::Insert('A'))
        );
        assert_eq!(press(&map, KeyCode::Char('x'), KeyModifiers::ALT), None);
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
        assert!(
            Chord::parse("ctrl+k ctrl+s")
                .unwrap_err()
                .contains("sequence")
        );
        assert!(Chord::parse("x").unwrap_err().contains("types text"));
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

        let map = Keymap::default().with_claude_file(&file, "keybindings.json", &mut warnings);

        assert!(warnings.is_empty(), "{warnings:?}");
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(press(&map, KeyCode::Char('s'), ctrl), Some(Action::Submit));
        assert_eq!(press(&map, KeyCode::Char('d'), ctrl), None, "freed");
        assert_eq!(
            press(&map, KeyCode::Char('q'), KeyModifiers::ALT),
            Some(Action::EndOfInput)
        );
        assert_eq!(
            press(&map, KeyCode::Char('x'), ctrl),
            None,
            "another context"
        );
        assert_eq!(
            press(&map, KeyCode::Enter, KeyModifiers::NONE),
            Some(Action::Submit)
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

        let map = Keymap::default()
            .with_claude_file(&file, "keybindings.json", &mut warnings)
            .with_table(table.as_object().unwrap(), "tmrw.jsonc", &mut warnings);

        assert_eq!(
            press(&map, KeyCode::Char('s'), KeyModifiers::CONTROL),
            Some(Action::Newline)
        );
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        assert!(
            warnings
                .iter()
                .all(|warning| warning.starts_with("tmrw.jsonc: key binding"))
        );
        assert_eq!(
            press(&map, KeyCode::Char('q'), KeyModifiers::NONE),
            Some(Action::Insert('q'))
        );
    }
}

//! Turns what the terminal reports into what the user asks for. Which key asks for what is the
//! [`Keymap`]'s; by default Enter sends, and Shift+Enter, Alt+Enter and Ctrl+J add a line
//! (Shift+Enter only reaches the program on a terminal that reports it apart from Enter; a
//! trailing `\` before Enter works everywhere).

use crossterm::event::{Event, KeyEventKind, MouseEventKind};
use tmrw_core::Command;

use crate::app::{Action, App};
use crate::keymap::Keymap;

/// Lines a notch of the mouse wheel scrolls, unless `/scroll-speed` says otherwise.
pub(crate) const WHEEL_LINES: usize = 3;

/// What `event` asks for, if anything.
pub fn action(keymap: &mut Keymap, event: &Event) -> Option<Action> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => keymap.action(key),
        Event::Paste(text) => Some(Action::Paste(text.clone())),
        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => Some(Action::ScrollUp(WHEEL_LINES)),
            MouseEventKind::ScrollDown => Some(Action::ScrollDown(WHEEL_LINES)),
            _ => None,
        },
        _ => None,
    }
}

/// Lets `app` act on `event` and returns the command for the core, if there is one.
pub fn handle(app: &mut App, event: &Event) -> Vec<Command> {
    match event {
        Event::FocusGained => app.focus(true),
        Event::FocusLost => app.focus(false),
        Event::Mouse(mouse)
            if matches!(
                mouse.kind,
                MouseEventKind::Down(_) | MouseEventKind::Drag(_) | MouseEventKind::Up(_)
            ) =>
        {
            app.mouse(mouse.kind, mouse.column, mouse.row);
            return Vec::new();
        }
        // A key drops the selection; Esc does nothing else then.
        Event::Key(key)
            if key.kind != KeyEventKind::Release
                && app.clear_selection()
                && key.code == crossterm::event::KeyCode::Esc =>
        {
            return Vec::new();
        }
        _ => {}
    }
    // Releasing the key of the dictation ends it when it records while held.
    if let Event::Key(key) = event
        && key.kind == KeyEventKind::Release
    {
        let ends = app.voice_holding() && app.keymap_mut().action(key) == Some(Action::Voice);
        return if ends {
            app.commands(Action::VoiceRelease)
        } else {
            Vec::new()
        };
    }
    let Some(mut action) = action(app.keymap_mut(), event) else {
        return Vec::new();
    };
    // The wheel scrolls as far as `/scroll-speed` says.
    if let Event::Mouse(_) = event {
        action = match action {
            Action::ScrollUp(_) => Action::ScrollUp(app.scroll_speed()),
            Action::ScrollDown(_) => Action::ScrollDown(app.scroll_speed()),
            action => action,
        };
    }
    app.commands(action)
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventState, KeyModifiers, MouseEvent};

    use super::*;
    use crate::app::Header;

    fn action(event: &Event) -> Option<Action> {
        super::action(&mut Keymap::default(), event)
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        })
    }

    fn plain(code: KeyCode) -> Event {
        key(code, KeyModifiers::NONE)
    }

    fn app() -> App {
        App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: "/".into(),
            effort: None,
        })
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            handle(app, &plain(KeyCode::Char(ch)));
        }
    }

    #[test]
    fn tab_completes_the_suggestion() {
        let mut app = app();
        type_text(&mut app, "/he");

        handle(&mut app, &plain(KeyCode::Tab));

        assert!(app.composer().text().starts_with("/help"));
    }

    #[test]
    fn enter_sends_the_prompt() {
        let mut app = app();
        type_text(&mut app, "hi");

        let command = handle(&mut app, &plain(KeyCode::Enter));

        assert_eq!(
            command,
            [Command::Prompt {
                text: "hi".into(),
                images: Vec::new(),
            }]
        );
    }

    #[test]
    fn shift_enter_alt_enter_and_ctrl_j_add_a_line_instead_of_sending() {
        let mut app = app();
        type_text(&mut app, "a");
        for modifiers in [KeyModifiers::SHIFT, KeyModifiers::ALT] {
            assert_eq!(handle(&mut app, &key(KeyCode::Enter, modifiers)), []);
            type_text(&mut app, "b");
        }
        assert_eq!(
            handle(&mut app, &key(KeyCode::Char('j'), KeyModifiers::CONTROL)),
            []
        );
        type_text(&mut app, "c");

        assert_eq!(app.composer().lines(), ["a", "b", "b", "c"]);
        assert!(!app.is_running());
    }

    #[test]
    fn a_trailing_backslash_before_enter_adds_a_line() {
        let mut app = app();
        type_text(&mut app, "a\\");

        assert_eq!(handle(&mut app, &plain(KeyCode::Enter)), []);

        assert_eq!(app.composer().lines(), ["a", ""]);
    }

    #[test]
    fn escape_interrupts_the_running_turn() {
        let mut app = app();
        type_text(&mut app, "go");
        handle(&mut app, &plain(KeyCode::Enter));

        assert_eq!(handle(&mut app, &plain(KeyCode::Esc)), [Command::Interrupt]);
    }

    #[test]
    fn ctrl_c_twice_and_ctrl_d_on_an_empty_input_quit() {
        let mut twice = app();
        let ctrl_c = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
        handle(&mut twice, &ctrl_c);
        assert!(!twice.should_quit());
        handle(&mut twice, &ctrl_c);
        assert!(twice.should_quit());

        let mut eof = app();
        handle(&mut eof, &key(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(eof.should_quit());
    }

    #[test]
    fn a_paste_arrives_whole_and_never_sends() {
        let mut app = app();

        let command = handle(&mut app, &Event::Paste("one\ntwo\n".into()));

        assert_eq!(command, []);
        assert_eq!(app.composer().lines(), ["one", "two", ""]);
    }

    #[test]
    fn releases_and_unbound_keys_do_nothing() {
        let release = Event::Key(KeyEvent {
            kind: KeyEventKind::Release,
            ..KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)
        });
        assert_eq!(action(&release), None);
        assert_eq!(action(&plain(KeyCode::F(5))), None);
        assert_eq!(
            action(&key(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            None
        );
    }

    #[test]
    fn shift_tab_cycles_the_mode_and_a_plain_tab_completes() {
        assert_eq!(
            action(&key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            Some(Action::CycleMode)
        );
        assert_eq!(
            action(&key(KeyCode::Tab, KeyModifiers::SHIFT)),
            Some(Action::CycleMode)
        );
        assert_eq!(action(&plain(KeyCode::Tab)), Some(Action::Complete));
    }

    #[test]
    fn the_keys_of_the_app_are_the_ones_of_its_keymap() {
        let table = serde_json::json!({ "ctrl+s": "chat:submit", "enter": "chat:newline" });
        let keymap =
            Keymap::default().with_table(table.as_object().unwrap(), "tmrw.jsonc", &mut Vec::new());
        let mut app = app().with_keymap(keymap);
        type_text(&mut app, "hi");

        assert_eq!(handle(&mut app, &plain(KeyCode::Enter)), []);
        type_text(&mut app, "x");
        let command = handle(&mut app, &key(KeyCode::Char('s'), KeyModifiers::CONTROL));

        assert_eq!(
            command,
            [Command::Prompt {
                text: "hi\nx".into(),
                images: Vec::new(),
            }]
        );
    }

    #[test]
    fn the_wheel_and_the_page_keys_scroll() {
        let wheel = Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(action(&wheel), Some(Action::ScrollUp(WHEEL_LINES)));
        assert_eq!(action(&plain(KeyCode::PageUp)), Some(Action::PageUp));
        assert_eq!(action(&plain(KeyCode::PageDown)), Some(Action::PageDown));
    }
}

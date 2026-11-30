//! The commands the user types in the input: `/undo`, `/diff`. A line that starts with `/` and a
//! lowercase name is a command and never reaches the model. A new command is a type that
//! implements [`SlashCommand`], listed in [`COMMANDS`].

use crate::app::App;
use crate::conversation::Level;
use crate::pager::Pager;
use crate::workspace::{DiffScope, Undo as Undone};

pub(crate) trait SlashCommand: Sync {
    /// What follows the slash.
    fn name(&self) -> &'static str;

    /// Does the command; `args` is what follows its name, trimmed.
    fn run(&self, app: &mut App, args: &str);
}

const COMMANDS: &[&dyn SlashCommand] = &[&Undo, &Diff];

/// What became of a line the user sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Dispatch {
    /// Not a command: it is a prompt.
    Prompt,
    /// A command ran.
    Ran,
    /// It looks like a command and is not one.
    Unknown,
}

/// Runs `line` if it is a command of the list.
pub(crate) fn dispatch(app: &mut App, line: &str) -> Dispatch {
    let Some((name, args)) = parse(line) else {
        return Dispatch::Prompt;
    };
    match COMMANDS.iter().find(|command| command.name() == name) {
        Some(command) => {
            command.run(app, args);
            Dispatch::Ran
        }
        None => {
            let known: Vec<String> = COMMANDS
                .iter()
                .map(|command| format!("/{}", command.name()))
                .collect();
            app.notice(
                Level::Error,
                format!("Unknown command /{name}. Commands: {}", known.join(", ")),
            );
            Dispatch::Unknown
        }
    }
}

/// The name and the arguments of a command line: `/name` then anything.
fn parse(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    let rest = line.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (name, args) = rest.split_at(end);
    let valid = !name.is_empty()
        && name.starts_with(|ch: char| ch.is_ascii_lowercase())
        && name.chars().all(|ch| ch.is_ascii_lowercase() || ch == '-');
    valid.then(|| (name, args.trim()))
}

/// How many paths `/undo` names.
const LISTED: usize = 5;

/// `/undo`: the files go back to their state before the last turn that changed them.
struct Undo;

impl SlashCommand for Undo {
    fn name(&self) -> &'static str {
        "undo"
    }

    fn run(&self, app: &mut App, _args: &str) {
        if app.is_running() {
            app.notice(
                Level::Warning,
                "A turn is running: wait for it, or press Esc, before /undo.",
            );
            return;
        }
        let Some(workspace) = app.workspace() else {
            app.notice(Level::Warning, "/undo is not available in this session.");
            return;
        };
        match workspace.undo() {
            Ok(Undone::Nothing) => {
                app.notice(Level::Info, "Nothing to undo: no turn changed files.")
            }
            Ok(Undone::Restored(paths)) if paths.is_empty() => app.notice(
                Level::Info,
                "The last turn that changed files left them as they were: nothing to restore.",
            ),
            Ok(Undone::Restored(paths)) => {
                let mut shown = paths.iter().take(LISTED).cloned().collect::<Vec<_>>();
                if paths.len() > LISTED {
                    shown.push(format!("and {} more", paths.len() - LISTED));
                }
                let shown = shown.join(", ");
                app.notice(
                    Level::Info,
                    format!(
                        "Restored {} file(s) to their state before the last turn that changed \
                         files: {shown}.",
                        paths.len()
                    ),
                );
                // The history of the conversation is not rewritten: the model learns it with the
                // next prompt.
                app.tell_model(format!(
                    "The user ran /undo: the files changed by the last turn that modified files \
                     were restored to their previous state ({shown}). What the tool results of \
                     that turn said about them is out of date."
                ));
            }
            Err(message) => app.notice(Level::Error, format!("/undo failed: {message}")),
        }
    }
}

/// `/diff` shows what the session changed, `/diff turn` what the last turn that changed files did.
struct Diff;

impl SlashCommand for Diff {
    fn name(&self) -> &'static str {
        "diff"
    }

    fn run(&self, app: &mut App, args: &str) {
        let (scope, title) = match args {
            "" | "session" => (DiffScope::Session, "Changes of the session"),
            "turn" => (
                DiffScope::LastTurn,
                "Changes of the last turn that changed files",
            ),
            _ => {
                app.notice(Level::Error, "Usage: /diff [session|turn]");
                return;
            }
        };
        let Some(workspace) = app.workspace() else {
            app.notice(Level::Warning, "/diff is not available in this session.");
            return;
        };
        match workspace.diff(scope) {
            Ok(patch) if patch.trim().is_empty() => {
                app.notice(Level::Info, "No file changed since the snapshot.");
            }
            Ok(patch) => app.show(Pager::new(title, &patch)),
            Err(message) => app.notice(Level::Error, format!("/diff failed: {message}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::app::{Action, Header};
    use crate::conversation::Entry;
    use crate::workspace::Workspace;

    /// A workspace that records what it was asked and answers as told.
    #[derive(Debug, Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
        undo: Mutex<Option<Result<Undone, String>>>,
        diff: Mutex<String>,
    }

    impl Workspace for Fake {
        fn begin_turn(&self) {
            self.calls.lock().unwrap().push("begin_turn".into());
        }

        fn undo(&self) -> Result<Undone, String> {
            self.calls.lock().unwrap().push("undo".into());
            self.undo
                .lock()
                .unwrap()
                .take()
                .unwrap_or(Ok(Undone::Nothing))
        }

        fn diff(&self, scope: DiffScope) -> Result<String, String> {
            self.calls.lock().unwrap().push(format!("diff {scope:?}"));
            Ok(self.diff.lock().unwrap().clone())
        }
    }

    fn app(workspace: &Arc<Fake>) -> App {
        App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: "/".into(),
        })
        .with_workspace(workspace.clone())
    }

    fn submit(app: &mut App, text: &str) -> Option<tmrw_core::Command> {
        app.apply(Action::Paste(text.into()));
        app.apply(Action::Submit)
    }

    fn last_notice(app: &App) -> String {
        match app.conversation().entries().last() {
            Some(Entry::Notice { text, .. }) => text.clone(),
            other => panic!("no notice: {other:?}"),
        }
    }

    #[test]
    fn a_command_is_a_slash_and_a_lowercase_name() {
        assert_eq!(parse("/undo"), Some(("undo", "")));
        assert_eq!(parse("  /diff  turn "), Some(("diff", "turn")));
        assert_eq!(parse("/diff\nturn"), Some(("diff", "turn")));
        assert_eq!(parse("undo"), None);
        assert_eq!(parse("/"), None);
        assert_eq!(parse("/usr/bin is missing"), None);
        assert_eq!(parse("/Undo"), None);
        assert_eq!(parse("//undo"), None);
    }

    #[test]
    fn undo_restores_tells_the_conversation_and_never_goes_to_the_model() {
        let fake = Arc::new(Fake::default());
        *fake.undo.lock().unwrap() = Some(Ok(Undone::Restored(vec!["a.rs".into(), "b.rs".into()])));
        let mut app = app(&fake);

        assert_eq!(submit(&mut app, "/undo"), None);

        assert_eq!(*fake.calls.lock().unwrap(), ["undo"]);
        assert!(!app.is_running());
        assert!(app.composer().is_empty());
        let notice = last_notice(&app);
        assert!(
            notice.contains("Restored 2 file(s)") && notice.contains("a.rs, b.rs"),
            "{notice}"
        );

        // The model hears of it with the next prompt, and the screen shows only what was typed.
        let command = submit(&mut app, "go on");
        let Some(tmrw_core::Command::Prompt { text }) = command else {
            panic!("no prompt");
        };
        assert!(text.contains("/undo") && text.ends_with("go on"), "{text}");
        assert!(matches!(
            app.conversation().entries().last(),
            Some(Entry::User(typed)) if typed == "go on"
        ));
        app.on_event(&tmrw_core::Event::Interrupted {
            session_id: tmrw_core::SessionId("s".into()),
        });
        let Some(tmrw_core::Command::Prompt { text }) = submit(&mut app, "again") else {
            panic!("no prompt");
        };
        assert_eq!(text, "again", "the note is told once");
    }

    #[test]
    fn undo_with_nothing_to_restore_says_so() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);

        submit(&mut app, "/undo");

        assert!(last_notice(&app).contains("Nothing to undo"));
        *fake.undo.lock().unwrap() = Some(Err("git is missing".into()));
        submit(&mut app, "/undo");
        assert!(last_notice(&app).contains("/undo failed: git is missing"));
    }

    #[test]
    fn undo_waits_for_the_turn_to_end() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);
        submit(&mut app, "work");

        submit(&mut app, "/undo");

        assert_eq!(*fake.calls.lock().unwrap(), ["begin_turn"], "no undo asked");
        assert!(last_notice(&app).contains("A turn is running"));
    }

    #[test]
    fn diff_opens_the_pager_on_the_scope_and_a_key_closes_it() {
        let fake = Arc::new(Fake::default());
        *fake.diff.lock().unwrap() = "--- a\n+++ b\n+new".into();
        let mut app = app(&fake);

        submit(&mut app, "/diff turn");

        assert_eq!(*fake.calls.lock().unwrap(), ["diff LastTurn"]);
        assert!(app.pager().is_some());
        app.apply(Action::Insert('x'));
        assert!(app.pager().is_some(), "typing does not close it nor type");
        assert!(app.composer().is_empty());
        app.apply(Action::Interrupt);
        assert!(app.pager().is_none());

        submit(&mut app, "/diff");
        assert_eq!(fake.calls.lock().unwrap()[1], "diff Session");
        app.apply(Action::Insert('q'));
        assert!(app.pager().is_none());
    }

    #[test]
    fn an_empty_diff_is_a_notice_and_a_bad_argument_a_usage() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);

        submit(&mut app, "/diff");
        assert!(app.pager().is_none());
        assert!(last_notice(&app).contains("No file changed"));

        submit(&mut app, "/diff everything");
        assert!(last_notice(&app).contains("Usage: /diff"));
    }

    #[test]
    fn an_unknown_command_is_refused_and_stays_in_the_input() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);

        assert_eq!(submit(&mut app, "/nope now"), None);

        let notice = last_notice(&app);
        assert!(notice.contains("Unknown command /nope") && notice.contains("/undo, /diff"));
        assert_eq!(app.composer().text(), "/nope now");
        assert!(!app.is_running());
    }

    #[test]
    fn without_a_workspace_the_commands_say_they_are_unavailable() {
        let mut app = App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: "/".into(),
        });

        submit(&mut app, "/undo");
        assert!(last_notice(&app).contains("not available"));
        submit(&mut app, "/diff");
        assert!(last_notice(&app).contains("not available"));
    }
}

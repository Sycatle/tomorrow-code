//! The commands the user types in the input: `/help`, `/clear`, `/model`, `/resume`, `/undo`...
//! A line that starts with `/` and a lowercase name is a command and never reaches the model. A
//! new command is a type that implements [`SlashCommand`], listed in [`COMMANDS`]; the list
//! under the input and `/help` read it from there.

use tmrw_config::Lang;
use tmrw_core::{Autocompact as Setting, Command, DiffScope, SnapshotError, Undo as Undone};
use tmrw_core::{Refusal, Severity};
use tmrw_provider::Effort as Reasoning;

use crate::app::App;
use crate::conversation::{Entry, Level, ToolState};
use crate::host::Switch;
use crate::pager::Pager;
use crate::picker::{Choice, Item, Picker};
use crate::skills::Origin;
use crate::snapshots::FilesRequest;
use crate::suggest::CommandInfo;

pub(crate) trait SlashCommand: Sync {
    /// What follows the slash.
    fn name(&self) -> &'static str;

    /// One line for the list of commands.
    fn summary(&self) -> &'static str;

    /// Other names it answers to, as Claude Code's aliases.
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// Does the command; `args` is what follows its name, trimmed.
    fn run(&self, app: &mut App, args: &str);
}

const COMMANDS: &[&dyn SlashCommand] = &[
    &Help,
    &Agents,
    &Worktree,
    &Clear,
    &Background,
    &Teleport,
    &Stop,
    &Model,
    &Effort,
    &Fast,
    &Advisor,
    &Resume,
    &Rename,
    &Archive,
    &Delete,
    &Ticket,
    &Branch,
    &Fork,
    &Cost,
    &Stats,
    &Cockpit,
    &Usage,
    &RateLimitOptions,
    &Insights,
    &Share,
    &Project,
    &Status,
    &Config,
    &DebugConfig,
    &Experimental,
    &Warnings,
    &Keybindings,
    &TerminalSetup,
    &Context,
    &Compact,
    &Autocompact,
    &Pin,
    &Rollout,
    &AutoReview,
    &Rewind,
    &Redo,
    &Diff,
    &Export,
    &Copy,
    &Raw,
    &Btw,
    &Subtask,
    &Focus,
    &Tui,
    &VimToggle,
    &VoiceToggle,
    &ScrollSpeed,
    &Chrome,
    &ListAgentsCommand,
    &ThemeCommand,
    &Recap,
    &Depth,
    &Full,
    &Tasks,
    &Mcp,
    &Ide,
    &Desktop,
    &InstallGithubApp,
    &Update,
    &ReleaseNotes,
    &Restart,
    &Login,
    &Logout,
    &Exit,
];

/// The commands, for the list under the input: those of the screen, then those of the host
/// (`hosted`) whose name none of the screen's takes, as Claude Code lets a built-in command win.
pub(crate) fn catalog(hosted: Vec<CommandInfo>, lang: Lang) -> Vec<CommandInfo> {
    let own = COMMANDS.iter().map(|command| CommandInfo {
        name: command.name().to_owned(),
        summary: command.summary().to_owned(),
        origin: Origin::BuiltIn,
    });
    let hosted = hosted
        .into_iter()
        .filter(|info| COMMANDS.iter().all(|command| command.name() != info.name));
    own.chain(hosted)
        .map(|mut info| {
            if info.origin == Origin::BuiltIn {
                info.summary =
                    crate::words::commands::summary(lang, &info.name, &info.summary).to_owned();
            }
            info
        })
        .collect()
}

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
    match COMMANDS
        .iter()
        .find(|command| command.name() == name || command.aliases().contains(&name))
    {
        Some(command) => {
            command.run(app, args);
            Dispatch::Ran
        }
        // A skill or command of the session: it goes as a prompt, which the host loads.
        None if app.knows_command(name) => Dispatch::Prompt,
        None => {
            let known: Vec<String> = COMMANDS
                .iter()
                .map(|command| format!("/{}", command.name()))
                .collect();
            app.notice(
                Level::Error,
                crate::words::keys::unknown_command(app.lang(), name, &known.join(", ")),
            );
            Dispatch::Unknown
        }
    }
}

/// Whether `name` is a command of the screen itself.
pub(crate) fn is_own(name: &str) -> bool {
    COMMANDS.iter().any(|command| command.name() == name)
}

/// Runs the command `name` without arguments, as a key asks for it; returns what it asks of the
/// core.
pub(crate) fn run(app: &mut App, name: &str) -> Option<Command> {
    let command = COMMANDS.iter().find(|command| command.name() == name)?;
    command.run(app, "");
    app.take_asked()
}

/// `/agents` opens the dialog of the agents, as Claude Code 2.1.330: by source, to view, edit,
/// delete or create one.
struct Agents;

impl SlashCommand for Agents {
    fn name(&self) -> &'static str {
        "agents"
    }

    fn summary(&self) -> &'static str {
        "Manage agent configurations"
    }

    fn run(&self, app: &mut App, _args: &str) {
        if !app.open_agents() {
            app.notice(Level::Info, "Agents are not available in this session.");
        }
    }
}

/// `/worktree [name]` moves the session into a git worktree, as `EnterWorktree` does: the model
/// is asked to call the tool, with the name when one is given.
struct Worktree;

impl SlashCommand for Worktree {
    fn name(&self) -> &'static str {
        "worktree"
    }

    fn summary(&self) -> &'static str {
        "Work in a new git worktree (optionally named)"
    }

    fn run(&self, app: &mut App, args: &str) {
        if app.is_running() {
            app.notice(
                Level::Warning,
                "A turn is running: wait for it, or press Esc, before /worktree.",
            );
            return;
        }
        let text = match args {
            "" => "Call the EnterWorktree tool now, with no name.".to_owned(),
            name => format!("Call the EnterWorktree tool now, with the name \"{name}\"."),
        };
        app.ask(Command::Prompt {
            text,
            images: Vec::new(),
        });
    }
}

/// `/tasks` (alias `/bashes`) lists the work of the session in the background, as Claude Code
/// 2.1.330: each subagent with its model and effort and each command with how long it ran, then
/// those that ended under « Earlier in this session ». Enter shows one, with its report; the last
/// row stops them all.
struct Tasks;

impl SlashCommand for Tasks {
    fn name(&self) -> &'static str {
        "tasks"
    }

    fn summary(&self) -> &'static str {
        "View and manage this session's background work"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["bashes"]
    }

    fn run(&self, app: &mut App, _args: &str) {
        let tasks = app.tasks().all();
        if tasks.is_empty() {
            app.notice(Level::Info, "No tasks are currently running.");
            return;
        }
        let row = |(at, task): (usize, &crate::tasks::Task)| {
            let kind = match task.kind {
                crate::tasks::Kind::Agent => task.runs_on(),
                crate::tasks::Kind::Command => "shell".to_owned(),
            };
            let state = match task.ending() {
                None => "running",
                Some(crate::tasks::Ending::Done) => "completed",
                Some(crate::tasks::Ending::Failed) => "failed",
                Some(crate::tasks::Ending::Stopped) => "stopped",
            };
            Item::new(
                Choice::Task(at),
                format!("{} · {}", task.name, task.label),
                format!("{kind} · {state} · {}", crate::narration::short(task.ran())),
            )
        };
        let mut items: Vec<Item> = tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.ending().is_none())
            .map(row)
            .collect();
        let running = items.len();
        let earlier: Vec<Item> = tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.ending().is_some())
            .map(row)
            .collect();
        if !earlier.is_empty() {
            items.push(Item::new(Choice::NeverMind, "Earlier in this session", ""));
            items.extend(earlier);
        }
        if running > 0 {
            items.push(Item::new(
                Choice::StopTasks,
                "Stop every background task",
                "ctrl+x ctrl+k",
            ));
        }
        app.pick(Picker::new("Background tasks", items));
    }
}

/// What `/tasks` shows of the task `at`.
pub(crate) fn show_task(app: &mut App, at: usize) {
    let Some(task) = app.tasks().all().get(at) else {
        return;
    };
    let state = match task.ending() {
        None => "running",
        Some(crate::tasks::Ending::Done) => "completed",
        Some(crate::tasks::Ending::Failed) => "failed",
        Some(crate::tasks::Ending::Stopped) => "stopped",
    };
    let mut text = format!(
        "{}\n\nid: {}\nmodel: {}\nstatus: {state}\nruntime: {}\n",
        task.label,
        task.id,
        task.runs_on(),
        crate::narration::precise(task.ran())
    );
    if task.kind == crate::tasks::Kind::Command {
        text.push_str(&format!("command: {}\n", task.name));
    }
    if !task.report.is_empty() {
        text.push_str(&format!("\n{}\n", task.report));
    }
    if task.kind == crate::tasks::Kind::Agent && !task.id.is_empty() {
        let (id, name, running) = (task.id.clone(), task.name.clone(), task.ending().is_none());
        let command = app.open_agent(&id, &name, running);
        app.ask(command);
        return;
    }
    let title = task.name.clone();
    let reopen =
        (task.kind == crate::tasks::Kind::Agent && task.ending().is_some() && !task.id.is_empty())
            .then(|| format!("Send a message to agent {} to continue: ", task.id));
    if reopen.is_some() {
        text.push_str(
            "\nThe prompt is ready to write to it: SendMessage reopens it from its journal.\n",
        );
    }
    app.show(Pager::new(&title, &text));
    if let Some(draft) = reopen {
        app.prefill(&draft);
    }
}

/// `/keybindings` opens the `keybindings.json` of Claude Code in the user's editor, written with
/// the default keys first when it does not exist, as Claude Code does.
struct TerminalSetup;

impl SlashCommand for TerminalSetup {
    fn name(&self) -> &'static str {
        "terminal-setup"
    }

    fn summary(&self) -> &'static str {
        "Install Shift+Enter key binding for newlines"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
            app.notice(Level::Warning, "/terminal-setup: no home folder.");
            return;
        };
        match crate::terminal_setup::run(|name| std::env::var(name).ok(), &home) {
            Ok(said) => app.notice(Level::Info, said),
            Err(said) => app.notice(Level::Warning, said),
        }
    }
}

struct Keybindings;

impl SlashCommand for Keybindings {
    fn name(&self) -> &'static str {
        "keybindings"
    }

    fn summary(&self) -> &'static str {
        "Open your keyboard shortcuts file"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["keymap"]
    }

    fn run(&self, app: &mut App, _args: &str) {
        let Some(path) = app.keymap().file().map(std::path::Path::to_path_buf) else {
            app.notice(
                Level::Warning,
                "/keybindings: no folder of Claude Code to keep the file in.",
            );
            return;
        };
        if !path.exists() {
            let written = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&path, crate::keymap::Keymap::template()));
            if let Err(error) = written {
                app.notice(
                    Level::Error,
                    format!(
                        "/keybindings: {} cannot be written: {error}",
                        path.display()
                    ),
                );
                return;
            }
        }
        app.notice(
            Level::Info,
            format!(
                "Opened {}; the keys apply at the next start.",
                path.display()
            ),
        );
        app.open_in_editor(&path);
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

/// `/export [filename]`: the conversation as text, to a file of the project when named, else
/// to the clipboard or a file, as chosen.
struct Export;

impl SlashCommand for Export {
    fn name(&self) -> &'static str {
        "export"
    }

    fn summary(&self) -> &'static str {
        "export the current conversation to a file or clipboard"
    }

    fn run(&self, app: &mut App, args: &str) {
        if app.conversation().is_empty() {
            app.notice(Level::Info, "Nothing to export: the conversation is empty.");
            return;
        }
        if !args.is_empty() {
            export_to_file(app, args);
            return;
        }
        let file = crate::export::file(
            std::path::Path::new(&app.header().cwd),
            "",
            app.conversation(),
        );
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let items = vec![
            Item::new(Choice::ExportClipboard, "Copy to clipboard", ""),
            Item::new(Choice::ExportFile, "Save to file", name),
            Item::new(Choice::NeverMind, "Cancel", ""),
        ];
        app.pick(Picker::new("Export conversation", items));
    }
}

/// `/export`: the conversation to the clipboard.
pub(crate) fn export_to_clipboard(app: &mut App) {
    let text = crate::export::text(app.conversation());
    app.copy(text);
    app.notice(Level::Info, "Conversation copied to clipboard");
}

/// `/export`: the conversation to the file `name` of the project, or the one named after it.
pub(crate) fn export_to_file(app: &mut App, name: &str) {
    let path = crate::export::file(
        std::path::Path::new(&app.header().cwd),
        name,
        app.conversation(),
    );
    match std::fs::write(&path, crate::export::text(app.conversation())) {
        Ok(()) => app.notice(
            Level::Info,
            format!("Conversation exported to: {}", path.display()),
        ),
        Err(error) => app.notice(
            Level::Error,
            format!("Failed to export conversation: {error}"),
        ),
    }
}

/// `/copy [N]`: the last answer, or the one N answers back, to the clipboard (OSC 52).
/// `/btw <question>`: a question on the side, as Claude Code 2.1.330. The turn that runs goes
/// on; the answer shows over the conversation and stays out of it.
struct Btw;

impl SlashCommand for Btw {
    fn name(&self) -> &'static str {
        "btw"
    }

    fn summary(&self) -> &'static str {
        "ask a side question without interrupting Claude"
    }

    fn run(&self, app: &mut App, args: &str) {
        if args.is_empty() {
            app.notice(Level::Error, "Usage: /btw <question>");
            return;
        }
        app.show(Pager::new(format!("/btw {args}"), "Answering…"));
        app.ask(Command::Aside {
            question: args.to_owned(),
        });
    }
}

/// `/subtask <task>`: a fork of the conversation works on the task in the background, and its
/// report comes back here, as Claude Code 2.1.330.
struct Subtask;

impl SlashCommand for Subtask {
    fn name(&self) -> &'static str {
        "subtask"
    }

    fn summary(&self) -> &'static str {
        "send a subagent off with your full context; its result comes back here"
    }

    fn run(&self, app: &mut App, args: &str) {
        if args.is_empty() {
            app.notice(Level::Info, "Usage: /subtask <task>");
            return;
        }
        app.ask(Command::Subtask {
            task: args.to_owned(),
        });
    }
}

/// `/focus [on|off]`: the prompts, the answers and the recaps of the turns, nothing of the work
/// in between, as Claude Code 2.1.330. Ctrl+O still shows everything.
struct Focus;

impl SlashCommand for Focus {
    fn name(&self) -> &'static str {
        "focus"
    }

    fn summary(&self) -> &'static str {
        "toggle focus view: just your prompt, summary, and response"
    }

    fn run(&self, app: &mut App, args: &str) {
        let on = match args {
            "" => !app.conversation().focused(),
            "on" => true,
            "off" => false,
            _ => {
                app.notice(Level::Error, "Usage: /focus [on|off]");
                return;
            }
        };
        app.set_focus(on);
        app.notice(
            Level::Info,
            match on {
                true => {
                    "Focus view on: your prompts, the responses and the summaries of the turns."
                }
                false => "Focus view off.",
            },
        );
    }
}

/// `/tui [classic|fullscreen]`: tmrw draws only in fullscreen (decision L10-4).
struct Tui;

impl SlashCommand for Tui {
    fn name(&self) -> &'static str {
        "tui"
    }

    fn summary(&self) -> &'static str {
        "show the rendering of the terminal (fullscreen)"
    }

    fn run(&self, app: &mut App, args: &str) {
        match args {
            "" | "fullscreen" => app.notice(
                Level::Info,
                "Rendering: fullscreen, the only one of tmrw. Ctrl+O opens the whole transcript.",
            ),
            "classic" => app.notice(
                Level::Info,
                "tmrw has only the fullscreen rendering: Ctrl+O opens the whole transcript to \
                 scroll through and copy from.",
            ),
            _ => app.notice(Level::Error, "Usage: /tui [classic|fullscreen]"),
        }
    }
}

/// `/theme [name]`, `/theme edit <name>`: the colours of the screen, as Claude Code's command;
/// a custom theme is a JSON file tmrw lists as `custom:<name>`.
struct ThemeCommand;

impl SlashCommand for ThemeCommand {
    fn name(&self) -> &'static str {
        "theme"
    }

    fn summary(&self) -> &'static str {
        "Change the theme"
    }

    fn run(&self, app: &mut App, args: &str) {
        if let Some(name) = args.strip_prefix("edit") {
            let name = name.trim().trim_start_matches("custom:");
            if name.is_empty() {
                app.notice(Level::Error, "Usage: /theme edit <name>");
                return;
            }
            match app.edit_custom_theme(name) {
                Ok(path) => app.notice(
                    Level::Info,
                    format!(
                        "Editing {}. Apply it with /theme custom:{name}.",
                        path.display()
                    ),
                ),
                Err(error) => app.notice(Level::Error, error),
            }
            return;
        }
        if !args.is_empty() {
            match app.set_theme(args) {
                Ok(()) => app.notice(Level::Info, format!("Theme set to {args}")),
                Err(error) => app.notice(Level::Error, error),
            }
            return;
        }
        let (current, names) = app.theme_names();
        let items = names
            .into_iter()
            .map(|name| {
                let detail = match name.as_str() {
                    "auto" => "follow the terminal's background",
                    "dark-daltonized" | "light-daltonized" => "colour-blind friendly",
                    "dark-high-contrast" | "light-high-contrast" => "high contrast",
                    name if name.starts_with("custom:") => "custom (/theme edit <name>)",
                    _ => "",
                };
                let item = Item::new(Choice::Theme(name.clone()), name.clone(), detail);
                if name == current {
                    item.current()
                } else {
                    item
                }
            })
            .collect();
        let note = app.syntax_note();
        app.pick(Picker::new("Theme", items).with_note(note));
    }
}

/// `/scroll-speed [lines]`: how far a notch of the mouse wheel scrolls.
struct ScrollSpeed;

impl SlashCommand for ScrollSpeed {
    fn name(&self) -> &'static str {
        "scroll-speed"
    }

    fn summary(&self) -> &'static str {
        "Set the mouse wheel scroll speed"
    }

    fn run(&self, app: &mut App, args: &str) {
        if args.is_empty() {
            let lines = app.scroll_speed();
            app.notice(
                Level::Info,
                format!("Scroll speed: {lines} lines per notch. Usage: /scroll-speed <1-20>"),
            );
            return;
        }
        let result = args
            .parse::<usize>()
            .map_err(|_| "Usage: /scroll-speed <1-20>".to_owned())
            .and_then(|lines| app.set_scroll_speed(lines).map(|()| lines));
        match result {
            Ok(lines) => app.notice(
                Level::Info,
                format!("Scroll speed set to {lines} lines per notch."),
            ),
            Err(error) => app.notice(Level::Error, error),
        }
    }
}

/// `/voice`: the dictation, on or off.
struct VoiceToggle;

impl SlashCommand for VoiceToggle {
    fn name(&self) -> &'static str {
        "voice"
    }

    fn summary(&self) -> &'static str {
        "Toggle voice dictation"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let message = match app.toggle_voice() {
            true => match app.voice().settings().mode {
                crate::voice::Mode::Hold => {
                    "Voice mode enabled. Hold Alt+V to talk, release to transcribe."
                }
                crate::voice::Mode::Tap => {
                    "Voice mode enabled. Tap Alt+V to start, tap again to transcribe."
                }
            },
            false => "Voice mode disabled.",
        };
        app.notice(Level::Info, message);
    }
}

/// `/vim`: the vim mode of the input, on or off, as Claude Code's command.
struct VimToggle;

impl SlashCommand for VimToggle {
    fn name(&self) -> &'static str {
        "vim"
    }

    fn summary(&self) -> &'static str {
        "Toggle between Vim and Normal editing modes"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let message = match app.toggle_vim() {
            true => {
                "Editor mode set to vim. Use Escape key to toggle between INSERT and NORMAL modes."
            }
            false => "Editor mode set to normal. Using standard (readline) keyboard bindings.",
        };
        app.notice(Level::Info, message);
    }
}

/// `/depth`: switches the session between direct and autonomous.
struct Depth;

impl SlashCommand for Depth {
    fn name(&self) -> &'static str {
        "depth"
    }

    fn summary(&self) -> &'static str {
        "switch between direct and autonomous mode"
    }

    fn run(&self, app: &mut App, _args: &str) {
        app.toggle_depth();
    }
}

/// `/recap`: the session in one line, written by the small model.
struct Recap;

impl SlashCommand for Recap {
    fn name(&self) -> &'static str {
        "recap"
    }

    fn summary(&self) -> &'static str {
        "generate a one-line session recap now"
    }

    fn run(&self, app: &mut App, _args: &str) {
        app.ask_recap();
    }
}

/// `/raw [on|off]`: the answers drawn as the model wrote them, for selecting and copying.
struct Raw;

impl SlashCommand for Raw {
    fn name(&self) -> &'static str {
        "raw"
    }

    fn summary(&self) -> &'static str {
        "toggle raw mode: answers as written, no gutter, no wrapping"
    }

    fn run(&self, app: &mut App, args: &str) {
        let on = match args {
            "" => !app.conversation().raw(),
            "on" => true,
            "off" => false,
            _ => {
                app.notice(Level::Error, "Usage: /raw [on|off]");
                return;
            }
        };
        app.set_raw(on);
        app.notice(
            Level::Info,
            if on { "Raw mode on." } else { "Raw mode off." },
        );
    }
}

struct Copy;

impl SlashCommand for Copy {
    fn name(&self) -> &'static str {
        "copy"
    }

    fn summary(&self) -> &'static str {
        "copy the last response to clipboard (/copy 2 for the one before)"
    }

    fn run(&self, app: &mut App, args: &str) {
        let back = match args {
            "" => 1,
            n => match n.parse::<usize>() {
                Ok(n) if n > 0 => n,
                _ => {
                    app.notice(Level::Error, "Usage: /copy [N]");
                    return;
                }
            },
        };
        let Some(answer) = crate::export::answer(app.conversation(), back).map(str::to_owned)
        else {
            app.notice(Level::Info, "No response to copy.");
            return;
        };
        let (chars, lines) = (answer.chars().count(), answer.lines().count());
        app.copy(answer);
        app.notice(
            Level::Info,
            format!("Copied to clipboard ({chars} characters, {lines} lines)"),
        );
    }
}

/// How many paths `/undo` names.
const LISTED: usize = 5;

/// `/rewind` (Claude Code's aliases `/checkpoint` and `/undo`): the prompts of the conversation to
/// go back before, the last one first chosen; then what to restore of before it.
struct Rewind;

impl SlashCommand for Rewind {
    fn name(&self) -> &'static str {
        "rewind"
    }

    fn summary(&self) -> &'static str {
        "restore the code and/or the conversation to a previous point (/rewind [context])"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["checkpoint", "undo"]
    }

    fn run(&self, app: &mut App, args: &str) {
        app.add_rewind_context(args);
        open_rewind(app);
    }
}

/// Opens the list of the prompts to rewind to (`/rewind`, Esc twice).
pub(crate) fn open_rewind(app: &mut App) {
    if app.is_running() {
        app.notice(
            Level::Warning,
            "A turn is running: wait for it, or press Esc, before /rewind.",
        );
        return;
    }
    let prompts: Vec<String> = app
        .conversation()
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            Entry::User(text) => Some(text.clone()),
            _ => None,
        })
        .collect();
    if prompts.is_empty() {
        app.notice(Level::Info, "Nothing to rewind to: no prompt was sent yet.");
        return;
    }
    let count = prompts.len();
    let items = prompts
        .iter()
        .enumerate()
        .map(|(at, text)| {
            let line = text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default();
            let item = Item::new(Choice::RewindPoint(count - at), line, "");
            if at + 1 == count {
                item.current()
            } else {
                item
            }
        })
        .collect();
    app.pick(Picker::new("Rewind to before a prompt", items));
}

/// The choices of what to restore from before the prompt `back` (counted from the last one).
pub(crate) fn rewind_choices(app: &mut App, back: usize) {
    let restore = |conversation, code| Choice::Rewind {
        back,
        conversation,
        code,
    };
    let items = vec![
        Item::new(restore(true, true), "Restore code and conversation", ""),
        Item::new(restore(true, false), "Restore conversation", ""),
        Item::new(restore(false, true), "Restore code", ""),
        Item::new(Choice::NeverMind, "Never mind", ""),
    ];
    app.pick(Picker::new("Rewind", items));
}

/// Asks the core to restore what was chosen from before the prompt `back`.
pub(crate) fn rewind(app: &mut App, back: usize, conversation: bool, code: bool) {
    let code_since = match code {
        false => None,
        true => {
            let times = app
                .host()
                .map(|host| host.prompt_times(&app.header().session_id))
                .unwrap_or_default();
            let since = times.len().checked_sub(back).map(|at| times[at]);
            if since.is_none() {
                app.notice(
                    Level::Error,
                    "Couldn't restore the code: the time of that prompt is not in the journal.",
                );
                if !conversation {
                    return;
                }
            }
            since
        }
    };
    let mode = conversation
        .then(|| {
            let host = app.host()?;
            let id = app.header().session_id.clone();
            let times = host.prompt_times(&id);
            let at = times.len().checked_sub(back).map(|at| times[at])?;
            host.permission_mode_at(&id, at)
        })
        .flatten();
    app.set_rewind_mode(mode);
    app.set_rewind_back(conversation.then_some(back));
    app.ask(Command::Rewind {
        back,
        conversation,
        code_since,
    });
}

/// `/rewind` put the files back over another commit of the user's git than the one checked out
/// then: told, not refused.
pub(crate) fn warn_head_moved(app: &mut App, moved: &tmrw_core::HeadMoved) {
    let short = |commit: &str| commit.get(..8).unwrap_or(commit).to_owned();
    app.notice(
        Level::Warning,
        format!(
            "Git HEAD moved since that point ({} -> {}): the files were restored anyway; check \
             `git status`.",
            short(&moved.from),
            short(&moved.to)
        ),
    );
}

/// Shows what [`Command::Rewind`] came to.
pub(crate) fn finish_rewind(
    app: &mut App,
    conversation: Result<Option<String>, String>,
    code: Option<Result<Undone, SnapshotError>>,
) {
    let restored_conversation = match conversation {
        Ok(Some(prompt)) => {
            app.cut_rewound();
            app.notice(Level::Info, "Conversation restored to before that prompt.");
            app.take_back_prompt(&prompt);
            app.restore_rewind_mode();
            true
        }
        Ok(None) => {
            app.set_rewind_back(None);
            false
        }
        Err(message) => {
            app.set_rewind_back(None);
            app.notice(
                Level::Error,
                format!("Failed to restore the conversation: {message}"),
            );
            false
        }
    };
    if let Some(context) = app.take_rewind_context() {
        app.tell_model(format!("The user ran /rewind and added: {context}"));
    }
    match code {
        None => {}
        Some(Ok(Undone::Nothing)) => app.notice(
            Level::Info,
            "No file changed since that prompt: nothing to restore.",
        ),
        Some(Ok(Undone::Restored { paths })) => {
            let mut shown = paths.iter().take(LISTED).cloned().collect::<Vec<_>>();
            if paths.len() > LISTED {
                shown.push(format!("and {} more", paths.len() - LISTED));
            }
            let shown = shown.join(", ");
            app.notice(
                Level::Info,
                format!(
                    "Restored {} file(s) to their state before that prompt: {shown}.",
                    paths.len()
                ),
            );
            if !restored_conversation {
                app.tell_model(format!(
                    "The user ran /rewind: files were restored to their state before an earlier \
                     prompt ({shown}). What the tool results since said about them is out of date."
                ));
            }
        }
        Some(Err(SnapshotError::Unavailable)) => app.notice(
            Level::Warning,
            "Couldn't restore the code: this session keeps no snapshots.",
        ),
        Some(Err(SnapshotError::Failed { message })) => app.notice(
            Level::Error,
            format!(
                "Couldn't restore the code: the backup is missing or the file can't be written. \
                 ({message})"
            ),
        ),
    }
}

/// Shows what [`Command::Redo`] came to.
pub(crate) fn finish_redo(app: &mut App, result: Result<Undone, SnapshotError>) {
    match result {
        Ok(Undone::Nothing) => app.notice(Level::Info, "Nothing to redo: no undo to take back."),
        Ok(Undone::Restored { paths }) => {
            let mut shown = paths.iter().take(LISTED).cloned().collect::<Vec<_>>();
            if paths.len() > LISTED {
                shown.push(format!("and {} more", paths.len() - LISTED));
            }
            let shown = shown.join(", ");
            app.notice(
                Level::Info,
                format!(
                    "Redone: {} file(s) back as they were: {shown}.",
                    paths.len()
                ),
            );
            app.tell_model(format!(
                "The user ran /redo: the files restored by the last /undo or /rewind are back as \
                 they were before it ({shown}). What the tool results said about them is up to \
                 date again."
            ));
        }
        Err(error) => failed(app, FilesRequest::Redo, error),
    }
}

/// `/redo` takes back the last `/undo` or `/rewind` of the files.
struct Redo;

impl SlashCommand for Redo {
    fn name(&self) -> &'static str {
        "redo"
    }

    fn summary(&self) -> &'static str {
        "take back the last /undo or /rewind of the files"
    }

    fn run(&self, app: &mut App, _args: &str) {
        app.ask_files(FilesRequest::Redo);
    }
}

/// Shows what [`Command::Undo`] came to.
pub(crate) fn finish_undo(app: &mut App, result: Result<Undone, SnapshotError>) {
    match result {
        Ok(Undone::Nothing) => app.notice(Level::Info, "Nothing to undo: no turn changed files."),
        Ok(Undone::Restored { paths }) if paths.is_empty() => app.notice(
            Level::Info,
            "The last turn that changed files left them as they were: nothing to restore.",
        ),
        Ok(Undone::Restored { paths }) => {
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
        Err(error) => failed(app, FilesRequest::Undo, error),
    }
}

/// Tells why a [`FilesRequest`] got no answer.
pub(crate) fn failed(app: &mut App, request: FilesRequest, error: SnapshotError) {
    match error {
        SnapshotError::Unavailable => app.notice(
            Level::Warning,
            format!("{} is not available in this session.", request.name()),
        ),
        SnapshotError::Failed { message } => app.notice(
            Level::Error,
            format!("{} failed: {message}", request.name()),
        ),
    }
}

/// Shows the changes [`Command::Diff`] asked for.
pub(crate) fn finish_diff(app: &mut App, scope: DiffScope, result: Result<String, SnapshotError>) {
    let title = match scope {
        DiffScope::Session => "Changes of the session",
        DiffScope::LastTurn => "Changes of the last turn that changed files",
    };
    match result {
        Ok(patch) if patch.trim().is_empty() => {
            app.notice(Level::Info, "No file changed since the snapshot.");
        }
        Ok(patch) => app.show(Pager::new(title, &patch)),
        Err(error) => failed(app, FilesRequest::Diff(scope), error),
    }
}

/// `/diff` shows what the session changed, `/diff turn` what the last turn that changed files did.
struct Diff;

impl SlashCommand for Diff {
    fn name(&self) -> &'static str {
        "diff"
    }

    fn summary(&self) -> &'static str {
        "review the last turn that changed files (/diff session: the whole session)"
    }

    fn run(&self, app: &mut App, args: &str) {
        match args {
            "" | "turn" => {
                let review = app.ask_review(None);
                app.ask(review);
            }
            "session" => app.ask_files(FilesRequest::Diff(DiffScope::Session)),
            _ => app.notice(Level::Error, "Usage: /diff [turn|session]"),
        }
    }
}

/// `/help` lists the commands and the keys.
struct Help;

impl SlashCommand for Help {
    fn name(&self) -> &'static str {
        "help"
    }

    fn summary(&self) -> &'static str {
        "list the commands"
    }

    fn run(&self, app: &mut App, args: &str) {
        let wanted = args.trim_start_matches('/');
        if !wanted.is_empty() {
            let found = COMMANDS
                .iter()
                .find(|c| c.name() == wanted || c.aliases().contains(&wanted));
            match found {
                Some(command) => {
                    let summary = crate::words::commands::summary(
                        app.lang(),
                        command.name(),
                        command.summary(),
                    );
                    let mut text = format!("/{}: {summary}", command.name());
                    for alias in command.aliases() {
                        text.push_str(&format!("\nalias: /{alias}"));
                    }
                    app.notice(Level::Info, text);
                }
                None => app.notice(
                    Level::Error,
                    crate::words::keys::unknown_help(app.lang(), wanted),
                ),
            }
            return;
        }
        let lang = app.lang();
        let (head, keys) = crate::words::keys::help(lang);
        let mut text = String::from(head);
        for command in COMMANDS {
            let summary = crate::words::commands::summary(lang, command.name(), command.summary());
            text.push_str(&format!("\n  /{:<7} {summary}", command.name()));
        }
        text.push('\n');
        text.push_str(keys);
        app.notice(Level::Info, text);
    }
}

/// `/clear [name]` starts a new session, named when a name follows; the old one stays in the
/// journal for `/resume`. Claude Code's aliases `/reset` and `/new` answer too.
struct Clear;

impl SlashCommand for Clear {
    fn name(&self) -> &'static str {
        "clear"
    }

    fn summary(&self) -> &'static str {
        "start a new session, named if a name follows (the old one stays for /resume)"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["reset", "new"]
    }

    fn run(&self, app: &mut App, args: &str) {
        if app.refuses_to_switch("/clear") {
            return;
        }
        app.name_next_session(args);
        app.request(Switch::New);
    }
}

/// `/background` (`/bg`) hands the session to a worker of the daemon and frees the terminal.
struct Background;

impl SlashCommand for Background {
    fn name(&self) -> &'static str {
        "background"
    }

    fn summary(&self) -> &'static str {
        "Send this session to the background and free the terminal"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["bg"]
    }

    fn run(&self, app: &mut App, _args: &str) {
        if std::env::var_os("TMRW_JOB_ID").is_some() {
            app.notice(
                Level::Warning,
                "This session already runs in the background.",
            );
            return;
        }
        app.leave_with(crate::host::Exit::Background);
    }
}

/// `/teleport <host>` (`/tp`) sends the session to the daemon of a host, after the turn.
struct Teleport;

impl SlashCommand for Teleport {
    fn name(&self) -> &'static str {
        "teleport"
    }

    fn summary(&self) -> &'static str {
        "Send this session to another host; the terminal closes"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["tp"]
    }

    fn run(&self, app: &mut App, args: &str) {
        match args.split_whitespace().next() {
            Some(host) => app.leave_for(host),
            None => app.notice(
                Level::Warning,
                "Usage: /teleport <host> (see tmrw remote add)",
            ),
        }
    }
}

/// `/stop` ends a background session; its transcript and worktree are kept.
struct Stop;

impl SlashCommand for Stop {
    fn name(&self) -> &'static str {
        "stop"
    }

    fn summary(&self) -> &'static str {
        "Stop this background session; transcript and worktree are kept"
    }

    fn run(&self, app: &mut App, _args: &str) {
        if std::env::var_os("TMRW_JOB_ID").is_none() {
            app.notice(
                Level::Warning,
                "/stop only applies to a background session: tmrw stop <id> ends one from outside.",
            );
            return;
        }
        app.leave_with(crate::host::Exit::Stop);
    }
}

/// `/model` chooses the model from the ones the provider serves; `/model name` goes straight to it.
struct Model;

impl SlashCommand for Model {
    fn name(&self) -> &'static str {
        "model"
    }

    fn summary(&self) -> &'static str {
        "choose the model for the next turns"
    }

    fn run(&self, app: &mut App, args: &str) {
        if app.refuses_to_switch("/model") {
            return;
        }
        if !args.is_empty() {
            app.request(Switch::Model(args.to_owned()));
            return;
        }
        let Some(host) = app.host() else {
            return;
        };
        let current = app.header().model.clone();
        let mut names = host.models();
        if !names.contains(&current) {
            names.insert(0, current.clone());
        }
        let items = names
            .into_iter()
            .map(|name| {
                let item = Item::new(Choice::Model(name.clone()), name.clone(), "");
                if name == current {
                    item.current()
                } else {
                    item
                }
            })
            .collect();
        let efforts = host
            .models()
            .into_iter()
            .chain(std::iter::once(current.clone()))
            .map(|model| {
                let levels = host.efforts(&model);
                (model, levels)
            })
            .collect();
        let effort = app.header().effort;
        app.pick(Picker::new("Model for the next turns", items).with_efforts(efforts, effort));
    }
}

/// `/effort` chooses how hard the model reasons among the levels the model has; `/effort high`
/// goes straight to one. The change is asked of the core, which keeps the prefix of the request
/// where the model allows it.
struct Effort;

impl SlashCommand for Effort {
    fn name(&self) -> &'static str {
        "effort"
    }

    fn summary(&self) -> &'static str {
        "choose how hard the model reasons (low, medium, high...)"
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(host) = app.host() else {
            app.notice(Level::Warning, "/effort is not available in this session.");
            return;
        };
        let model = app.header().model.clone();
        let levels = host.efforts(&model);
        if levels.is_empty() {
            app.notice(
                Level::Info,
                format!("{model} has no reasoning effort to choose."),
            );
            return;
        }
        let names = levels
            .iter()
            .map(|level| level.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if args.is_empty() {
            let current = app.header().effort;
            let items = levels
                .into_iter()
                .map(|level| {
                    let item = Item::new(Choice::Effort(level), level.as_str(), "");
                    if current == Some(level) {
                        item.current()
                    } else {
                        item
                    }
                })
                .collect();
            app.pick(Picker::new(
                "Effort for the next calls · Enter to remember · s for this session only",
                items,
            ));
            return;
        }
        if args.eq_ignore_ascii_case("auto") {
            app.auto_effort();
            return;
        }
        if let Some(rest) = args
            .split_once(char::is_whitespace)
            .map_or((args == "ultracode").then_some(""), |(word, rest)| {
                (word == "ultracode").then_some(rest.trim())
            })
        {
            let top = levels.last().copied().unwrap_or(Reasoning::Max);
            match rest {
                "" | "on" => {
                    app.set_effort(top);
                    app.notice(
                        Level::Info,
                        format!("Ultracode on · {} effort on every turn", top.as_str()),
                    );
                }
                "off" => {
                    app.auto_effort();
                    app.notice(Level::Info, "Ultracode off");
                }
                _ => app.notice(Level::Error, "Usage: /effort ultracode [on|off]"),
            }
            return;
        }
        match args.parse::<Reasoning>() {
            Ok(level) if levels.contains(&level) => app.choose_effort(level, true),
            Ok(level) => app.notice(
                Level::Error,
                format!("{model} has no {} effort: use {names}.", level.as_str()),
            ),
            Err(_) => app.notice(
                Level::Error,
                format!("Usage: /effort <{}|auto>", names.replace(", ", "|")),
            ),
        }
    }
}

/// `/fast [on|off]`: the fast tier of the provider, with Claude Code's words (decision L12-3).
/// Without a word it toggles.
struct Fast;

impl SlashCommand for Fast {
    fn name(&self) -> &'static str {
        "fast"
    }

    fn summary(&self) -> &'static str {
        "toggle fast mode, faster output from the same model"
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(host) = app.host() else {
            app.notice(Level::Warning, "/fast is not available in this session.");
            return;
        };
        let model = app.header().model.clone();
        let current = app.fast().unwrap_or_else(|| host.fast_at_start());
        let on = match args.to_ascii_lowercase().as_str() {
            "" => !current,
            "on" => true,
            "off" => false,
            _ => {
                app.notice(Level::Error, "Usage: /fast [on|off]");
                return;
            }
        };
        if on && !host.fast_mode(&model) {
            app.notice(Level::Info, format!("{model} doesn't have fast mode"));
            return;
        }
        app.set_fast(on);
        let words = match on {
            true => "Fast mode ON",
            false => "Fast mode OFF",
        };
        match host.remember_fast(on) {
            Ok(true) => app.notice(Level::Info, words),
            Ok(false) => app.notice(
                Level::Info,
                format!("{words} · Fast mode lasts this session only"),
            ),
            Err(error) => app.notice(Level::Warning, format!("{words} · not saved: {error}")),
        }
    }
}

/// `/advisor [<model>|off]`: the model of the advisor tool, written into `advisorModel`.
struct Advisor;

impl SlashCommand for Advisor {
    fn name(&self) -> &'static str {
        "advisor"
    }

    fn summary(&self) -> &'static str {
        "set or unset the advisor model, a second model the main one may ask for advice"
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(host) = app.host() else {
            app.notice(Level::Warning, "/advisor is not available in this session.");
            return;
        };
        match args.trim() {
            "" => match host.advisor_model() {
                Some(model) => app.notice(Level::Info, format!("Advisor: {model}")),
                None => app.notice(Level::Info, "Advisor: not set. Usage: /advisor <model>|off"),
            },
            "off" | "unset" => match host.remember_advisor(None) {
                Ok(()) => app.notice(Level::Info, "Advisor disabled from the next session"),
                Err(error) => app.notice(Level::Error, format!("not saved: {error}")),
            },
            model => match host.remember_advisor(Some(model)) {
                Ok(()) => app.notice(
                    Level::Info,
                    format!("Advisor set to {model} from the next session"),
                ),
                Err(error) => app.notice(Level::Error, format!("not saved: {error}")),
            },
        }
    }
}

/// `/resume` opens one of the sessions of the project; `/resume id` goes straight to it, and any
/// other word opens the list filtered by it (part of a name or of a title). `/continue` answers
/// too, as in Claude Code.
struct Resume;

impl SlashCommand for Resume {
    fn name(&self) -> &'static str {
        "resume"
    }

    fn summary(&self) -> &'static str {
        "reopen a past session of this project (/resume <id or search>)"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["continue"]
    }

    fn run(&self, app: &mut App, args: &str) {
        if app.refuses_to_switch("/resume") {
            return;
        }
        let known = !args.is_empty()
            && app.host().is_some_and(|host| {
                host.sessions()
                    .is_ok_and(|sessions| sessions.iter().any(|session| session.id == args))
            });
        if known {
            app.request(Switch::Resume(args.to_owned()));
            return;
        }
        pick_session(app, args);
    }
}

/// `/branch [name]`: goes on in a branch of the conversation at this point; the original stays
/// in `/resume`.
struct Branch;

impl SlashCommand for Branch {
    fn name(&self) -> &'static str {
        "branch"
    }

    fn summary(&self) -> &'static str {
        "create a branch of the conversation, /branch [--turns N] [name] keeps its first N prompts"
    }

    fn run(&self, app: &mut App, args: &str) {
        if app.refuses_to_switch("/branch") {
            return;
        }
        app.request(Switch::Branch(args.to_owned()));
    }
}

/// `/fork [prompt]`: copies the conversation into a new background session that starts with the
/// prompt, and goes on here.
struct Fork;

impl SlashCommand for Fork {
    fn name(&self) -> &'static str {
        "fork"
    }

    fn summary(&self) -> &'static str {
        "Copy this conversation into a new background session and keep working here"
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(host) = app.host() else {
            app.notice(Level::Warning, "/fork is not available in this session.");
            return;
        };
        match host.fork(app.session_id(), args) {
            Ok(id) => {
                let short = &id[..id.len().min(8)];
                app.notice(
                    Level::Info,
                    format!("Forked into background session {short}: tmrw attach {short}"),
                );
            }
            Err(message) => app.notice(Level::Error, message),
        }
    }
}

/// `/rename [name]`: names the session, as the `/resume` picker and `-r <name>` find it. Without a
/// name, the title the small model gave becomes the name.
struct Rename;

impl SlashCommand for Rename {
    fn name(&self) -> &'static str {
        "rename"
    }

    fn summary(&self) -> &'static str {
        "name this session (/resume and -r <name> find it)"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["name"]
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(host) = app.host() else {
            app.notice(Level::Warning, "/rename is not available in this session.");
            return;
        };
        let id = app.header().session_id.clone();
        let name = match args {
            "" => match host.title(&id) {
                Some(title) => title,
                None => {
                    app.notice(Level::Error, "Usage: /rename <name>");
                    return;
                }
            },
            name => name.to_owned(),
        };
        match host.rename(&id, &name) {
            Ok(()) => {
                app.refresh_session_name();
                app.notice(Level::Info, format!("Session renamed to: {name}"));
            }
            Err(message) => app.notice(Level::Error, format!("/rename failed: {message}")),
        }
    }
}

/// `/archive`: hides this session from the listings and leaves.
struct Archive;

impl SlashCommand for Archive {
    fn name(&self) -> &'static str {
        "archive"
    }

    fn summary(&self) -> &'static str {
        "hide this session from the listings and leave"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let Some(host) = app.host() else {
            app.notice(Level::Warning, "/archive is not available in this session.");
            return;
        };
        let id = app.header().session_id.clone();
        match host.archive(&id) {
            Ok(()) => app.leave(),
            Err(message) => app.notice(Level::Error, format!("/archive failed: {message}")),
        }
    }
}

/// `/ticket repos <ticket> <repository…>`: the repositories of the group a ticket touches, chosen
/// before an agent takes it; without a repository, the choice is forgotten and deduced again.
struct Ticket;

impl SlashCommand for Ticket {
    fn name(&self) -> &'static str {
        "ticket"
    }

    fn summary(&self) -> &'static str {
        "repos <ticket> <repository…>: choose the repositories of the group a ticket touches"
    }

    fn run(&self, app: &mut App, args: &str) {
        let mut words = args.split_whitespace();
        let (Some("repos"), Some(ticket)) = (words.next(), words.next()) else {
            app.notice(Level::Error, "Usage: /ticket repos <ticket> <repository…>");
            return;
        };
        let repos: Vec<String> = words.map(str::to_owned).collect();
        let Some(host) = app.host() else {
            app.notice(Level::Warning, "/ticket is not available in this session.");
            return;
        };
        match host.ticket_repos(ticket, &repos) {
            Ok(kept) if kept.is_empty() => app.notice(
                Level::Info,
                format!("Ticket {ticket}: the repositories will be deduced"),
            ),
            Ok(kept) => app.notice(
                Level::Info,
                format!("Ticket {ticket} touches {}", kept.join(", ")),
            ),
            Err(message) => app.notice(Level::Error, format!("/ticket failed: {message}")),
        }
    }
}

/// `/delete`: erases this session from the journal and leaves.
struct Delete;

impl SlashCommand for Delete {
    fn name(&self) -> &'static str {
        "delete"
    }

    fn summary(&self) -> &'static str {
        "erase this session from the journal and leave"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let Some(host) = app.host() else {
            app.notice(Level::Warning, "/delete is not available in this session.");
            return;
        };
        let id = app.header().session_id.clone();
        match host.delete(&id) {
            Ok(()) => app.leave(),
            Err(message) => app.notice(Level::Error, format!("/delete failed: {message}")),
        }
    }
}

/// `/mcp`: the MCP servers and their state, or `reconnect`, `enable` and `disable`.
struct Mcp;

impl SlashCommand for Mcp {
    fn name(&self) -> &'static str {
        "mcp"
    }

    fn summary(&self) -> &'static str {
        "MCP servers (/mcp reconnect|enable|disable <server>|all)"
    }

    fn run(&self, app: &mut App, args: &str) {
        match app.mcp() {
            Some(mcp) => mcp.command(args.to_owned()),
            None => app.notice(Level::Warning, "/mcp is not available in this session."),
        }
    }
}

/// `/list-agents`, `/peers`: the other live sessions of this machine, as `ListAgents` shows them.
struct ListAgentsCommand;

impl SlashCommand for ListAgentsCommand {
    fn name(&self) -> &'static str {
        "list-agents"
    }

    fn summary(&self) -> &'static str {
        "List the other live sessions on this machine"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["peers"]
    }

    fn run(&self, app: &mut App, _args: &str) {
        let Ok(dirs) = tmrw_config::Dirs::from_env() else {
            app.notice(
                Level::Warning,
                "No runtime folder: no live sessions to list.",
            );
            return;
        };
        let own = app.header().session_id.clone();
        let cards: Vec<_> = tmrw_core::Directory::new(dirs.runtime().join("peers"))
            .list()
            .into_iter()
            .filter(|card| card.session_id().0 != own)
            .collect();
        if cards.is_empty() {
            app.notice(Level::Info, "No other live session on this machine.");
            return;
        }
        let rows: Vec<String> = cards
            .iter()
            .map(|card| {
                let state = match card.state() {
                    tmrw_core::PeerState::Busy => "busy",
                    tmrw_core::PeerState::Idle => "idle",
                };
                format!("{}  {state}  {}", card.name(), card.cwd().display())
            })
            .collect();
        app.notice(Level::Info, rows.join("\n"));
    }
}

/// `/chrome`: the state of the browser server of `--chrome`, or `enable`, `disable`, `reconnect`.
struct Chrome;

impl SlashCommand for Chrome {
    fn name(&self) -> &'static str {
        "chrome"
    }

    fn summary(&self) -> &'static str {
        "Browser integration (/chrome enable|disable|reconnect)"
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(mcp) = app.mcp() else {
            app.notice(Level::Warning, "/chrome is not available in this session.");
            return;
        };
        match args.trim() {
            "" | "status" => mcp.command(String::new()),
            action @ ("enable" | "disable" | "reconnect") => {
                mcp.command(format!("{action} chrome-devtools"))
            }
            _ => app.notice(Level::Error, "Usage: /chrome [enable|disable|reconnect]"),
        }
    }
}

/// `/ide`: the IDEs that have a lock, and whether the session is joined to one.
struct Ide;

impl SlashCommand for Ide {
    fn name(&self) -> &'static str {
        "ide"
    }

    fn summary(&self) -> &'static str {
        "IDEs detected and the connection to them"
    }

    fn run(&self, app: &mut App, args: &str) {
        match app.mcp() {
            Some(mcp) => mcp.command(format!("ide {args}").trim().to_owned()),
            None => app.notice(Level::Warning, "/ide is not available in this session."),
        }
    }
}

/// `/install-github-app`: writes the workflow that answers `@tmrw` in the project.
struct InstallGithubApp;

impl SlashCommand for InstallGithubApp {
    fn name(&self) -> &'static str {
        "install-github-app"
    }

    fn summary(&self) -> &'static str {
        "Write the GitHub Actions workflow that answers @tmrw"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let output = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .args(["github", "install"])
                .output()
        });
        match output {
            Ok(done) if done.status.success() => {
                app.notice(Level::Info, String::from_utf8_lossy(&done.stdout).trim());
            }
            Ok(done) => app.notice(Level::Error, String::from_utf8_lossy(&done.stderr).trim()),
            Err(error) => app.notice(Level::Error, format!("tmrw github install: {error}")),
        }
    }
}

/// `/desktop` (alias `/app`): the session is already in the daemon, the desktop window opens its page.
struct Desktop;

impl SlashCommand for Desktop {
    fn name(&self) -> &'static str {
        "desktop"
    }

    fn summary(&self) -> &'static str {
        "Continue the current session in the desktop app"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["app"]
    }

    fn run(&self, app: &mut App, _args: &str) {
        let opened = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .args(["desktop", "--session", app.session_id()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        });
        match opened {
            Ok(_) => app.notice(Level::Info, "Opening the session in the desktop app."),
            Err(error) => app.notice(Level::Error, format!("/desktop: {error}")),
        }
    }
}

/// `/update` and `/restart` run the CLI of the same binary, `/release-notes` reads the release with `gh`: nothing reaches the
/// network before one of them is typed.
fn run_cli(app: &mut App, command: &str, program: Option<&str>, args: &[&str]) {
    let output = match program {
        Some(program) => std::process::Command::new(program).args(args).output(),
        None => std::env::current_exe()
            .and_then(|exe| std::process::Command::new(exe).args(args).output()),
    };
    match output {
        Ok(done) if done.status.success() => {
            let text = String::from_utf8_lossy(&done.stdout);
            app.notice(Level::Info, text.trim());
        }
        Ok(done) => {
            let text = String::from_utf8_lossy(&done.stderr);
            app.notice(Level::Error, format!("{command}: {}", text.trim()));
        }
        Err(error) => app.notice(Level::Error, format!("{command}: {error}")),
    }
}

struct Update;

impl SlashCommand for Update {
    fn name(&self) -> &'static str {
        "update"
    }

    fn summary(&self) -> &'static str {
        "Install the latest signed release of the channel"
    }

    fn run(&self, app: &mut App, _args: &str) {
        run_cli(app, "/update", None, &["update"]);
    }
}

struct ReleaseNotes;

impl SlashCommand for ReleaseNotes {
    fn name(&self) -> &'static str {
        "release-notes"
    }

    fn summary(&self) -> &'static str {
        "View the notes of the latest release"
    }

    fn run(&self, app: &mut App, _args: &str) {
        run_cli(
            app,
            "/release-notes",
            Some("gh"),
            &[
                "release",
                "view",
                "--repo",
                "tomorrow-dev/tomorrow-code",
                "--json",
                "body",
                "-q",
                ".body",
            ],
        );
    }
}

struct Restart;

impl SlashCommand for Restart {
    fn name(&self) -> &'static str {
        "restart"
    }

    fn summary(&self) -> &'static str {
        "Restart the background service on the current binary"
    }

    fn run(&self, app: &mut App, _args: &str) {
        run_cli(app, "/restart", None, &["daemon", "restart"]);
    }
}

struct Login;

impl SlashCommand for Login {
    fn name(&self) -> &'static str {
        "login"
    }

    fn summary(&self) -> &'static str {
        "log in with your Claude subscription"
    }

    fn run(&self, app: &mut App, _args: &str) {
        app.begin_login();
    }
}

struct Logout;

impl SlashCommand for Logout {
    fn name(&self) -> &'static str {
        "logout"
    }

    fn summary(&self) -> &'static str {
        "forget the login of tmrw"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let Some(login) = app.login() else {
            app.notice(Level::Warning, "/logout is not available in this session.");
            return;
        };
        match login.logout() {
            Ok(done) => app.notice(Level::Info, done),
            Err(message) => app.notice(Level::Error, format!("/logout failed: {message}")),
        }
    }
}

/// Opens the list of the project's other sessions, already filtered by `search`.
pub(crate) fn pick_session(app: &mut App, search: &str) {
    pick_sessions(app, search, false);
}

/// The sessions of the project grouped by state, those finished today one by one when `unfold`.
pub(crate) fn pick_sessions(app: &mut App, search: &str, unfold: bool) {
    let Some(host) = app.host() else {
        return;
    };
    let here = app.header().session_id.clone();
    match host.sessions() {
        Ok(sessions) => {
            let items = crate::palette::Sessions::group(
                app.lang(),
                &here,
                app.waiting(),
                sessions,
                crate::palette::Unfold {
                    open: unfold,
                    palette: false,
                },
            )
            .into_items();
            if items.is_empty() {
                app.notice(Level::Info, "No other session of this project to resume.");
            } else {
                let mut picker = Picker::new("Resume a session", items);
                search.chars().for_each(|ch| picker.type_char(ch));
                app.pick(picker);
            }
        }
        Err(message) => app.notice(Level::Error, format!("/resume failed: {message}")),
    }
}

/// `/cost` says what the session used and what it cost.
struct Cost;

impl SlashCommand for Cost {
    fn name(&self) -> &'static str {
        "cost"
    }

    fn summary(&self) -> &'static str {
        "tokens used and cost of the session"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let (usage, cost) = app.totals();
        let cost = cost.map_or("no price known for this model".to_owned(), |cost| {
            format!("${cost:.4}")
        });
        app.notice(
            Level::Info,
            format!(
                "{} in · {} out · {} read from cache · {cost}",
                usage.input_tokens, usage.output_tokens, usage.cache_read_input_tokens
            ),
        );
    }
}

/// `/stats` sums up the activity of the session (turns, time, tokens, share read from the cache), then
/// the sessions of the last days from the journal.
struct Stats;

impl SlashCommand for Stats {
    fn name(&self) -> &'static str {
        "stats"
    }

    fn summary(&self) -> &'static str {
        "the session (turns, time, tokens, cache hit rate), then the last 30 days from the journal"
    }

    fn run(&self, app: &mut App, args: &str) {
        let (usage, cost) = app.totals();
        let read = usage.cache_read_input_tokens;
        let sent = usage.input_tokens + usage.cache_creation_input_tokens + read;
        let rate = if sent == 0 {
            "n/a".to_owned()
        } else {
            format!("{:.0}%", read as f64 * 100.0 / sent as f64)
        };
        let secs = app.open_for().as_secs();
        let cost = cost.map_or("n/a".to_owned(), |cost| format!("${cost:.4}"));
        app.notice(
            Level::Info,
            format!(
                "{} turns · {}h{:02}m{:02}s open · {} in · {} out · cache hit {rate} · {cost}",
                app.turns_ended(),
                secs / 3600,
                secs / 60 % 60,
                secs % 60,
                usage.input_tokens,
                usage.output_tokens
            ),
        );
        let Some(host) = app.host() else {
            return;
        };
        let days = args.trim().parse().unwrap_or(30);
        match host.stats(days) {
            Ok(text) => app.notice(Level::Info, text),
            Err(message) => app.notice(Level::Error, format!("/stats failed: {message}")),
        }
    }
}

/// `/cockpit` shows what waits for a decision, what runs, what was delivered and what it cost.
struct Cockpit;

impl SlashCommand for Cockpit {
    fn name(&self) -> &'static str {
        "cockpit"
    }

    fn summary(&self) -> &'static str {
        "to decide, in progress, delivered, cost, progress by objective, and the digest since your last visit"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let Some(host) = app.host() else {
            return;
        };
        match host.cockpit() {
            Ok(text) => app.notice(Level::Info, text),
            Err(message) => app.notice(Level::Error, format!("/cockpit failed: {message}")),
        }
    }
}

/// `/insights` writes a report of the recent sessions, read from the journal, and opens it.
struct Insights;

impl SlashCommand for Insights {
    fn name(&self) -> &'static str {
        "insights"
    }

    fn summary(&self) -> &'static str {
        "report of the sessions of the last 30 days: cost, cache, router"
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(host) = app.host() else {
            return;
        };
        let days = args.trim().parse().unwrap_or(30);
        match host.insights(days) {
            Ok(Some(path)) => {
                let shown = path.display();
                match crate::app::open_with_system(&path) {
                    Ok(()) => app.notice(Level::Info, format!("Report opened: {shown}")),
                    Err(_) => app.notice(Level::Info, format!("Report written: {shown}")),
                }
            }
            Ok(None) => app.notice(Level::Info, "No session qualified"),
            Err(message) => app.notice(Level::Error, format!("/insights failed: {message}")),
        }
    }
}

/// `/share` makes a read-only link to the session, `/share revoke` closes its links.
struct Share;

impl SlashCommand for Share {
    fn name(&self) -> &'static str {
        "share"
    }

    fn summary(&self) -> &'static str {
        "read-only link to this session on the private network, `revoke` to close it"
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(host) = app.host() else {
            return;
        };
        match host.share(app.session_id(), args.trim() == "revoke") {
            Ok(message) => app.notice(Level::Info, message),
            Err(message) => app.notice(Level::Error, format!("/share failed: {message}")),
        }
    }
}

/// `/project` creates, adds, clones, lists and archives the projects, as `tmrw project` does.
struct Project;

impl SlashCommand for Project {
    fn name(&self) -> &'static str {
        "project"
    }

    fn summary(&self) -> &'static str {
        "new <name> · add [path] · clone <repo> · list · remove [project]"
    }

    fn run(&self, app: &mut App, args: &str) {
        let Some(host) = app.host() else {
            return;
        };
        // A clone runs in the background, with its line in the pile: the screen stays free.
        if args.split_whitespace().next() == Some("clone") {
            let done = host.project_in_background(args);
            app.start_chore("project", args.trim(), done);
            return;
        }
        match host.project(args) {
            Ok(message) => app.notice(Level::Info, message),
            Err(message) => app.notice(Level::Error, format!("/project: {message}")),
        }
    }
}

/// `/usage` shows each window of the subscription against the pace that would last it.
struct Usage;

impl SlashCommand for Usage {
    fn name(&self) -> &'static str {
        "usage"
    }

    fn summary(&self) -> &'static str {
        "the windows of the subscription and their pace"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let lang = app.lang();
        let budget = app.tree_cost().and_then(|cost| {
            let limit = cost.limit_usd()?;
            let spent = cost.spent_usd();
            let percent = cost
                .percent()
                .map_or_else(String::new, |p| format!(" ({p}%)"));
            Some((
                format!("budget ${spent:.2}/${limit:.2}{percent}"),
                cost.severity(),
            ))
        });
        if app.quota().is_empty() && budget.is_none() {
            app.notice(Level::Info, crate::narration::no_quota(lang));
            return;
        }
        let late = app
            .quota()
            .iter()
            .any(|pace| pace.limit_before_reset().is_some());
        let mut lines = app
            .quota()
            .iter()
            .map(|pace| crate::narration::window(lang, pace))
            .collect::<Vec<_>>();
        let mut level = if late { Level::Warning } else { Level::Info };
        if let Some((line, severity)) = budget {
            lines.push(line);
            if matches!(severity, Severity::Warning | Severity::Critical) {
                level = Level::Warning;
            }
        }
        app.notice(level, lines.join("\n"));
    }
}

/// `/rate-limit-options` lists the windows and what to do when one is spent.
struct RateLimitOptions;

impl SlashCommand for RateLimitOptions {
    fn name(&self) -> &'static str {
        "rate-limit-options"
    }

    fn summary(&self) -> &'static str {
        "what to do when a window of the subscription is spent"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let lang = app.lang();
        let mut lines = app
            .quota()
            .iter()
            .map(|pace| crate::narration::window(lang, pace))
            .collect::<Vec<_>>();
        lines.push(crate::narration::rate_limit_options(lang).to_owned());
        app.notice(Level::Info, lines.join("\n"));
    }
}

/// `/status` says which session this is.
struct Status;

impl SlashCommand for Status {
    fn name(&self) -> &'static str {
        "status"
    }

    fn summary(&self) -> &'static str {
        "model, session, permissions and directory"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let header = app.header();
        let text = format!(
            "Model: {}\nEffort: {}\nSession: {}\nPermissions: {}\nDirectory: {}\nTurn: {}",
            header.model,
            header.effort.map_or("model default", Reasoning::as_str),
            header.session_id,
            header.permission_mode,
            header.cwd,
            if app.is_running() { "running" } else { "idle" }
        );
        app.notice(Level::Info, text);
    }
}

/// `/exit` leaves tmrw.
struct Exit;

impl SlashCommand for Exit {
    fn name(&self) -> &'static str {
        "exit"
    }

    fn summary(&self) -> &'static str {
        "leave tmrw"
    }

    fn run(&self, app: &mut App, _args: &str) {
        app.leave();
    }
}

/// `/config` opens the settings: a list to browse, a value to edit, a scope to save it in.
struct Config;

impl SlashCommand for Config {
    fn name(&self) -> &'static str {
        "config"
    }

    fn summary(&self) -> &'static str {
        "browse and edit the settings (/config key=value saves one)"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["settings"]
    }

    fn run(&self, app: &mut App, args: &str) {
        if args.is_empty() {
            app.open_config();
        } else {
            app.config_line(args);
        }
    }
}

/// `/debug-config` shows the settings files and what each decides.
struct DebugConfig;

impl SlashCommand for DebugConfig {
    fn name(&self) -> &'static str {
        "debug-config"
    }

    fn summary(&self) -> &'static str {
        "the settings files and the values each one decides"
    }

    fn run(&self, app: &mut App, _args: &str) {
        app.debug_config();
    }
}

/// `/experimental` lists the experimental switches and sets one.
struct Experimental;

impl SlashCommand for Experimental {
    fn name(&self) -> &'static str {
        "experimental"
    }

    fn summary(&self) -> &'static str {
        "the experimental switches (/experimental key=on|off sets one)"
    }

    fn run(&self, app: &mut App, args: &str) {
        app.experimental(args);
    }
}

/// `/warnings` lists the warnings and errors of the session.
struct Warnings;

impl SlashCommand for Warnings {
    fn name(&self) -> &'static str {
        "warnings"
    }

    fn summary(&self) -> &'static str {
        "the warnings and errors of this session"
    }

    fn run(&self, app: &mut App, _args: &str) {
        app.warnings();
    }
}

/// `/context` shows how the request divides and what the prompt cache did. The core answers with
/// an event, which the app shows in the pager.
struct Context;

impl SlashCommand for Context {
    fn name(&self) -> &'static str {
        "context"
    }

    fn summary(&self) -> &'static str {
        "how the context divides, the prompt cache rate and the cost it avoided"
    }

    fn run(&self, app: &mut App, args: &str) {
        let all = match args {
            "" => false,
            "all" => true,
            _ => {
                app.notice(Level::Error, "Usage: /context [all]");
                return;
            }
        };
        if app.is_running() {
            app.notice(
                Level::Warning,
                "A turn is running: wait for it, or press Esc, before /context.",
            );
            return;
        }
        app.ask_context(all);
    }
}

/// `/compact [instructions]` summarizes the conversation so far, as Claude Code 2.1.330: what
/// follows the name tells the summary what to keep.
struct Compact;

impl SlashCommand for Compact {
    fn name(&self) -> &'static str {
        "compact"
    }

    fn summary(&self) -> &'static str {
        "Free up context by summarizing the conversation so far"
    }

    fn run(&self, app: &mut App, args: &str) {
        if app.is_running() {
            app.notice(
                Level::Warning,
                "A turn is running: wait for it, or press Esc, before /compact.",
            );
            return;
        }
        if args == "preview" {
            app.ask(Command::CompactPreview);
            return;
        }
        app.compact((!args.is_empty()).then(|| args.to_owned()));
    }
}

/// `/full` goes back from the summary of the last chapter to the whole history, and redoes the
/// turn with it. The same as Ctrl+F.
struct Full;

impl SlashCommand for Full {
    fn name(&self) -> &'static str {
        "full"
    }

    fn summary(&self) -> &'static str {
        "go back from the summary to the full history and redo the turn"
    }

    fn run(&self, app: &mut App, args: &str) {
        if !args.is_empty() {
            app.notice(Level::Error, "Usage: /full");
            return;
        }
        if let Some(command) = app.full_history() {
            app.ask(command);
        }
    }
}

/// `/autocompact` says whether the cost model rewrites the context by itself, and from which size
/// it shrinks it. The ceiling of the window compacts whatever it says.
struct Autocompact;

impl SlashCommand for Autocompact {
    fn name(&self) -> &'static str {
        "autocompact"
    }

    fn summary(&self) -> &'static str {
        "on, off or a size in tokens (150k): when the context is rewritten by itself"
    }

    fn run(&self, app: &mut App, args: &str) {
        match setting(args) {
            Some(setting) => app.ask(Command::Autocompact { setting }),
            None => app.notice(
                Level::Error,
                "Usage: /autocompact on | off | <tokens>, e.g. 150k",
            ),
        }
    }
}

/// `on`, `off`, or a number of tokens, with `k` for thousands.
fn setting(args: &str) -> Option<Setting> {
    match args.to_ascii_lowercase().as_str() {
        "on" => Some(Setting::On),
        "off" => Some(Setting::Off),
        tokens => {
            let (digits, factor) = match tokens.strip_suffix('k') {
                Some(digits) => (digits, 1_000),
                None => (tokens, 1),
            };
            digits
                .parse::<u64>()
                .ok()
                .and_then(|n| n.checked_mul(factor))
                .filter(|tokens| *tokens > 0)
                .map(Setting::Quality)
        }
    }
}

/// `/pin <text>` keeps a fact through the compactions: the summary may lose it, this does not.
struct Pin;

impl SlashCommand for Pin {
    fn name(&self) -> &'static str {
        "pin"
    }

    fn summary(&self) -> &'static str {
        "keep a fact word for word through the compactions"
    }

    fn run(&self, app: &mut App, args: &str) {
        match args.is_empty() {
            true => app.notice(Level::Error, "Usage: /pin <what the model must not forget>"),
            false => app.ask(Command::Pin {
                text: args.to_owned(),
            }),
        }
    }
}

/// `/rollout` shows where the journal of the session is.
struct Rollout;

impl SlashCommand for Rollout {
    fn name(&self) -> &'static str {
        "rollout"
    }

    fn summary(&self) -> &'static str {
        "show the path of the journal that holds this session"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let path = app.host().and_then(|host| host.journal_path());
        let text = match path {
            Some(path) => format!("Session {} is in the journal {path}", app.session_id()),
            None => "This session has no journal file.".to_owned(),
        };
        app.notice(Level::Info, text);
    }
}

/// `/auto-review` puts the last call the judge refused back before the person, with its reason.
struct AutoReview;

impl SlashCommand for AutoReview {
    fn name(&self) -> &'static str {
        "auto-review"
    }

    fn summary(&self) -> &'static str {
        "show the last call the judge refused, to decide it yourself"
    }

    fn run(&self, app: &mut App, _args: &str) {
        let refused = app.conversation().entries().iter().rev().find_map(|entry| {
            let Entry::Tool(call) = entry else {
                return None;
            };
            match call.state() {
                ToolState::Denied(denial) => match denial.by() {
                    Refusal::Judge { reason } => {
                        Some(format!("{}({}): {reason}", call.name(), call.summary()))
                    }
                    _ => None,
                },
                _ => None,
            }
        });
        match refused {
            Some(text) => app.notice(
                Level::Warning,
                format!("The judge refused {text}. Allow it with a rule, or ask the model again."),
            ),
            None => app.notice(Level::Info, "The judge refused no call in this session."),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures::future::BoxFuture;

    use super::*;
    use crate::app::{Action, Header, Hint};
    use crate::host::{Opened, SessionEntry, SessionHost};
    use crate::narration;
    use tmrw_config::Lang;

    /// The core's snapshots: it records what it was asked and answers as told.
    #[derive(Debug, Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
        undo: Mutex<Option<Result<Undone, SnapshotError>>>,
        diff: Mutex<String>,
    }

    impl Fake {
        /// What the core answers to `command`, when it asks of the files.
        fn answer(&self, command: Option<Command>) -> Option<tmrw_core::Event> {
            let session_id = tmrw_core::SessionId("s".into());
            match command? {
                Command::Undo => {
                    self.calls.lock().unwrap().push("undo".into());
                    let undo = self
                        .undo
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap_or(Ok(Undone::Nothing));
                    Some(tmrw_core::Event::Undone { session_id, undo })
                }
                Command::Diff { scope } => {
                    self.calls.lock().unwrap().push(format!("diff {scope:?}"));
                    let patch = Ok(self.diff.lock().unwrap().clone());
                    Some(tmrw_core::Event::Diff {
                        session_id,
                        scope,
                        patch,
                    })
                }
                _ => None,
            }
        }
    }

    fn app(_core: &Arc<Fake>) -> App {
        App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: "/".into(),
            effort: None,
        })
        .with_depth(tmrw_core::Depth::Direct)
    }

    /// The undo of the last turn that changed files, as the interruption dialog asks it.
    fn undo(app: &mut App) -> Option<tmrw_core::Command> {
        app.ask_files(FilesRequest::Undo);
        app.take_asked()
    }

    fn submit(app: &mut App, text: &str) -> Option<tmrw_core::Command> {
        app.apply(Action::Paste(text.into()));
        app.apply(Action::Submit)
    }

    /// Has `fake` answer what `app` asked of the core, as the loop of the screen would.
    fn settle(app: &mut App, fake: &Fake, asked: Option<Command>) {
        if let Some(event) = fake.answer(asked) {
            app.on_event(&event);
        }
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
        *fake.undo.lock().unwrap() = Some(Ok(Undone::Restored {
            paths: vec!["a.rs".into(), "b.rs".into()],
        }));
        let mut app = app(&fake);

        let asked = undo(&mut app);
        assert_eq!(asked, Some(Command::Undo));
        settle(&mut app, &fake, asked);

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
        let Some(tmrw_core::Command::Prompt { text, .. }) = command else {
            panic!("no prompt");
        };
        assert!(text.contains("/undo") && text.ends_with("go on"), "{text}");
        assert!(matches!(
            app.conversation().entries().last(),
            Some(Entry::User(typed)) if typed == "go on"
        ));
        app.on_event(&tmrw_core::Event::Interrupted {
            session_id: tmrw_core::SessionId("s".into()),
            interruption: tmrw_core::Interruption::default(),
        });
        let Some(tmrw_core::Command::Prompt { text, .. }) = submit(&mut app, "again") else {
            panic!("no prompt");
        };
        assert_eq!(text, "again", "the note is told once");
    }

    #[test]
    fn undo_with_nothing_to_restore_says_so() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);

        let asked = undo(&mut app);
        settle(&mut app, &fake, asked);

        assert!(last_notice(&app).contains("Nothing to undo"));
        *fake.undo.lock().unwrap() = Some(Err(SnapshotError::Failed {
            message: "git is missing".into(),
        }));
        let asked = undo(&mut app);
        settle(&mut app, &fake, asked);
        assert!(last_notice(&app).contains("/undo failed: git is missing"));
        *fake.undo.lock().unwrap() = Some(Err(SnapshotError::Unavailable));
        let asked = undo(&mut app);
        settle(&mut app, &fake, asked);
        assert_eq!(last_notice(&app), "/undo is not available in this session.");
    }

    #[test]
    fn one_job_at_a_time_and_no_prompt_while_it_runs() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);
        let asked = undo(&mut app);
        assert_eq!(asked, Some(Command::Undo));

        assert_eq!(submit(&mut app, "/diff session"), None);
        assert!(last_notice(&app).contains("/undo is still running"));
        assert_eq!(undo(&mut app), None);
        assert_eq!(submit(&mut app, "go on"), None);
        assert_eq!(app.hint(), Some(Hint::FilesBusy));
        assert_eq!(app.composer().text(), "go on", "the prompt is kept");

        settle(&mut app, &fake, asked);

        assert!(last_notice(&app).contains("Nothing to undo"));
        assert!(matches!(
            app.apply(Action::Submit),
            Some(tmrw_core::Command::Prompt { .. })
        ));
    }

    #[test]
    fn a_project_clone_runs_in_the_background_with_its_line_in_the_pile() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake).with_host(Arc::new(FakeHost::default()));
        let (sender, done) = std::sync::mpsc::channel();
        app.start_chore("project", "clone dev/app", done);
        assert!(app.has_chores());
        assert_eq!(
            app.tasks().running().count(),
            1,
            "the screen is free meanwhile"
        );
        sender
            .send(Ok("added github.com/dev/app".to_owned()))
            .unwrap();
        app.tick();
        assert!(!app.has_chores());
        assert_eq!(app.tasks().running().count(), 0);
        assert!(last_notice(&app).contains("added github.com/dev/app"));

        submit(&mut app, "/project clone dev/other");
        assert_eq!(app.tasks().all().len(), 2);
        assert!(
            last_notice(&app).contains("not available"),
            "{}",
            last_notice(&app)
        );
    }

    #[test]
    fn a_switch_waits_for_the_job() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake).with_host(Arc::new(FakeHost::default()));
        undo(&mut app);

        submit(&mut app, "/clear");

        assert!(last_notice(&app).contains("/undo is still running"));
        assert_eq!(app.take_switch(), None);
    }

    #[test]
    fn undo_waits_for_the_turn_to_end() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);
        submit(&mut app, "work");

        assert_eq!(submit(&mut app, "/undo"), None, "no rewind asked");
        assert!(last_notice(&app).contains("A turn is running"));
        assert!(app.picker().is_none());
    }

    #[test]
    fn diff_opens_the_pager_on_the_scope_and_a_key_closes_it() {
        let fake = Arc::new(Fake::default());
        *fake.diff.lock().unwrap() = "--- a\n+++ b\n+new".into();
        let mut app = app(&fake);

        let asked = submit(&mut app, "/diff session");
        settle(&mut app, &fake, asked);

        assert_eq!(*fake.calls.lock().unwrap(), ["diff Session"]);
        assert!(app.pager().is_some());
        app.apply(Action::Insert('x'));
        assert!(app.pager().is_some(), "typing does not close it nor type");
        assert!(app.composer().is_empty());
        app.apply(Action::Interrupt);
        assert!(app.pager().is_none());

        let asked = submit(&mut app, "/diff session");
        settle(&mut app, &fake, asked);
        assert_eq!(fake.calls.lock().unwrap()[1], "diff Session");
        app.apply(Action::Insert('q'));
        assert!(app.pager().is_none());
    }

    #[test]
    fn an_empty_diff_is_a_notice_and_a_bad_argument_a_usage() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);

        let asked = submit(&mut app, "/diff session");
        settle(&mut app, &fake, asked);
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
        assert!(
            notice.contains("Unknown command /nope")
                && notice.contains("/help")
                && notice.contains("/context")
                && notice.contains("/autocompact, /pin")
                && notice.contains("/diff"),
            "{notice}"
        );
        assert_eq!(app.composer().text(), "/nope now");
        assert!(!app.is_running());
    }

    #[test]
    fn autocompact_and_pin_go_to_the_core_and_say_what_they_expect_when_misused() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);

        for (line, setting) in [
            ("/autocompact on", Setting::On),
            ("/autocompact OFF", Setting::Off),
            ("/autocompact 150k", Setting::Quality(150_000)),
            ("/autocompact 90000", Setting::Quality(90_000)),
        ] {
            assert_eq!(
                submit(&mut app, line),
                Some(Command::Autocompact { setting }),
                "{line}"
            );
        }
        assert_eq!(
            submit(&mut app, "/pin  the API stays v2 "),
            Some(Command::Pin {
                text: "the API stays v2".into()
            })
        );

        for line in [
            "/autocompact",
            "/autocompact maybe",
            "/autocompact 0",
            "/pin",
        ] {
            assert_eq!(submit(&mut app, line), None, "{line}");
        }
        assert!(!app.is_running());
    }

    #[test]
    fn full_asks_the_core_for_the_whole_history_and_waits_for_the_turn() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);

        assert_eq!(submit(&mut app, "/full"), Some(Command::Full));
        assert!(app.is_running(), "the turn is redone, Esc must reach it");

        let mut other = self::app(&fake);
        assert_eq!(other.apply(Action::FullHistory), Some(Command::Full));
        assert!(other.is_running());
    }

    #[test]
    fn context_asks_the_core_and_shows_its_report_in_the_pager() {
        use tmrw_core::{
            BoundedOutputs, CacheSummary, ContextParts, ContextReport, Event, SessionId,
        };
        use tmrw_provider::{CacheTurn, MissCause};

        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);

        assert_eq!(
            submit(&mut app, "/context"),
            Some(Command::Context),
            "the command goes to the core, not to the model"
        );
        assert!(app.composer().is_empty());
        assert!(!app.is_running());
        assert!(app.pager().is_none());

        app.on_event(&Event::Context {
            session_id: SessionId("s".into()),
            report: ContextReport {
                window: 200_000,
                measured: Some(10_000),
                parts: ContextParts {
                    system: 1_200,
                    tools: 3_400,
                    history: 800,
                    tool_outputs: 4_600,
                    ..ContextParts::default()
                },
                cache: CacheSummary {
                    turns: 2,
                    misses: vec![(MissCause::FirstTurn, 1)],
                    read: 9_000,
                    written: 1_000,
                    input: 100,
                    last: Some(CacheTurn {
                        read: 9_000,
                        written: 0,
                        written_1h: 0,
                        input: 100,
                        miss: None,
                        idle_secs: None,
                        reprocessed: 0,
                    }),
                    saved_usd: Some(0.0213),
                    reprocessed: 0,
                    relays_lost: Default::default(),
                },
                bounded: BoundedOutputs {
                    count: 2,
                    saved_tokens: 7_000,
                },
                ..ContextReport::default()
            },
        });

        let pager = app.pager_mut().expect("the report is shown");
        assert_eq!(pager.title(), "Context");
        let text = pager.fit(100).join("\n");
        for expected in [
            "System prompt",
            "Tool outputs",
            "4 600",
            "Bounded tool outputs: 2 cut, about 7 000 tokens",
            "89 % of the input tokens",
            "Cost avoided: $0.0213",
            "first_turn x1",
        ] {
            assert!(text.contains(expected), "{expected} is missing:\n{text}");
        }
    }

    #[test]
    fn context_waits_for_the_turn_to_end() {
        let fake = Arc::new(Fake::default());
        let mut app = app(&fake);
        submit(&mut app, "work");

        assert_eq!(submit(&mut app, "/context"), None);

        assert!(last_notice(&app).contains("A turn is running"));
    }

    #[test]
    fn without_a_host_the_commands_say_they_are_unavailable() {
        let mut app = App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: "/".into(),
            effort: None,
        });

        submit(&mut app, "/config");
        assert!(last_notice(&app).contains("not available"));
    }

    #[test]
    fn config_opens_the_settings_over_the_conversation_and_escape_closes_them() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let store = tmrw_config::SettingsStore::open(
            tmrw_config::Schema::builtin(),
            project.path(),
            user.path(),
        );
        let mut app =
            app(&Arc::new(Fake::default())).with_settings(Arc::new(store), tmrw_config::Lang::En);

        assert_eq!(submit(&mut app, "/config"), None);

        assert!(app.config_panel().is_some());
        assert!(app.composer().is_empty());
        // Typing goes to the panel, not to the input.
        app.apply(Action::Insert('x'));
        assert!(app.composer().is_empty());
        app.apply(Action::Interrupt);
        assert!(app.config_panel().is_none());

        // A word after `/config` is a key, and this one is not a setting.
        submit(&mut app, "/config now");
        assert!(
            last_notice(&app).contains("/config: `now` is not a setting"),
            "{}",
            last_notice(&app)
        );
        assert!(app.config_panel().is_none());
    }

    /// A host that lists what it was given and opens nothing: the screen only asks.
    #[derive(Debug, Default)]
    struct FakeHost {
        models: Vec<String>,
        sessions: Vec<SessionEntry>,
        efforts: Vec<Reasoning>,
        asked: std::sync::Mutex<Option<String>>,
    }

    impl SessionHost for FakeHost {
        fn take_confirmation(&self) -> Option<String> {
            self.asked.lock().unwrap().take()
        }

        fn models(&self) -> Vec<String> {
            self.models.clone()
        }

        fn efforts(&self, _model: &str) -> Vec<Reasoning> {
            self.efforts.clone()
        }

        fn sessions(&self) -> Result<Vec<SessionEntry>, String> {
            Ok(self.sessions.clone())
        }

        fn open(&self, _switch: Switch) -> BoxFuture<'static, Result<Opened, String>> {
            Box::pin(async { Err("not in this test".to_owned()) })
        }
    }

    fn hosted(models: &[&str], sessions: &[(&str, &str)]) -> App {
        hosted_with(models, sessions, &[Reasoning::Low, Reasoning::Medium])
    }

    fn hosted_with(models: &[&str], sessions: &[(&str, &str)], efforts: &[Reasoning]) -> App {
        let host = FakeHost {
            asked: std::sync::Mutex::new(None),
            efforts: efforts.to_vec(),
            models: models.iter().map(|name| (*name).to_owned()).collect(),
            sessions: sessions
                .iter()
                .map(|(id, title)| SessionEntry {
                    id: (*id).to_owned(),
                    title: (*title).to_owned(),
                    last_active_ms: narration::now_ms() - 2 * 3_600_000,
                    pr: None,
                })
                .collect(),
        };
        App::new(Header {
            model: "m".into(),
            session_id: "current".into(),
            permission_mode: "default".into(),
            cwd: "/".into(),
            effort: None,
        })
        .with_host(Arc::new(host))
    }

    #[test]
    fn help_lists_every_command_and_the_mention() {
        let mut app = hosted(&[], &[]);

        assert_eq!(submit(&mut app, "/help"), None);

        let help = last_notice(&app);
        for command in COMMANDS {
            assert!(help.contains(&format!("/{}", command.name())), "{help}");
            assert!(help.contains(command.summary()), "{help}");
        }
        assert!(help.contains('@'));
        assert!(app.composer().is_empty());
    }

    #[test]
    fn clear_asks_the_host_for_a_new_session_and_never_reaches_the_model() {
        let mut app = hosted(&[], &[]);

        assert_eq!(submit(&mut app, "/clear"), None);

        assert_eq!(app.take_switch(), Some(Switch::New));
        assert_eq!(app.take_switch(), None, "asked once");
        assert!(!app.is_running());
        assert!(app.composer().is_empty());
    }

    #[test]
    fn a_switch_waits_for_the_turn_and_needs_a_host() {
        let mut app = hosted(&["a"], &[]);
        submit(&mut app, "work");

        for command in ["/clear", "/model", "/model a", "/resume", "/resume x"] {
            submit(&mut app, command);
            assert!(last_notice(&app).contains("A turn is running"), "{command}");
        }
        assert_eq!(app.take_switch(), None);
        assert!(app.picker().is_none());

        let fake = Arc::new(Fake::default());
        let mut alone = self::app(&fake);
        submit(&mut alone, "/clear");
        assert!(last_notice(&alone).contains("not available"));
        assert_eq!(alone.take_switch(), None);
    }

    #[test]
    fn model_opens_the_selector_on_the_current_model_and_choosing_asks_for_it() {
        let mut app = hosted(&["opus", "m", "haiku"], &[]);

        submit(&mut app, "/model");

        let picker = app.picker().expect("the selector is open");
        assert_eq!(picker.len(), 3);
        assert_eq!(
            picker.chosen(),
            Some(&Choice::Model("m".into())),
            "on the current one"
        );
        app.apply(Action::Down);
        assert_eq!(app.take_switch(), None, "nothing is asked before Enter");
        assert_eq!(app.apply(Action::Submit), None);

        assert!(app.picker().is_none());
        assert_eq!(app.take_switch(), Some(Switch::Picked("haiku".into())));
    }

    #[test]
    fn a_switch_a_hook_asks_to_confirm_is_confirmed_in_a_picker() {
        let host = Arc::new(FakeHost {
            asked: std::sync::Mutex::new(Some("opus".into())),
            ..FakeHost::default()
        });
        let mut app = App::new(Header {
            model: "m".into(),
            session_id: "current".into(),
            permission_mode: "default".into(),
            cwd: "/".into(),
            effort: None,
        })
        .with_host(host);
        app.switch_failed("Model switch to opus was blocked by a PreModelSwitch hook: costly");
        let picker = app.picker().expect("a confirmation");
        assert_eq!(picker.chosen(), Some(&Choice::ConfirmSwitch("opus".into())));
        assert_eq!(app.apply(Action::Submit), None);
        assert_eq!(app.take_switch(), Some(Switch::Confirmed("opus".into())));
        // A plain refusal is only told.
        app.switch_failed("Model switch to opus was blocked by a PreModelSwitch hook: no");
        assert!(app.picker().is_none());
    }

    #[test]
    fn the_model_selector_filters_while_typing_and_escape_leaves_it() {
        let mut app = hosted(&["opus", "m", "haiku"], &[]);
        submit(&mut app, "/model");

        app.apply(Action::Insert('o'));
        app.apply(Action::Insert('p'));
        assert_eq!(app.picker().unwrap().len(), 1);
        assert!(app.composer().is_empty(), "the keys go to the selector");
        app.apply(Action::Interrupt);

        assert!(app.picker().is_none());
        assert_eq!(app.take_switch(), None);
        submit(&mut app, "/model");
        app.apply(Action::Insert('z'));
        assert_eq!(app.apply(Action::Submit), None);
        assert!(app.picker().is_none(), "Enter on an empty list leaves it");
        assert_eq!(app.take_switch(), None);
    }

    #[test]
    fn a_model_given_to_the_command_is_asked_for_at_once() {
        let mut app = hosted(&[], &[]);

        submit(&mut app, "/model claude-opus-4-5");

        assert_eq!(
            app.take_switch(),
            Some(Switch::Model("claude-opus-4-5".into()))
        );
        assert!(app.picker().is_none());
    }

    #[test]
    fn the_model_in_use_is_in_the_list_even_when_the_host_does_not_name_it() {
        let mut app = hosted(&["opus"], &[]);

        submit(&mut app, "/model");

        let picker = app.picker().unwrap();
        assert_eq!(picker.len(), 2);
        assert_eq!(picker.chosen(), Some(&Choice::Model("m".into())));
    }

    #[test]
    fn resume_lists_the_other_sessions_with_their_age_and_choosing_asks_for_one() {
        let mut app = hosted(
            &[],
            &[("current", "this one"), ("abc12345678", "fix the build")],
        );

        submit(&mut app, "/resume");

        let picker = app.picker().expect("the selector is open");
        assert_eq!(picker.len(), 1, "the session in use is not offered");
        assert_eq!(
            picker.chosen(),
            Some(&Choice::Session("abc12345678".into()))
        );
        app.apply(Action::Submit);
        assert_eq!(
            app.take_switch(),
            Some(Switch::Resume("abc12345678".into()))
        );
    }

    #[test]
    fn the_session_picker_opens_filtered_by_the_search() {
        let app = hosted(
            &[],
            &[
                ("abc12345678", "fix the build"),
                ("def12345678", "write docs"),
            ],
        )
        .with_session_picker("docs");

        let picker = app.picker().expect("the selector is open");
        assert_eq!(picker.filter(), "docs");
        assert_eq!(picker.len(), 1);
        assert_eq!(
            picker.chosen(),
            Some(&Choice::Session("def12345678".into()))
        );
    }

    /// Notes the codes it is given and the logouts it is asked for.
    #[derive(Default)]
    struct FakeLogin {
        codes: Mutex<Vec<String>>,
        logouts: Mutex<usize>,
    }

    impl crate::Login for FakeLogin {
        fn begin(&self) -> Result<String, String> {
            Ok("https://claude.ai/oauth/authorize?x".into())
        }

        fn finish(&self, code: String) {
            self.codes.lock().unwrap().push(code);
        }

        fn logout(&self) -> Result<String, String> {
            *self.logouts.lock().unwrap() += 1;
            Ok("Logged out.".into())
        }
    }

    #[test]
    fn login_shows_the_url_and_the_next_line_is_the_code_not_a_prompt() {
        let login = Arc::new(FakeLogin::default());
        let mut app = hosted(&[], &[]).with_login(login.clone());

        assert_eq!(submit(&mut app, "/login"), None);
        assert!(last_notice(&app).contains("https://claude.ai/oauth/authorize?x"));
        assert_eq!(submit(&mut app, " code#state "), None);

        assert_eq!(*login.codes.lock().unwrap(), ["code#state"]);
        assert!(!app.is_running());
        assert!(
            !app.conversation()
                .entries()
                .iter()
                .any(|entry| format!("{entry:?}").contains("User")),
            "the code is not said to the model"
        );
        // Once the code is given, a line is a prompt again.
        assert!(submit(&mut app, "hello").is_some());
    }

    #[test]
    fn a_command_gives_the_login_up_and_logout_asks_the_host() {
        let login = Arc::new(FakeLogin::default());
        let mut app = hosted(&[], &[]).with_login(login.clone());

        submit(&mut app, "/login");
        submit(&mut app, "/logout");

        assert!(login.codes.lock().unwrap().is_empty());
        assert_eq!(*login.logouts.lock().unwrap(), 1);
        assert_eq!(last_notice(&app), "Logged out.");
        assert!(submit(&mut app, "hello").is_some());

        let mut alone = hosted(&[], &[]);
        submit(&mut alone, "/login");
        assert!(last_notice(&alone).contains("not available"));
    }

    #[test]
    fn resume_without_another_session_says_so() {
        let mut app = hosted(&[], &[("current", "this one")]);

        submit(&mut app, "/resume");

        assert!(app.picker().is_none());
        assert!(last_notice(&app).contains("No other session"));
        submit(&mut app, "/resume 0123");
        assert_eq!(
            app.take_switch(),
            None,
            "no session is 0123: the list opens filtered"
        );
        submit(&mut app, "/continue current");
        assert_eq!(app.take_switch(), Some(Switch::Resume("current".into())));
    }

    #[test]
    fn a_session_is_listed_with_its_title_and_how_long_ago_it_moved() {
        let entry = SessionEntry {
            id: "abcdef0123456789".into(),
            title: "fix the build".into(),
            last_active_ms: 0,
            pr: None,
        };

        let items = crate::palette::Sessions::group(
            Lang::En,
            "",
            &[],
            vec![entry],
            crate::palette::Unfold::default(),
        )
        .into_items();

        assert_eq!(items[0].label, "fix the build");
        assert!(
            items[0].detail.starts_with("done · "),
            "{}",
            items[0].detail
        );
        assert!(
            items[0].detail.ends_with(" · abcdef01"),
            "{}",
            items[0].detail
        );
        assert_eq!(narration::age(Lang::En, 10_000, 0), "just now");
        assert_eq!(narration::age(Lang::En, 5 * 60_000, 0), "5 min ago");
        assert_eq!(narration::age(Lang::En, 2 * 86_400_000, 0), "2 d ago");
        assert_eq!(
            narration::age(Lang::En, 0, 5_000),
            "just now",
            "a clock that went back"
        );
    }

    #[test]
    fn effort_lists_the_levels_of_the_model_and_choosing_one_asks_the_core() {
        let mut app = hosted(&[], &[]);
        submit(&mut app, "/effort medium");
        submit(&mut app, "/status");
        assert!(last_notice(&app).contains("Effort: medium"));

        assert_eq!(submit(&mut app, "/effort"), None);

        let picker = app.picker().expect("the selector is open");
        assert_eq!(picker.len(), 2, "what the model has, nothing above");
        assert_eq!(
            picker.chosen(),
            Some(&Choice::Effort(Reasoning::Medium)),
            "on the current one"
        );
        app.apply(Action::Up);
        let asked = app.apply(Action::Submit);

        assert_eq!(
            asked,
            Some(Command::Effort {
                effort: Reasoning::Low
            })
        );
        assert!(app.picker().is_none());
        assert_eq!(app.header().effort, Some(Reasoning::Low));
    }

    #[test]
    fn an_effort_given_to_the_command_is_asked_at_once_when_the_model_has_it() {
        let mut app = hosted(&[], &[]);

        assert_eq!(
            submit(&mut app, "/effort medium"),
            Some(Command::Effort {
                effort: Reasoning::Medium
            })
        );
        assert_eq!(app.header().effort, Some(Reasoning::Medium));

        assert_eq!(submit(&mut app, "/effort max"), None);
        assert!(last_notice(&app).contains("no max effort: use low, medium"));
        assert_eq!(submit(&mut app, "/effort loud"), None);
        assert!(last_notice(&app).contains("Usage: /effort <low|medium|auto>"));
        assert_eq!(app.header().effort, Some(Reasoning::Medium), "unchanged");
    }

    #[test]
    fn effort_says_when_the_model_or_the_host_has_none() {
        let mut none = hosted_with(&[], &[], &[]);
        assert_eq!(submit(&mut none, "/effort"), None);
        assert!(last_notice(&none).contains("m has no reasoning effort"));
        assert!(none.picker().is_none());

        let fake = Arc::new(Fake::default());
        let mut alone = app(&fake);
        submit(&mut alone, "/effort high");
        assert!(last_notice(&alone).contains("not available"));
    }

    #[test]
    fn exit_quits_and_status_and_cost_report() {
        let mut app = hosted(&[], &[]);

        submit(&mut app, "/status");
        let status = last_notice(&app);
        assert!(
            status.contains("Model: m")
                && status.contains("Session: current")
                && status.contains("idle"),
            "{status}"
        );
        submit(&mut app, "/cost");
        assert!(last_notice(&app).contains("0 in · 0 out"));

        assert!(!app.should_quit());
        submit(&mut app, "/exit");
        assert!(app.should_quit());
    }

    #[derive(Default)]
    struct FakeMcp(Mutex<Vec<String>>);

    impl crate::mcp::McpServers for FakeMcp {
        fn command(&self, args: String) {
            self.0.lock().unwrap().push(args);
        }

        fn read_resource(
            &self,
            _server: String,
            _uri: String,
        ) -> futures::future::BoxFuture<'static, Option<Result<String, String>>> {
            Box::pin(async { None })
        }
    }

    #[test]
    fn mcp_hands_its_arguments_to_the_host_or_says_it_is_not_there() {
        let fake = Arc::new(Fake::default());
        let mut bare = app(&fake);
        assert_eq!(submit(&mut bare, "/mcp"), None);
        assert!(
            bare.conversation()
                .entries()
                .iter()
                .any(|entry| format!("{entry:?}").contains("/mcp is not available")),
        );

        let mcp = Arc::new(FakeMcp::default());
        let mut app = app(&fake).with_mcp(mcp.clone());
        assert_eq!(submit(&mut app, "/mcp"), None);
        assert_eq!(submit(&mut app, "/mcp reconnect docs"), None);
        assert_eq!(*mcp.0.lock().unwrap(), ["", "reconnect docs"]);
    }
}

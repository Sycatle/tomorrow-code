//! The loop that joins the terminal, the app and the core: keys in, commands out, events drawn.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use crossterm::event::{Event as Input, EventStream};
use crossterm::queue;
use crossterm::style::{Attribute, ContentStyle, PrintStyledContent};
use futures::{Stream, StreamExt};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::backend::IntoCrossterm;
use ratatui::style::Modifier;
use ratatui::text::Line;
use tmrw_core::{Command, Event};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{self, Receiver, Sender, UnboundedReceiver, UnboundedSender};
use tokio::task::{AbortHandle, JoinHandle};

use crate::app::{App, Update};
use crate::conversation::Level;
use crate::editor::{Editor, Place};
use crate::host::{Opened, SessionHost, Switch};
use crate::mentions;
use crate::shell::{Shell, ShellOutput};
use crate::skills::{Expanded, SlashCommands};
use crate::statusline::{StatusCommand, Styled};
use crate::terminal::{self, TerminalGuard};
use crate::workspace::{Job, JobOutcome, Workspace};
use crate::{controller, view};

/// How often the spinner and the clock of a running turn move.
const TICK: Duration = Duration::from_millis(100);

/// Runs `app` on the terminal until the user quits, or until the process is asked to end (SIGTERM,
/// SIGHUP). `initial` is sent as the first prompt. `updates` is what the host learns after it
/// handed the screen over: the servers that connect, a warning that came late.
///
/// The terminal is restored when this returns, on error too.
///
/// # Errors
/// The terminal cannot be set up, drawn on or read.
pub async fn run(
    mut app: App,
    commands: Sender<Command>,
    mut events: Receiver<Event>,
    mut updates: UnboundedReceiver<Update>,
    initial: Option<String>,
) -> io::Result<()> {
    let mut guard = TerminalGuard::enter()?;
    let result = terminal::owned(drive(
        &mut app,
        guard.terminal(),
        TerminalKeys(Some(EventStream::new())),
        &commands,
        &mut events,
        &mut updates,
        initial,
    ))
    .await;
    guard.restore();
    let farewell = view::farewell(&app);
    if !farewell.is_empty() {
        // A terminal that takes no more output leaves the outcome of the session as it was.
        let _ = print_lines(&mut io::stdout(), &farewell);
    }
    result
}

/// Prints `lines` on the terminal given back, one after the other, in their colours and bold:
/// the only styles the recap uses.
fn print_lines(out: &mut impl Write, lines: &[Line<'_>]) -> io::Result<()> {
    for line in lines {
        for span in &line.spans {
            let mut style = ContentStyle::new();
            style.foreground_color = span.style.fg.map(IntoCrossterm::into_crossterm);
            if span.style.add_modifier.contains(Modifier::BOLD) {
                style.attributes.set(Attribute::Bold);
            }
            queue!(out, PrintStyledContent(style.apply(span.content.as_ref())))?;
        }
        writeln!(out)?;
    }
    out.flush()
}

async fn drive<W: Write>(
    app: &mut App,
    terminal: &mut Terminal<CrosstermBackend<W>>,
    mut input: impl Keys,
    commands: &Sender<Command>,
    events: &mut Receiver<Event>,
    updates: &mut UnboundedReceiver<Update>,
    initial: Option<String>,
) -> io::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut ticks = tokio::time::interval(TICK);
    let mut agent_open = true;
    let mut host_open = true;
    let (done, mut finished) = mpsc::unbounded_channel();
    // The task of the `!` command that runs, to drop when the user interrupts it.
    let mut shell_task: Option<AbortHandle> = None;
    let (opened, mut arrivals) = mpsc::unbounded_channel::<(Switch, Result<Opened, String>)>();
    let mut outbox = Outbox::to(commands.clone());
    // While a session is being opened, what the user sends waits for the one that comes.
    let mut opening = false;
    let mut held = Vec::new();
    if let Some(command) = initial.and_then(|text| app.send(text)) {
        outbox.push(command);
    }
    if let Some(job) = app.take_mentions() {
        start_mentions(job, done.clone());
    }
    if let Some((text, commands, session)) = app.take_expansion() {
        start_expansion(&text, commands.as_ref(), &session, done.clone());
    }
    loop {
        terminal.draw(|frame| view::render(app, frame))?;
        app.links()
            .write(terminal.backend_mut(), &app.header().cwd)?;
        if app.should_quit() {
            return Ok(());
        }
        let mut commands = Vec::new();
        tokio::select! {
            key = input.next() => match key {
                Some(Ok(event)) => commands = controller::handle(app, &event),
                Some(Err(error)) => return Err(error),
                None => return Ok(()),
            },
            event = events.recv(), if agent_open => match event {
                Some(event) => {
                    app.on_event(&event);
                    // What is already waiting is drawn with it: one frame for a burst of deltas.
                    while let Ok(event) = events.try_recv() {
                        app.on_event(&event);
                    }
                }
                None => {
                    agent_open = false;
                    app.agent_stopped();
                }
            },
            update = updates.recv(), if host_open => match update {
                Some(update) => app.update(update),
                None => host_open = false,
            },
            Some(finish) = finished.recv() => match finish {
                Finished::Job(outcome) => app.finish(outcome),
                Finished::Shell(output) => {
                    shell_task = None;
                    app.finish_shell(output);
                }
                Finished::Status(text) => app.finish_status(text),
                Finished::Mentions(text) => commands.extend(app.finish_mentions(text)),
                Finished::Expanded(expanded) => commands.extend(app.finish_expansion(expanded)),
            },
            Some((switch, result)) = arrivals.recv() => {
                opening = false;
                match result {
                    Ok(next) => {
                        // The session that ran ends when its sender is dropped.
                        outbox.abandon();
                        outbox = Outbox::to(next.commands);
                        *events = next.events;
                        agent_open = true;
                        app.enter(&switch, next.header, &next.past);
                    }
                    Err(message) => app.switch_failed(&message),
                }
                for command in held.drain(..) {
                    outbox.push(command);
                }
            }
            _ = &mut outbox.task, if agent_open => {
                agent_open = false;
                app.agent_stopped();
            }
            panics = terminal::background_panics() => {
                for panic in panics {
                    app.notice(Level::Error, panic);
                }
            }
            _ = terminate.recv() => return Ok(()),
            _ = hangup.recv() => return Ok(()),
            _ = ticks.tick(), if app.is_running() => app.tick(),
        }
        for command in commands {
            if !agent_open {
                break;
            }
            if opening {
                held.push(command);
            } else {
                outbox.push(command);
            }
        }
        if let Some((job, workspace)) = app.take_job() {
            start(job, workspace, done.clone());
        }
        if let Some(job) = app.take_mentions() {
            start_mentions(job, done.clone());
        }
        if let Some((text, commands, session)) = app.take_expansion() {
            start_expansion(&text, commands.as_ref(), &session, done.clone());
        }
        if app.take_shell_abort()
            && let Some(task) = shell_task.take()
        {
            task.abort();
        }
        if let Some((command, shell)) = app.take_shell() {
            shell_task = Some(start_shell(&command, shell.as_ref(), done.clone()));
        }
        if let Some((command, payload)) = app.take_status_request() {
            start_status(command, payload, done.clone());
        }
        if let Some(text) = app.take_clipboard() {
            copy(terminal.backend_mut(), &text)?;
        }
        if let Some(place) = app.take_editor() {
            let cwd = PathBuf::from(&app.header().cwd);
            let opened = edit(place, cwd, &mut input).await;
            terminal.clear()?;
            app.edited(opened?);
        }
        if !opening
            && let Some(switch) = app.take_switch()
            && let Some(host) = app.host()
        {
            opening = true;
            open(switch, host.as_ref(), opened.clone());
        }
    }
}

/// Where the keys come from. While a program of the user's has the terminal, nothing may read it.
trait Keys: Stream<Item = io::Result<Input>> + Unpin {
    /// Stops reading the terminal, until [`Keys::resume`].
    fn pause(&mut self);
    fn resume(&mut self);
}

/// The keys of the terminal, which a thread of crossterm reads while the stream lives: it ends
/// with the stream.
struct TerminalKeys(Option<EventStream>);

impl Stream for TerminalKeys {
    type Item = io::Result<Input>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match &mut self.0 {
            Some(stream) => stream.poll_next_unpin(cx),
            None => std::task::Poll::Pending,
        }
    }
}

impl Keys for TerminalKeys {
    fn pause(&mut self) {
        self.0 = None;
    }

    fn resume(&mut self) {
        self.0 = Some(EventStream::new());
    }
}

/// Lends the terminal to the user's editor on `place`, away from the screen's thread, and takes
/// it back once the editor ends. The outer error is the terminal's, which the screen cannot go
/// on without; the inner one says why the editor did not run well.
async fn edit(place: Place, cwd: PathBuf, input: &mut impl Keys) -> io::Result<Result<(), String>> {
    input.pause();
    terminal::suspend();
    let editor = Editor::from_env(|var| std::env::var(var).ok());
    let ran = tokio::task::spawn_blocking(move || editor.open(&place, &cwd)).await;
    let resumed = terminal::resume();
    input.resume();
    resumed?;
    Ok(match ran {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(status.to_string()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(error) => Err(error.to_string()),
    })
}

/// Hands `text` to the clipboard of the terminal (OSC 52), which works over SSH and tmux too.
fn copy(out: &mut impl Write, text: &str) -> io::Result<()> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    write!(out, "\x1b]52;c;{encoded}\x07")?;
    out.flush()
}

/// What the tasks the loop starts come to.
enum Finished {
    Job(JobOutcome),
    Shell(ShellOutput),
    Status(Option<Styled>),
    /// The prompt with the files it mentions.
    Mentions(String),
    /// The `/name` prompt the host loaded.
    Expanded(Expanded),
}

/// Has the host load a `/name` prompt, and sends what it made of it to `done`.
fn start_expansion(
    text: &str,
    commands: &dyn SlashCommands,
    session: &str,
    done: UnboundedSender<Finished>,
) {
    let expansion = commands.expand(text, session);
    tokio::spawn(async move {
        let _ = done.send(Finished::Expanded(expansion.await));
    });
}

/// Reads the files a prompt mentions on a blocking thread, so that the disk does not stop the
/// screen, and sends the prompt with them to `done`; a thread that dies leaves the prompt as it
/// was typed.
fn start_mentions(job: mentions::Job, done: UnboundedSender<Finished>) {
    let typed = job.text().to_owned();
    let work = tokio::task::spawn_blocking(move || job.run());
    tokio::spawn(async move {
        let prompt = work.await.unwrap_or(typed);
        let _ = done.send(Finished::Mentions(prompt));
    });
}

/// What carries the commands to the session. A task of its own waits for the room in the channel
/// of the session, so that one that does not read stops no key of the screen.
struct Outbox {
    queue: UnboundedSender<Command>,
    task: JoinHandle<()>,
}

impl Outbox {
    fn to(commands: Sender<Command>) -> Self {
        let (queue, mut waiting) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            while let Some(command) = waiting.recv().await {
                if commands.send(command).await.is_err() {
                    return;
                }
            }
        });
        Self { queue, task }
    }

    /// Queues `command`: the task sends it in order. It is lost with a session that is gone, which
    /// the task reports by ending.
    fn push(&self, command: Command) {
        let _ = self.queue.send(command);
    }

    /// Leaves the session it served: what it still held is dropped.
    fn abandon(self) {
        self.task.abort();
    }
}

/// Opens the session `switch` leads to in a task, and sends the outcome to `arrivals`, so that
/// the journal and the tools it builds do not stop the screen.
fn open(
    switch: Switch,
    host: &dyn SessionHost,
    arrivals: UnboundedSender<(Switch, Result<Opened, String>)>,
) {
    let opening = host.open(switch.clone());
    tokio::spawn(async move {
        // The screen is gone when nobody listens: nothing to tell.
        let _ = arrivals.send((switch, opening.await));
    });
}

/// Runs `job` on a blocking thread, so that git over a whole project does not stop the screen,
/// and sends its outcome to `done`; a job whose thread dies is reported as a failure.
fn start(job: Job, workspace: Arc<dyn Workspace>, done: UnboundedSender<Finished>) {
    let work = tokio::task::spawn_blocking(move || job.run(workspace.as_ref()));
    tokio::spawn(async move {
        let outcome = work
            .await
            .unwrap_or_else(|error| job.lost(format!("the task stopped: {error}")));
        // The screen is gone when nobody listens: nothing to tell.
        let _ = done.send(Finished::Job(outcome));
    });
}

/// Runs the `!` command away from the screen's thread and sends what it printed to `done`. The
/// handle drops the task: the command's future goes with it, and so does the process it holds.
fn start_shell(command: &str, shell: &dyn Shell, done: UnboundedSender<Finished>) -> AbortHandle {
    let run = shell.run(command);
    let task = tokio::spawn(async move {
        let _ = done.send(Finished::Shell(run.await));
    });
    task.abort_handle()
}

/// Runs the status command with the session as its input and sends its line to `done`.
fn start_status(command: Arc<StatusCommand>, payload: String, done: UnboundedSender<Finished>) {
    tokio::spawn(async move {
        let _ = done.send(Finished::Status(command.run(&payload).await));
    });
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use futures::stream;
    use ratatui::layout::Rect;
    use ratatui::{TerminalOptions, Viewport};
    use tokio::sync::{Mutex, mpsc};
    use tokio::time::timeout;

    use std::sync::Arc;

    use super::*;
    use crate::app::Header;
    use crate::conversation::Entry;
    use crate::host::{Opened, SessionHost, Switch};

    /// The keys of a test read no terminal: there is nothing to stop.
    impl Keys for stream::Pending<io::Result<Input>> {
        fn pause(&mut self) {}
        fn resume(&mut self) {}
    }

    impl Keys for futures::channel::mpsc::UnboundedReceiver<io::Result<Input>> {
        fn pause(&mut self) {}
        fn resume(&mut self) {}
    }

    /// The signals and the panic hook belong to the whole process: one loop at a time.
    static ONE_LOOP: Mutex<()> = Mutex::const_new(());

    fn app() -> App {
        App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: "/work".into(),
            effort: None,
        })
    }

    fn screen() -> Terminal<CrosstermBackend<io::Sink>> {
        Terminal::with_options(
            CrosstermBackend::new(io::sink()),
            TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, 80, 24)),
            },
        )
        .unwrap()
    }

    fn ctrl_c() -> io::Result<Input> {
        Ok(Input::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )))
    }

    #[test]
    fn the_lines_left_on_the_terminal_keep_their_colours() {
        let lines = [
            Line::from(vec![
                ratatui::text::Span::styled(
                    "title",
                    ratatui::style::Style::new().add_modifier(Modifier::BOLD),
                ),
                ratatui::text::Span::styled(
                    " · 2 turns",
                    ratatui::style::Style::new().fg(ratatui::style::Color::DarkGray),
                ),
            ]),
            Line::default(),
        ];
        let mut out = Vec::new();

        print_lines(&mut out, &lines).unwrap();

        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[1mtitle"), "{text:?}");
        assert!(text.contains(" · 2 turns"), "{text:?}");
        assert_eq!(text.matches('\n').count(), 2, "{text:?}");
    }

    #[tokio::test]
    async fn a_termination_signal_ends_the_loop_cleanly() {
        let _one = ONE_LOOP.lock().await;
        // A handler in place, so a signal sent before the loop has its own is not fatal.
        let _guard = signal(SignalKind::terminate()).unwrap();
        let _guard_hup = signal(SignalKind::hangup()).unwrap();

        for name in ["TERM", "HUP"] {
            let (commands, _commands) = mpsc::channel(1);
            let (_events_in, mut events) = mpsc::channel(1);
            let (_updates_in, mut updates) = mpsc::unbounded_channel();
            let mut app = app();
            let mut terminal = screen();
            let run = drive(
                &mut app,
                &mut terminal,
                stream::pending(),
                &commands,
                &mut events,
                &mut updates,
                None,
            );
            let sender = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let _ = std::process::Command::new("sh")
                        .args(["-c", &format!("kill -{name} {}", std::process::id())])
                        .status();
                }
            };

            let outcome = tokio::select! {
                outcome = timeout(Duration::from_secs(10), run) => outcome,
                () = sender => unreachable!(),
            };

            assert!(matches!(outcome, Ok(Ok(()))), "SIG{name}: {outcome:?}");
        }
    }

    #[tokio::test]
    async fn a_panic_of_another_task_shows_as_an_error_and_the_screen_stays() {
        let _one = ONE_LOOP.lock().await;
        terminal::pretend_active(true);
        let (commands, _commands) = mpsc::channel(1);
        let (_events_in, mut events) = mpsc::channel(1);
        let (_updates_in, mut updates) = mpsc::unbounded_channel();
        let (keys, input) = futures::channel::mpsc::unbounded();
        let mut app = app();
        let mut terminal = screen();
        let run = drive(
            &mut app,
            &mut terminal,
            input,
            &commands,
            &mut events,
            &mut updates,
            None,
        );
        let scene = async {
            let outcome = std::thread::Builder::new()
                .name("worker".into())
                .spawn(|| panic!("boom"))
                .unwrap()
                .join();
            assert!(outcome.is_err());
            tokio::time::sleep(Duration::from_millis(300)).await;
            keys.unbounded_send(ctrl_c()).unwrap();
            keys.unbounded_send(ctrl_c()).unwrap();
        };

        let (outcome, ()) = tokio::join!(timeout(Duration::from_secs(10), run), scene);
        terminal::pretend_active(false);

        assert!(matches!(outcome, Ok(Ok(()))), "{outcome:?}");
        assert!(
            app.conversation().entries().iter().any(|entry| matches!(
                entry,
                Entry::Notice { level: Level::Error, text } if text.contains("boom")
            )),
            "{:?}",
            app.conversation().entries()
        );
    }

    #[tokio::test]
    async fn the_updates_of_the_host_reach_the_screen_while_the_user_types() {
        let _one = ONE_LOOP.lock().await;
        let (commands, _commands) = mpsc::channel(1);
        let (_events_in, mut events) = mpsc::channel(1);
        let (updates_in, mut updates) = mpsc::unbounded_channel();
        let (keys, input) = futures::channel::mpsc::unbounded();
        let mut app = app();
        let mut terminal = screen();
        let run = drive(
            &mut app,
            &mut terminal,
            input,
            &commands,
            &mut events,
            &mut updates,
            None,
        );
        let scene = async {
            updates_in
                .send(Update::Status(Some("MCP: connecting docs".into())))
                .unwrap();
            updates_in
                .send(Update::Notice(Level::Warning, "docs failed".into()))
                .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            keys.unbounded_send(ctrl_c()).unwrap();
            keys.unbounded_send(ctrl_c()).unwrap();
        };

        let (outcome, ()) = tokio::join!(timeout(Duration::from_secs(10), run), scene);

        assert!(matches!(outcome, Ok(Ok(()))), "{outcome:?}");
        assert_eq!(app.status(), Some("MCP: connecting docs"));
        assert_eq!(app.conversation().entries().len(), 1);
    }

    /// A host that opens a session whose channels the test keeps the other ends of.
    struct OneSession(std::sync::Mutex<Option<Opened>>);

    impl std::fmt::Debug for OneSession {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("OneSession")
        }
    }

    impl SessionHost for OneSession {
        fn models(&self) -> Vec<String> {
            Vec::new()
        }

        fn sessions(&self) -> Result<Vec<crate::host::SessionEntry>, String> {
            Ok(Vec::new())
        }

        fn open(
            &self,
            _switch: Switch,
        ) -> futures::future::BoxFuture<'static, Result<Opened, String>> {
            let opened = self
                .0
                .lock()
                .unwrap()
                .take()
                .ok_or("already opened".to_owned());
            Box::pin(async move { opened })
        }
    }

    fn typed(text: &str) -> Vec<io::Result<Input>> {
        text.chars()
            .chain(['\n'])
            .map(|ch| {
                let code = if ch == '\n' {
                    KeyCode::Enter
                } else {
                    KeyCode::Char(ch)
                };
                Ok(Input::Key(KeyEvent::new(code, KeyModifiers::NONE)))
            })
            .collect()
    }

    /// A workspace whose `undo` waits for the test to open the gate, as git over a big project
    /// would take its time.
    #[derive(Debug)]
    struct Gated(std::sync::Mutex<std::sync::mpsc::Receiver<()>>);

    impl Workspace for Gated {
        fn begin_turn(&self) {}

        fn undo(&self) -> Result<crate::workspace::Undo, String> {
            self.0
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "the gate stayed shut".to_owned())?;
            Ok(crate::workspace::Undo::Restored(vec!["a.rs".into()]))
        }

        fn diff(&self, _scope: crate::workspace::DiffScope) -> Result<String, String> {
            Ok(String::new())
        }
    }

    #[tokio::test]
    async fn undo_runs_off_the_screens_thread_and_its_result_is_shown_when_it_arrives() {
        let _one = ONE_LOOP.lock().await;
        let (open, gate) = std::sync::mpsc::channel();
        let (commands, _commands) = mpsc::channel(1);
        let (_events_in, mut events) = mpsc::channel(1);
        let (updates_in, mut updates) = mpsc::unbounded_channel();
        let (keys, input) = futures::channel::mpsc::unbounded();
        let mut app = app().with_workspace(Arc::new(Gated(std::sync::Mutex::new(gate))));
        let mut terminal = screen();
        let run = drive(
            &mut app,
            &mut terminal,
            input,
            &commands,
            &mut events,
            &mut updates,
            None,
        );
        let scene = async {
            for key in typed("/undo") {
                keys.unbounded_send(key).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            // The undo is stuck on the gate: the screen still takes what the host tells it.
            updates_in
                .send(Update::Notice(Level::Info, "still alive".into()))
                .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            open.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            keys.unbounded_send(ctrl_c()).unwrap();
            keys.unbounded_send(ctrl_c()).unwrap();
        };

        let (outcome, ()) = tokio::join!(timeout(Duration::from_secs(10), run), scene);

        assert!(matches!(outcome, Ok(Ok(()))), "{outcome:?}");
        let notices: Vec<&str> = app
            .conversation()
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::Notice { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert_eq!(notices[0], "still alive");
        assert!(notices[1].contains("Restored 1 file(s)"), "{notices:?}");
    }

    /// A host whose sessions never open.
    struct Never;

    impl std::fmt::Debug for Never {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Never")
        }
    }

    impl SessionHost for Never {
        fn models(&self) -> Vec<String> {
            Vec::new()
        }

        fn sessions(&self) -> Result<Vec<crate::host::SessionEntry>, String> {
            Ok(Vec::new())
        }

        fn open(
            &self,
            _switch: Switch,
        ) -> futures::future::BoxFuture<'static, Result<Opened, String>> {
            Box::pin(futures::future::pending())
        }
    }

    #[tokio::test]
    async fn a_session_that_is_slow_to_open_does_not_stop_the_screen() {
        let _one = ONE_LOOP.lock().await;
        let (commands, _commands) = mpsc::channel(1);
        let (_events_in, mut events) = mpsc::channel(1);
        let (updates_in, mut updates) = mpsc::unbounded_channel();
        let (keys, input) = futures::channel::mpsc::unbounded();
        let mut app = app().with_host(Arc::new(Never));
        let mut terminal = screen();
        let run = drive(
            &mut app,
            &mut terminal,
            input,
            &commands,
            &mut events,
            &mut updates,
            None,
        );
        let scene = async {
            for key in typed("/clear") {
                keys.unbounded_send(key).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            updates_in
                .send(Update::Notice(Level::Info, "still alive".into()))
                .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            keys.unbounded_send(ctrl_c()).unwrap();
            keys.unbounded_send(ctrl_c()).unwrap();
        };

        let (outcome, ()) = tokio::join!(timeout(Duration::from_secs(10), run), scene);

        assert!(matches!(outcome, Ok(Ok(()))), "{outcome:?}");
        assert!(app.conversation().entries().iter().any(|entry| matches!(
            entry,
            Entry::Notice { text, .. } if text == "still alive"
        )));
    }

    #[tokio::test]
    async fn a_session_that_reads_nothing_does_not_stop_the_keys() {
        let _one = ONE_LOOP.lock().await;
        // Room for one command, and nobody takes it.
        let (commands, _commands) = mpsc::channel(1);
        let (_events_in, mut events) = mpsc::channel(1);
        let (_updates_in, mut updates) = mpsc::unbounded_channel();
        let (keys, input) = futures::channel::mpsc::unbounded();
        let mut app = app();
        let mut terminal = screen();
        let run = drive(
            &mut app,
            &mut terminal,
            input,
            &commands,
            &mut events,
            &mut updates,
            None,
        );
        let scene = async {
            for key in typed("one") {
                keys.unbounded_send(key).unwrap();
            }
            // A prompt is running: the first Ctrl-C interrupts it, the second quits.
            tokio::time::sleep(Duration::from_millis(100)).await;
            keys.unbounded_send(ctrl_c()).unwrap();
            keys.unbounded_send(ctrl_c()).unwrap();
            keys.unbounded_send(ctrl_c()).unwrap();
        };

        let (outcome, ()) = tokio::join!(timeout(Duration::from_secs(10), run), scene);

        assert!(matches!(outcome, Ok(Ok(()))), "{outcome:?}");
    }

    #[tokio::test]
    async fn clear_moves_the_loop_to_the_new_session_whose_channel_gets_the_next_prompt() {
        let _one = ONE_LOOP.lock().await;
        let (commands, mut old_commands) = mpsc::channel(4);
        let (_old_events, mut events) = mpsc::channel(4);
        let (new_commands, mut new_commands_out) = mpsc::channel(4);
        let (_new_events, new_events) = mpsc::channel(4);
        let host = OneSession(std::sync::Mutex::new(Some(Opened {
            header: Header {
                model: "m".into(),
                session_id: "fresh".into(),
                permission_mode: "default".into(),
                cwd: "/work".into(),
                effort: None,
            },
            past: Vec::new(),
            commands: new_commands,
            events: new_events,
        })));
        let (_updates_in, mut updates) = mpsc::unbounded_channel();
        let (keys, input) = futures::channel::mpsc::unbounded();
        let mut app = app().with_host(Arc::new(host));
        let mut terminal = screen();
        let run = drive(
            &mut app,
            &mut terminal,
            input,
            &commands,
            &mut events,
            &mut updates,
            None,
        );
        let scene = async {
            for key in typed("/clear").into_iter().chain(typed("hi")) {
                keys.unbounded_send(key).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            keys.unbounded_send(ctrl_c()).unwrap();
            keys.unbounded_send(ctrl_c()).unwrap();
        };

        let (outcome, ()) = tokio::join!(timeout(Duration::from_secs(10), run), scene);

        assert!(matches!(outcome, Ok(Ok(()))), "{outcome:?}");
        assert_eq!(app.header().session_id, "fresh");
        assert_eq!(
            new_commands_out.try_recv().ok(),
            Some(Command::Prompt {
                text: "hi".into(),
                images: Vec::new(),
            })
        );
        assert!(
            old_commands.try_recv().is_err(),
            "the old session got nothing"
        );
    }
}

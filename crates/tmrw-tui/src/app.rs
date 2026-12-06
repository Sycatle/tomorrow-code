//! The state of the screen and what the user can do to it. It knows neither the terminal nor the
//! keyboard: the controller turns keys into [`Action`]s, the view draws what this holds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tmrw_config::{Lang, Report, Scope, SettingsStore};
use tmrw_core::{
    Answer, ApprovedMode, AutoUnavailable, Checkout, Command, Delivery, DiffScope, EditDiff, Event,
    Gauge, InboxKind, MissionNode, PlanStep, Proposal, Question, QueuedPrompt, RuleScope,
    SnapshotError, Topic, TreeCost, TurnReview, WaitingSession, WindowPace,
};
use tmrw_provider::{Effort, ImageSource, Message, Usage};

/// Prefix of the id of a question of the dialog that waits in the inbox.
const DECISION: &str = "decision:";
/// The id of a dialog about a message another session sent, held for the user.
const INBOUND: &str = "inbound:";

use crate::away::AwayRecap;
use crate::conversation::Entry;
use futures::future::BoxFuture;

/// The request of the next prompt's guess, on its way to the loop.
struct Guess(BoxFuture<'static, Option<String>>);

impl std::fmt::Debug for Guess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Guess")
    }
}

use crate::cache::LineCache;
use crate::composer::Composer;
use crate::config_panel::{ConfigPanel, Outcome};
use crate::context_page::ContextPage;
use crate::conversation::{Conversation, Level, ProofTarget, TurnChanges};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::agents_panel::{AgentsKey, AgentsOutcome, AgentsPanel};
use crate::attention::{Attention, NotifChannel, Signal};
use crate::editor::Place;
use crate::files::FileIndex;
use crate::host::{Exit, SessionHost, Switch};
use crate::images::{self, Attachments};
use crate::inquiry::{Input, Sent};
use crate::interrupted::{Choice as AfterInterrupt, Choices};
use crate::keymap::Keymap;
use crate::links::Hyperlinks;
use crate::login::Login;
use crate::mcp::McpServers;
use crate::memory_panel::{MemoryOutcome, MemoryPanel};
use crate::mentions;
use crate::pager::Pager;
use crate::permission::Cycle;
use crate::permission::{
    CallChoice, Choice, Decision, Dialog, EnterChoice, PermissionControl, PlanChoice,
};
use crate::permissions_panel::{PermissionsOutcome, PermissionsPanel};
use crate::picker::{Choice as Picked, Item, Picker};
use crate::resume_point::ResumePoint;
use crate::review::{Asked, Review};
use crate::rewrite::Rewrite;
use crate::shell::{self, Shell, ShellOutput, ShellRun};
use crate::skills::{self, Expanded, SlashCommands};
use crate::skills_panel::SkillsPanel;
use crate::slash::{self, Dispatch};
use crate::snapshots::FilesRequest;
use crate::spinner::Spinner;
use crate::statusline::{Context, Snapshot, StatusCommand, StatusLine, Styled};
use crate::suggest::Suggestions;
use crate::tasks::Tasks;
use crate::theme::Theme;
use crate::transcript::Transcript;
use crate::viewport::Viewport;
use crate::vim::{Vim, VimMode};
use crate::voice::{self, Voice};
use crate::welcome_panel::{Choice as WelcomeChoice, WelcomePanel};
use crate::words;

/// The most lines a notch of the wheel scrolls.
const MAX_SCROLL_SPEED: usize = 20;

/// The rows PgUp and PgDn move a plan to approve by.
const PLAN_PAGE: usize = 10;

/// What the user asks for. One per key; see [`crate::controller`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Insert(char),
    Paste(String),
    /// Ctrl+V: the image on the clipboard goes to the prompt.
    PasteImage,
    /// `voice:pushToTalk`: starts the dictation, or ends it in tap mode.
    Voice,
    /// The key of the dictation was released: ends it in hold mode.
    VoiceRelease,
    /// Ctrl+R: the prompts typed earlier, to search.
    SearchHistory,
    Newline,
    Submit,
    /// `chat:openQuestions` (no key by default): opens the questions of the agents announced over
    /// the input; else sends, as Enter does.
    OpenQuestions,
    /// Ctrl+Enter: sends now without opening the questions of the agents; while a turn runs, it
    /// stops and the whole queue, the input last, opens the next one at once.
    SendNow,
    /// Ctrl+Q: the input waits in the queue for the end of the turn instead of steering it.
    QueueAfterTurn,
    /// Alt+Up: the last queued prompt goes to the head of the queue.
    QueueToFront,
    /// Ctrl+X Ctrl+K: stops the subagents and every task in the background.
    KillAgents,
    /// Ctrl+G: the input opens in the user's editor and comes back edited.
    ExternalEditor,
    /// Ctrl+L: empties the input.
    ClearInput,
    /// Ctrl+S: puts the input aside, or brings it back.
    Stash,
    /// `chat:undo`: takes back the last edit of the input.
    Undo,
    /// Shift+Up (`true`), Shift+Down: the next effort of the model, up or down.
    Effort(bool),
    /// Meta+P: the list of the models.
    ModelPicker,
    /// `theme:editCustom` (no key by default): the file of the current custom theme opens in the editor.
    EditTheme,
    /// Ctrl+K: the palette on an empty input; else cuts the rest of the line.
    Palette,
    /// Ctrl+\: the side panel, open or closed.
    SidePanel,
    /// Ctrl+T: the whole team and the detailed plan over the conversation, or back.
    Details,
    /// Ctrl+O: the whole story with a cursor, or back.
    Transcript,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
    /// Escape: cuts the turn that runs; with a permission question open, answers no.
    Interrupt,
    /// Shift+Tab: the next permission mode.
    CycleMode,
    /// Meta+D: switches between direct and autonomous mode.
    ToggleDepth,
    /// Meta+A: cuts or restarts the backlog pilot of the project.
    TogglePilot,
    /// Ctrl+F: back from the summary of the last chapter to the full history.
    FullHistory,
    /// Tab: takes the suggestion under the cursor.
    Complete,
    /// Ctrl+C: quits when pressed twice in a row.
    Quit,
    /// Ctrl+D: quits on an empty input.
    EndOfInput,
    ScrollUp(usize),
    ScrollDown(usize),
    PageUp,
    PageDown,
}

/// The keys a question of the core leaves to the screen: quitting, the mode, the story and the
/// scroll.
fn passes_dialog(action: &Action) -> bool {
    matches!(
        action,
        Action::Quit
            | Action::EndOfInput
            | Action::Transcript
            | Action::CycleMode
            | Action::ScrollUp(_)
            | Action::ScrollDown(_)
            | Action::PageUp
            | Action::PageDown
    )
}

/// A message under the input that the next action clears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    QuitArmed,
    /// The user sent a prompt while a turn runs.
    TurnRunning,
    /// The user sent a prompt while `/undo` or `/diff` still works on the files.
    FilesBusy,
    /// The user sent a prompt or another `!` command while a `!` command runs.
    ShellRunning,
    /// The user queued a command or a prompt that mentions files while another is prepared.
    Preparing,
    /// The user asked the review of a turn that changed no file.
    TurnUnchanged,
    /// The mouse selection went to the clipboard.
    Copied,
}

/// What the host tells the screen outside of the core's events: what its background work
/// found while the user already types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// A line for the conversation.
    Notice(Level, String),
    /// What the status line shows while no turn runs; `None` clears it.
    Status(Option<String>),
}

/// What the status line says about the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub model: String,
    pub session_id: String,
    pub permission_mode: String,
    pub cwd: String,
    /// The reasoning effort of the session, when the model takes one.
    pub effort: Option<Effort>,
}

/// Where ↑ and ↓ are in the prompts typed earlier.
#[derive(Debug)]
struct Browsing {
    /// The prompts, newest first.
    entries: Vec<String>,
    /// The one in the input; `None` before the first ↑.
    at: Option<usize>,
    /// The input as it was before the first ↑, which ↓ past the newest gives back.
    draft: String,
}

/// Two presses of Esc within this open `/rewind`.
const DOUBLE_ESCAPE: Duration = Duration::from_millis(800);

#[derive(Debug)]
pub struct App {
    header: Header,
    conversation: Conversation,
    composer: Composer,
    viewport: Viewport,
    lines: LineCache,
    /// The paths of the last frame.
    links: Hyperlinks,
    /// What the mouse selects in the conversation.
    selector: crate::selection::Selector,
    /// Where the last frame drew the conversation, when it did.
    drawn: Option<crate::selection::Drawn>,
    /// What the host reports (the servers that connect); shown while no turn runs.
    status: Option<String>,
    /// When the running turn started.
    turn_started: Option<Instant>,
    /// The prompts sent while a turn ran, as the core queues them, until they reach the model.
    queue: Vec<QueuedPrompt>,
    /// Where the windows of the subscription stand, as the last call reported them.
    quota: Vec<WindowPace>,
    /// What the session and its subagents spent, against its budget, as the core last told it.
    tree_cost: Option<TreeCost>,
    /// The worktree and the branch the session works in, as the core last told them.
    checkout: Option<Checkout>,
    /// The other sessions that wait for the user, as the core last told them.
    waiting: Vec<WaitingSession>,
    /// The decisions parked in the inbox that wait, by id, with their due date.
    parked: HashMap<String, Option<i64>>,
    /// The last sessions of the folder, under the welcome.
    resume_point: Option<ResumePoint>,
    /// The sessions that moved in the last day and their cost, for the intent line.
    day: Option<(u64, u64)>,
    /// What the last interruption left to choose, and its keys as the footer says them, until
    /// a turn starts.
    interrupted: Option<(Choices, String)>,
    /// The offer of the service, over the input until it is answered.
    service_offer: Option<Arc<dyn crate::host::ServiceOffer>>,
    /// The steps of the plan, as the core last told them.
    steps: Vec<PlanStep>,
    /// The state the session last pushed: what the line over the input draws from.
    progress: Option<tmrw_core::Progress>,
    /// The pushed state not notified yet.
    unnotified: Option<String>,
    /// The team and the detailed plan stand over the conversation (Ctrl+T).
    details: bool,
    /// The agent of the pile that Ctrl+T has under the cursor.
    agent_cursor: usize,
    /// The story of the agent the view shows is behind its events: asked again after them.
    agent_behind: bool,
    /// The nodes of the mission, as the last [`Event::MissionView`] told them.
    mission: Vec<MissionNode>,
    /// The cursor of Ctrl+O, while the whole story shows.
    transcript: Option<Transcript>,
    /// Text the user copied, for the loop of the screen to hand to the terminal.
    clipboard: Option<String>,
    /// The file the user asked to edit (`e` in Ctrl+O), for the loop of the screen to open.
    editing: Option<Place>,
    /// The edit of the question in front, rewritten in the user's editor (`e`).
    rewriting: Option<Rewrite>,
    /// The file the input went to for the user's editor (Ctrl+G), read back when it ends.
    prompt_file: Option<PathBuf>,
    /// The input put aside by Ctrl+S.
    stash: Option<String>,
    /// The input as it was before each edit, for `chat:undo`.
    undo: Vec<Composer>,
    /// The help bar shows the keys under the input (`?` on an empty input).
    help: bool,
    /// The work of the session in the background (`/tasks`).
    tasks: Tasks,
    /// The chores of the screen that run in the background, by the id of their line in the pile.
    chores: Vec<(String, std::sync::mpsc::Receiver<Result<String, String>>)>,
    /// How many chores were started, for their ids.
    chores_started: usize,
    /// The effort `/model` chose with another model, set once that model's session is open.
    effort_after_switch: Option<Effort>,
    /// `/fast` turned the fast tier on or off; `None` while the session is as it started.
    fast: Option<bool>,
    /// Why Shift+Tab passed the auto mode by, and when: the footer says it a few seconds.
    auto_skipped: Option<(AutoUnavailable, Instant)>,
    /// The side panel as the user set it with Ctrl+\; `None` leaves it to the width.
    side: Option<bool>,
    /// The width of the terminal at the last frame.
    width: u16,
    totals: Usage,
    cost: Option<f64>,
    hint: Option<Hint>,
    /// The questions of the core about calls that need the user's approval.
    dialog: Dialog,
    /// What the host does with the permissions; without it nothing is saved and the mode stays.
    control: Option<Arc<dyn PermissionControl>>,
    inbound: Option<Arc<tmrw_core::InboundDesk>>,
    /// The agent is gone: nothing more can be sent.
    stopped: bool,
    quit: bool,
    /// How the user leaves: closing, or handing the session to the daemon.
    exit: Exit,
    /// The host `/teleport` sends the session to.
    teleport: Option<String>,
    /// Counts the ticks of the spinner.
    frame: usize,
    /// The `/undo` or `/diff` asked of the core, until its answer comes.
    busy: Option<FilesRequest>,
    /// A text over the conversation (`/diff session`), until the user closes it.
    pager: Option<Pager>,
    /// The subagent the pager shows (`↓` from the input, `/tasks`), until the user leaves it.
    agent_page: Option<AgentPage>,
    /// The review of the last turn that changed files, until the user closes it.
    review: Option<Review>,
    /// A review was asked of the core: it opens when it comes.
    review_asked: bool,
    /// The settings files, when the host has them: what `/config` edits.
    settings: Option<(Arc<SettingsStore>, Lang)>,
    /// The turns that ended in this session, for the background passes over the auto memory.
    turns_ended: usize,
    /// The settings over the conversation (`/config`), until the user closes them.
    config: Option<ConfigPanel>,
    /// The screen of the first launch, until the user accepts it or goes on to the settings.
    welcome: Option<WelcomePanel>,
    /// What the model must hear with the next prompt: it is added to the prompt, and the history
    /// that was sent is not touched.
    notes: Vec<String>,
    /// What opens other sessions and names the models, when the host has one.
    host: Option<Arc<dyn SessionHost>>,
    /// The wakeup that waits, shown in the status row.
    wakeups: Option<Arc<dyn crate::host::Wakeups>>,
    accounting: Option<Arc<dyn crate::host::Accounting>>,
    /// The files of the project, for `@`.
    files: Option<FileIndex>,
    /// A list over the conversation (`/model`, `/resume`) that the keys go to.
    picker: Option<Picker>,
    /// The dialog of `/skills`, over the conversation, that the keys go to.
    skills_panel: Option<SkillsPanel>,
    agents_panel: Option<AgentsPanel>,
    /// The dialog of `/memory`.
    memory_panel: Option<MemoryPanel>,
    permissions_panel: Option<PermissionsPanel>,
    /// The list under the input: the commands or the files that fit the word being typed.
    suggestions: Option<Suggestions>,
    /// The text the user sent the suggestions away for: they stay away until it changes.
    dismissed: Option<String>,
    /// The session the user asked to go to; the loop of the screen takes it.
    switch: Option<Switch>,
    /// The session whose first prompt of this run went to the host, which titles it.
    titled: Option<String>,
    /// The depth chosen for the intention of this session, once it is known.
    depth: Option<tmrw_core::Depth>,
    /// The name or title of the session, as the journal has it; read again at each turn's end.
    session_name: Option<String>,
    /// What the person added to `/rewind` (`add context`), told to the model once it ran.
    rewind_context: Option<String>,
    /// The permission mode the session was in before the prompt `/rewind` cuts the conversation
    /// at, put back once the conversation is.
    rewind_mode: Option<String>,
    /// The prompt a `/rewind` of the conversation goes back before, counted from the last.
    rewind_back: Option<usize>,
    /// The name `/clear <name>` gives the session it opens.
    next_name: Option<String>,
    /// When Esc was last pressed on an empty input.
    last_escape: Option<Instant>,
    /// The prompts ↑ goes back through, while it does.
    browsing: Option<Browsing>,
    /// The input as the host last kept it, as the draft of the project.
    saved_draft: String,
    /// The command a slash command asks of the core, taken by the submission that ran it.
    asked: Option<Command>,
    /// The next `/context` page shows every section unfolded: `/context all`.
    context_all: bool,
    /// The recap that greets the person after an absence.
    away: AwayRecap,
    theme: Theme,
    /// The language of the words of the screen.
    lang: Lang,
    keymap: Keymap,
    /// What runs the commands typed after `!`, when the host has one.
    shell: Option<Arc<dyn Shell>>,
    /// The skills and commands of the session, which `/name` invokes.
    commands: Option<Arc<dyn SlashCommands>>,
    /// A `/name` prompt sent, which the loop has not started loading.
    to_expand: Option<String>,
    /// The prompt the host loads (`/name`) or whose mentioned files the loop reads, until it is
    /// ready to go.
    preparing: Option<Preparing>,
    /// What `/login` and `/logout` act on, when the host has logins.
    login: Option<Arc<dyn Login>>,
    /// What `/mcp` acts on, when the host has MCP servers.
    mcp: Option<Arc<dyn McpServers>>,
    /// `/login` showed its URL: the next line that is no command is the code.
    awaiting_code: bool,
    shell_run: ShellRun,
    /// The status line the user wrote, and what it printed last.
    status_line: StatusLine,
    /// The sign of the wait, its verbs and its tips.
    spinner: Spinner,
    /// What a hook that runs says it does (`statusMessage`), for the line that waits.
    waiting_on: Option<WaitingOn>,
    /// Lines a notch of the wheel scrolls (`scrollSpeed`, `/scroll-speed`).
    scroll_speed: usize,
    /// The dictation (`/voice`, `voice.*`).
    voice: Voice,
    /// The transcription to start, once.
    dictation: Option<voice::Job>,
    /// `promptSuggestionEnabled`: the next prompt is guessed at the end of a turn.
    suggesting: bool,
    /// What guesses it, started by the loop.
    suggestion_job: Option<Guess>,
    /// The guess, shown dim in the empty input; Tab takes it.
    suggestion: Option<String>,
    /// The theme's name, and where the custom themes are, the first one tmrw's own.
    theme_name: String,
    theme_dirs: Vec<std::path::PathBuf>,
    /// The vim mode of the input (`editorMode: "vim"`, `/vim`), when it is on.
    vim: Option<Vim>,
    /// `hideVimModeIndicator`: no `-- INSERT --` under the input.
    hide_vim_indicator: bool,
    /// How full the model's window is, as of the last request.
    context: Context,
    /// When the session began, for the status line's payload.
    since: Instant,
    /// The images of the prompt being written.
    attachments: Attachments,
    /// The title of the tab and the notifications that call the person back.
    attention: Attention,
    /// The prompt whose mentioned files the loop of the screen has to read.
    mentions: Option<mentions::Job>,
}

/// A prompt the screen prepares before it goes: a `/name` the host loads, or the files an `@`
/// mentions.
#[derive(Debug)]
struct Preparing {
    images: Vec<ImageSource>,
    /// Sent while a turn ran: it goes to the queue, as typed, once ready.
    queued: Option<Queued>,
}

/// What became of a key that a view over the conversation may take.
enum Read {
    /// The view leaves it to the screen.
    Passed,
    /// The view took it; what it asks of the core, if anything.
    Taken(Option<Command>),
}

/// The view of a subagent: its story in the pager, and what the user writes to it.
#[derive(Debug)]
struct AgentPage {
    id: String,
    name: String,
    running: bool,
    draft: String,
}

impl AgentPage {
    fn title(&self) -> String {
        let state = if self.running {
            "live · ctrl+x ctrl+k stops"
        } else {
            "ended"
        };
        format!(
            "{} · {state} · esc back · enter refreshes · write to it: {}",
            self.name, self.draft
        )
    }
}

/// A prepared prompt bound for the queue.
#[derive(Debug)]
struct Queued {
    typed: String,
    after_turn: bool,
    now: bool,
}

/// How an input sent while a turn runs joins the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Queuing {
    /// It steers the turn at its next safe point (Enter).
    Steer,
    /// It waits for the end of the turn (Ctrl+Q).
    AfterTurn,
    /// The turn stops and the queue opens the next one (Ctrl+Enter).
    Now,
}

impl std::fmt::Debug for dyn PermissionControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PermissionControl")
    }
}

impl App {
    pub fn new(header: Header) -> Self {
        Self {
            conversation: Conversation::new(&header.model),
            header,
            composer: Composer::default(),
            viewport: Viewport::default(),
            lines: LineCache::default(),
            links: Hyperlinks::default(),
            selector: crate::selection::Selector::default(),
            drawn: None,
            status: None,
            turn_started: None,
            queue: Vec::new(),
            quota: Vec::new(),
            tree_cost: None,
            checkout: None,
            waiting: Vec::new(),
            parked: HashMap::new(),
            resume_point: None,
            day: None,
            interrupted: None,
            service_offer: None,
            steps: Vec::new(),
            progress: None,
            unnotified: None,
            details: false,
            agent_cursor: 0,
            agent_behind: false,
            mission: Vec::new(),
            transcript: None,
            clipboard: None,
            editing: None,
            rewriting: None,
            prompt_file: None,
            stash: None,
            undo: Vec::new(),
            help: false,
            tasks: Tasks::default(),
            chores: Vec::new(),
            chores_started: 0,
            effort_after_switch: None,
            fast: None,
            auto_skipped: None,
            side: None,
            width: 0,
            totals: Usage::default(),
            cost: Some(0.0),
            hint: None,
            dialog: Dialog::new(false),
            control: None,
            inbound: None,
            stopped: false,
            quit: false,
            exit: Exit::Closed,
            teleport: None,
            frame: 0,
            busy: None,
            pager: None,
            agent_page: None,
            review: None,
            review_asked: false,
            turns_ended: 0,
            settings: None,
            config: None,
            welcome: None,
            notes: Vec::new(),
            host: None,
            wakeups: None,
            accounting: None,
            files: None,
            picker: None,
            skills_panel: None,
            agents_panel: None,
            memory_panel: None,
            permissions_panel: None,
            suggestions: None,
            dismissed: None,
            switch: None,
            titled: None,
            depth: None,
            session_name: None,
            rewind_context: None,
            rewind_mode: None,
            rewind_back: None,
            next_name: None,
            last_escape: None,
            browsing: None,
            saved_draft: String::new(),
            asked: None,
            context_all: false,
            away: AwayRecap::default(),
            theme: Theme::default(),
            lang: Lang::En,
            keymap: Keymap::default(),
            shell: None,
            commands: None,
            to_expand: None,
            preparing: None,
            login: None,
            mcp: None,
            awaiting_code: false,
            shell_run: ShellRun::default(),
            status_line: StatusLine::default(),
            spinner: Spinner::default(),
            waiting_on: None,
            scroll_speed: crate::controller::WHEEL_LINES,
            voice: Voice::default(),
            dictation: None,
            suggesting: false,
            suggestion_job: None,
            suggestion: None,
            theme_name: "dark".to_owned(),
            theme_dirs: Vec::new(),
            vim: None,
            hide_vim_indicator: false,
            context: Context::default(),
            since: Instant::now(),
            attachments: Attachments::default(),
            attention: Attention::default(),
            mentions: None,
        }
    }

    /// How a notification reaches the person: Claude Code's `preferredNotifChannel`.
    #[must_use]
    pub fn with_notif_channel(mut self, channel: NotifChannel) -> Self {
        let env = tmrw_config::Env::from_process();
        self.attention = Attention::new(channel, |name| env.get(name).map(str::to_owned));
        self
    }

    /// The terminal gained or lost the focus.
    pub(crate) fn focus(&mut self, focused: bool) {
        self.attention.focus(focused);
    }

    /// Gives the terminal the title of the tab and tells it what waits, when that changed.
    ///
    /// # Errors
    /// The terminal takes no more output.
    pub(crate) fn write_attention(&mut self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        let signal = self.attention_signal();
        if let Some(message) = self.unnotified.take() {
            self.attention.notify(out, &message)?;
        }
        self.attention.write(out, signal)
    }

    /// The title of the tab (`● waits · tmrw`, `◒ tmrw`) and what waits for the person: a
    /// question of this session, another session, or the end of a turn.
    fn attention_signal(&self) -> Signal {
        let folder = self.session_name.clone().unwrap_or_else(|| {
            Path::new(&self.header.cwd).file_name().map_or_else(
                || self.header.cwd.clone(),
                |name| name.to_string_lossy().into_owned(),
            )
        });
        let asked = self
            .dialog
            .question()
            .or_else(|| self.dialog.waiting().next())
            .map(|question| match question.topic {
                tmrw_core::Topic::Call { .. } => {
                    format!("tmrw needs your permission to use {}", question.tool)
                }
                _ => "tmrw has a question for you".to_owned(),
            })
            .or_else(|| {
                self.dialog
                    .has_announced()
                    .then(|| "tmrw has a question for you".to_owned())
            });
        if let Some(asked) = asked {
            return Signal {
                title: format!("● waits · {folder}"),
                waits: Some(asked),
                state: "waiting",
            };
        }
        if !self.parked.is_empty() {
            return Signal {
                title: format!("● waits · {folder} · {} in the inbox", self.parked.len()),
                waits: Some("a question waits in the inbox".to_owned()),
                state: if self.is_running() { "working" } else { "idle" },
            };
        }
        if let Some(other) = self.waiting.first() {
            return Signal {
                title: format!("● waits · {}", other.title()),
                waits: Some(format!("{} waits for you", other.title())),
                state: if self.is_running() { "working" } else { "idle" },
            };
        }
        let ended = self.tasks.all().len() - self.tasks.running().count();
        if ended > 0 {
            return Signal {
                title: format!("● done · {folder}"),
                waits: Some(format!("{ended} background task(s) finished")),
                state: if self.is_running() { "working" } else { "idle" },
            };
        }
        if self.is_running() {
            return Signal {
                title: format!("◒ {folder}"),
                waits: None,
                state: "working",
            };
        }
        Signal {
            title: format!("tmrw · {folder}"),
            waits: (!self.conversation.is_empty())
                .then(|| "tmrw is waiting for your input".to_owned()),
            state: "idle",
        }
    }

    /// The `verbose` setting, or `--verbose`: the turns that end stay open.
    #[must_use]
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.conversation.set_verbose(verbose);
        self
    }

    /// `showThinkingSummaries`: the thoughts show their text instead of their size.
    #[must_use]
    pub fn with_thinking_summaries(mut self, on: bool) -> Self {
        self.conversation.set_summaries(on);
        self
    }

    /// Paints the screen with `theme`.
    #[must_use]
    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// The name of the theme the screen starts with, and the folders of the custom themes `/theme`
    /// lists, tmrw's first: `/theme edit` writes there.
    #[must_use]
    pub fn with_theme_choice(mut self, name: &str, dirs: Vec<std::path::PathBuf>) -> Self {
        self.theme_name = name.to_owned();
        self.theme_dirs = dirs;
        self
    }

    /// The names `/theme` offers: the built-in themes, then the custom ones.
    pub(crate) fn theme_names(&self) -> (String, Vec<String>) {
        let mut names: Vec<String> = Theme::NAMES.iter().map(|name| (*name).to_owned()).collect();
        names.extend(
            Theme::customs(&self.theme_dirs)
                .into_iter()
                .map(|name| format!("custom:{name}")),
        );
        (self.theme_name.clone(), names)
    }

    /// `/theme <name>`: paints the screen with it at once and keeps it in the user's `theme`.
    pub(crate) fn set_theme(&mut self, name: &str) -> Result<(), String> {
        let colorfgbg = std::env::var("COLORFGBG").ok();
        let mut theme = Theme::resolve(name, colorfgbg.as_deref(), &self.theme_dirs)?;
        theme.syntax = self.theme.syntax;
        self.theme = theme;
        self.theme_name = name.to_owned();
        if let Some((store, _)) = &self.settings
            && let Err(error) = store.set("theme", name, &tmrw_config::Scope::User)
        {
            self.notice(Level::Warning, format!("theme not saved: {error}"));
        }
        Ok(())
    }

    /// What `/theme` says of the colouring of code, with the key that toggles it.
    pub(crate) fn syntax_note(&self) -> String {
        let value = std::env::var("CLAUDE_CODE_SYNTAX_HIGHLIGHT").ok();
        match value {
            Some(value) if crate::syntax::disabled_by_env(Some(&value)) => {
                format!("Syntax highlighting disabled (via CLAUDE_CODE_SYNTAX_HIGHLIGHT={value})")
            }
            _ if self.theme.syntax => "Syntax highlighting enabled (ctrl+t to disable)".into(),
            _ => "Syntax highlighting disabled (ctrl+t to enable)".into(),
        }
    }

    /// Ctrl+T in `/theme`: the code coloured or not, kept in the user's
    /// `syntaxHighlightingDisabled`. The variable that turns it off wins.
    fn toggle_syntax(&mut self) {
        let locked = std::env::var("CLAUDE_CODE_SYNTAX_HIGHLIGHT").ok();
        if !crate::syntax::disabled_by_env(locked.as_deref()) {
            self.theme.syntax = !self.theme.syntax;
            if let Some((store, _)) = &self.settings {
                let off = (!self.theme.syntax).to_string();
                if let Err(error) = store.set(
                    "syntaxHighlightingDisabled",
                    &off,
                    &tmrw_config::Scope::User,
                ) {
                    self.notice(
                        Level::Warning,
                        format!("syntaxHighlightingDisabled not saved: {error}"),
                    );
                }
            }
        }
        let note = self.syntax_note();
        if let Some(picker) = self.picker.as_mut() {
            picker.set_note(note);
        }
    }

    /// `/theme edit <name>`: the file of the custom theme opens in the editor, created from the
    /// current theme's base when new; `/theme custom:<name>` then applies it.
    pub(crate) fn edit_custom_theme(&mut self, name: &str) -> Result<std::path::PathBuf, String> {
        let dir = self
            .theme_dirs
            .first()
            .ok_or("no folder for custom themes in this session")?;
        let base = if self.theme_name.starts_with("light") {
            "light"
        } else {
            "dark"
        };
        let path = crate::theme::custom_file(dir, name, base).map_err(|error| error.to_string())?;
        self.editing = Some(Place::file(&path.to_string_lossy()));
        Ok(path)
    }

    /// The verbs, the tips and the motion of the wait.
    #[must_use]
    pub fn with_spinner(mut self, spinner: Spinner) -> Self {
        self.spinner = spinner;
        self
    }

    /// Where the line that waits reads the `statusMessage` of the hook that runs.
    pub fn with_waiting_on(
        mut self,
        waiting_on: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    ) -> Self {
        self.waiting_on = Some(WaitingOn(waiting_on));
        self
    }

    pub(crate) fn hook_status(&self) -> Option<String> {
        self.waiting_on.as_ref().and_then(|read| (read.0)())
    }

    pub(crate) fn spinner(&self) -> &Spinner {
        &self.spinner
    }

    /// Lines a notch of the wheel scrolls, from the `scrollSpeed` setting.
    #[must_use]
    pub fn with_scroll_speed(mut self, lines: Option<u64>) -> Self {
        if let Some(lines) = lines.and_then(|lines| usize::try_from(lines).ok()) {
            self.scroll_speed = lines.clamp(1, MAX_SCROLL_SPEED);
        }
        self
    }

    pub(crate) fn scroll_speed(&self) -> usize {
        self.scroll_speed
    }

    /// `/scroll-speed <lines>`: the wheel scrolls that many lines a notch, kept in the user's
    /// `scrollSpeed`.
    pub(crate) fn set_scroll_speed(&mut self, lines: usize) -> Result<(), String> {
        if !(1..=MAX_SCROLL_SPEED).contains(&lines) {
            return Err(format!(
                "Scroll speed must be between 1 and {MAX_SCROLL_SPEED}."
            ));
        }
        self.scroll_speed = lines;
        if let Some((store, _)) = &self.settings
            && let Err(error) =
                store.set("scrollSpeed", &lines.to_string(), &tmrw_config::Scope::User)
        {
            self.notice(Level::Warning, format!("scrollSpeed not saved: {error}"));
        }
        Ok(())
    }

    /// The language of the words of the screen.
    pub fn lang(&self) -> Lang {
        self.lang
    }

    pub fn theme(&self) -> Theme {
        self.theme
    }

    /// Sets the keys the screen answers to.
    #[must_use]
    pub fn with_keymap(mut self, keymap: Keymap) -> Self {
        self.keymap = keymap;
        self
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub(crate) fn keymap_mut(&mut self) -> &mut Keymap {
        &mut self.keymap
    }

    /// Whether the help bar shows the keys under the input.
    pub fn shows_help(&self) -> bool {
        self.help
    }

    /// Whether the side panel shows: as the user set it, else from 180 columns on.
    pub fn shows_side(&self) -> bool {
        self.side
            .unwrap_or(self.width >= crate::side_panel::OPEN_FROM)
    }

    /// The width of the terminal, for the frame about to be drawn.
    pub(crate) fn set_width(&mut self, width: u16) {
        self.width = width;
    }

    /// Whether a draft waits aside (Ctrl+S).
    pub fn has_stash(&self) -> bool {
        self.stash.is_some()
    }

    /// Gives `!` a shell to run the user's commands with.
    #[must_use]
    pub fn with_shell(mut self, shell: Arc<dyn Shell>) -> Self {
        self.shell = Some(shell);
        self
    }

    /// The `color` of each agent's definition, by agent: their names show in it in the team and
    /// the narrative.
    #[must_use]
    pub fn with_agent_colors(mut self, colors: &[(String, String)]) -> Self {
        self.conversation.set_agent_colors(colors);
        self
    }

    /// Gives `/name` the skills and commands of the session.
    #[must_use]
    pub fn with_commands(mut self, commands: Arc<dyn SlashCommands>) -> Self {
        self.commands = Some(commands);
        self
    }

    /// Whether `name` is a skill or command of the session.
    pub(crate) fn knows_command(&self, name: &str) -> bool {
        self.commands
            .as_ref()
            .is_some_and(|commands| commands.knows(name))
    }

    /// Gives `/login` and `/logout` the logins of the host.
    #[must_use]
    pub fn with_login(mut self, login: Arc<dyn Login>) -> Self {
        self.login = Some(login);
        self
    }

    /// Gives `/mcp` the MCP servers of the host.
    pub fn with_mcp(mut self, mcp: Arc<dyn McpServers>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    pub(crate) fn mcp(&self) -> Option<Arc<dyn McpServers>> {
        self.mcp.clone()
    }

    pub(crate) fn login(&self) -> Option<Arc<dyn Login>> {
        self.login.clone()
    }

    /// Starts a login as `/login` does: the URL, then the code is awaited.
    pub(crate) fn begin_login(&mut self) {
        let Some(login) = self.login() else {
            self.notice(Level::Warning, "/login is not available in this session.");
            return;
        };
        match login.begin() {
            Ok(url) => {
                self.notice(
                    Level::Info,
                    format!(
                        "Open this URL in your browser and authorize access, then paste the code \
                         here:\n{url}"
                    ),
                );
                self.await_login_code();
            }
            Err(message) => self.notice(Level::Error, format!("/login failed: {message}")),
        }
    }

    /// The next line that is no command is the code of the login `/login` began.
    pub(crate) fn await_login_code(&mut self) {
        self.awaiting_code = true;
    }

    /// Has `command` draw the left of the status row while no turn runs.
    #[must_use]
    pub fn with_status_command(mut self, command: StatusCommand) -> Self {
        self.status_line = StatusLine::with_command(command);
        self
    }

    /// Starts with the vim mode of the input on (`editorMode: "vim"`), its indicator hidden when
    /// `hide_indicator` (`hideVimModeIndicator`).
    #[must_use]
    pub fn with_vim(mut self, on: bool, hide_indicator: bool) -> Self {
        self.vim = on.then(Vim::default);
        self.hide_vim_indicator = hide_indicator;
        self
    }

    /// The mode of the input, when the vim mode is on.
    pub(crate) fn vim_mode(&self) -> Option<VimMode> {
        self.vim.as_ref().map(Vim::mode)
    }

    /// `-- INSERT --` or `-- VISUAL --`, under the input.
    pub(crate) fn vim_indicator(&self) -> Option<String> {
        if self.hide_vim_indicator {
            return None;
        }
        self.vim_mode()?.indicator()
    }

    /// The selection of the visual mode, in characters of the input.
    pub(crate) fn vim_selection(&self) -> Option<(usize, usize)> {
        self.vim.as_ref()?.selection(&self.composer)
    }

    /// `/vim`: the vim mode goes on or off, and the user's `editorMode` keeps it for the next
    /// sessions when the settings can be written. Returns whether it is on.
    pub(crate) fn toggle_vim(&mut self) -> bool {
        let on = self.vim.is_none();
        self.vim = on.then(|| {
            let mut vim = Vim::default();
            vim.reset();
            vim
        });
        if let Some((store, _)) = &self.settings {
            let mode = if on { "vim" } else { "normal" };
            if let Err(error) = store.set("editorMode", mode, &tmrw_config::Scope::User) {
                self.notice(Level::Warning, format!("editorMode not saved: {error}"));
            }
        }
        on
    }

    /// What the user's status line printed last, if there is one.
    pub(crate) fn status_text(&self) -> Option<&Styled> {
        self.status_line.text()
    }

    /// The status command to start with the session it must describe, once.
    pub(crate) fn take_status_request(&mut self) -> Option<(Arc<StatusCommand>, String)> {
        let command = self.status_line.take_request()?;
        let output_style = self.output_style();
        let payload = Snapshot {
            session_id: &self.header.session_id,
            cwd: &self.header.cwd,
            model: &self.header.model,
            permission_mode: &self.header.permission_mode,
            cost_usd: self.cost,
            duration: self.since.elapsed(),
            input_tokens: self.totals.input_tokens,
            output_tokens: self.totals.output_tokens,
            context: self.context,
            vim: self.vim_mode().map(VimMode::name),
            output_style: &output_style,
        }
        .to_json();
        Some((command, payload))
    }

    /// The `outputStyle` the settings choose, `default` when none does.
    fn output_style(&self) -> String {
        self.settings
            .as_ref()
            .and_then(|(store, _)| store.get("outputStyle", None).ok())
            .and_then(|effective| {
                effective
                    .value()
                    .and_then(|v| v.as_str().map(str::to_owned))
            })
            .unwrap_or_else(|| "default".to_owned())
    }

    /// Every how long the status command runs again on its own (`refreshInterval`).
    pub(crate) fn status_refresh(&self) -> Option<std::time::Duration> {
        self.status_line.refresh()
    }

    /// Spaces before what the status command printed (`padding`).
    pub(crate) fn status_padding(&self) -> usize {
        self.status_line.padding()
    }

    /// The `refreshInterval` of the status command elapsed: it runs again.
    pub(crate) fn refresh_status(&mut self) {
        self.status_line.invalidate();
    }

    /// The status command printed `text`.
    pub(crate) fn finish_status(&mut self, text: Option<Styled>) {
        self.status_line.finish(text);
    }

    /// The command to run for a `!` line, once, with what runs it.
    pub(crate) fn take_shell(&mut self) -> Option<(String, Arc<dyn Shell>)> {
        let shell = self.shell.clone()?;
        self.shell_run.take_start().map(|command| (command, shell))
    }

    /// Whether the user interrupted the command that runs, once: the loop drops its task.
    pub(crate) fn take_shell_abort(&mut self) -> bool {
        self.shell_run.take_abort()
    }

    /// The command came to `output`: the screen shows it, and the model hears of it with the next
    /// prompt. An output that comes after the user interrupted the command is dropped.
    pub(crate) fn finish_shell(&mut self, output: ShellOutput) {
        let Some(command) = self.shell_run.finish() else {
            return;
        };
        self.tell_model(shell::note(&command, &output));
        self.conversation.finish_command(output);
    }

    /// The language of the words of the screen: the `lang` setting, else the locale.
    #[must_use]
    pub fn with_lang(mut self, lang: Lang) -> Self {
        self.lang = lang;
        self
    }

    /// Whether the small model suggests the next prompt (`promptSuggestionEnabled`).
    #[must_use]
    pub fn with_prompt_suggestion(mut self, enabled: bool) -> Self {
        self.suggesting = enabled;
        self
    }

    /// Whether a recap greets the person who comes back after an absence
    /// (`awaySummaryEnabled`, on by default).
    #[must_use]
    pub fn with_away_recap(mut self, enabled: bool) -> Self {
        self.away.set_enabled(enabled);
        self
    }

    /// `/focus`: only the prompts, the answers and the recaps show, or everything again.
    pub(crate) fn set_focus(&mut self, on: bool) {
        self.conversation.set_focus(on);
        self.lines = LineCache::default();
    }

    /// Keeps what the person added to `/rewind`, for the model to read after it.
    pub(crate) fn add_rewind_context(&mut self, context: &str) {
        self.rewind_context = Some(context.trim().to_owned()).filter(|text| !text.is_empty());
    }

    /// Keeps the mode `/rewind` puts back with the conversation.
    pub(crate) fn set_rewind_mode(&mut self, mode: Option<String>) {
        self.rewind_mode = mode;
    }

    /// Puts back the mode kept by [`Self::set_rewind_mode`], once.
    pub(crate) fn set_rewind_back(&mut self, back: Option<usize>) {
        self.rewind_back = back;
    }

    /// The screen drops the turns the `/rewind` took out of the conversation.
    pub(crate) fn cut_rewound(&mut self) {
        if let Some(back) = self.rewind_back.take()
            && self.conversation.cut_before_prompt(back)
        {
            self.lines = LineCache::default();
            self.viewport = Viewport::default();
        }
    }

    pub(crate) fn restore_rewind_mode(&mut self) {
        let (Some(name), Some(control)) = (self.rewind_mode.take(), &self.control) else {
            return;
        };
        let mode = control.restore_mode(&name);
        if mode != self.header.permission_mode {
            self.header.permission_mode = mode;
            self.status_line.invalidate();
        }
    }

    /// What the person added to the `/rewind` that just ran, once.
    pub(crate) fn take_rewind_context(&mut self) -> Option<String> {
        self.rewind_context.take()
    }

    /// The name or title of the session, when it has one.
    pub(crate) fn session_name(&self) -> Option<&str> {
        self.session_name.as_deref()
    }

    /// Reads the title of the session from the host again: a rename, or the small model's title.
    pub(crate) fn refresh_session_name(&mut self) {
        self.session_name = self
            .host
            .as_ref()
            .and_then(|host| host.title(&self.header.session_id));
    }

    pub(crate) fn set_raw(&mut self, on: bool) {
        self.conversation.set_raw(on);
        self.lines = LineCache::default();
    }

    /// Tests that count the entries of a first prompt start with the depth already chosen, so its
    /// announcement does not join the conversation.
    #[cfg(test)]
    pub(crate) fn with_depth(mut self, depth: tmrw_core::Depth) -> Self {
        self.depth = Some(depth);
        self
    }

    /// `/depth`: switches between direct and autonomous, and says which one stands.
    /// Meta+A: cuts the backlog pilot of the project, or restarts it.
    fn toggle_pilot(&mut self) {
        let Some(host) = self.host() else {
            self.notice(
                Level::Warning,
                "The pilot is not available in this session.",
            );
            return;
        };
        match host.pilot_switch() {
            Ok(pilot) => self.notice(Level::Info, pilot.line()),
            Err(message) => self.notice(Level::Error, format!("Pilot: {message}")),
        }
    }

    /// « go »: the next item of the backlog of the project starts.
    fn go(&mut self) {
        let Some(host) = self.host() else {
            return;
        };
        match host.pilot_next() {
            Ok(pilot) => self.notice(
                Level::Info,
                format!("Go: the next item of {} starts", pilot.project),
            ),
            Err(message) => self.notice(Level::Warning, format!("Go: {message}")),
        }
    }

    pub(crate) fn toggle_depth(&mut self) {
        let depth = self.depth.unwrap_or(tmrw_core::Depth::Direct).toggled();
        self.depth = Some(depth);
        self.notice(Level::Info, crate::words::keys::depth(self.lang, depth));
    }

    /// `/recap`: asks the core for the recap of the session now.
    pub(crate) fn ask_recap(&mut self) {
        self.away.recapped(self.conversation.turn_count());
        self.ask(Command::Recap { away: false });
    }

    /// Gives `/config` the settings files to work on, and the language of their labels.
    #[must_use]
    pub fn with_settings(mut self, settings: Arc<SettingsStore>, lang: Lang) -> Self {
        self.lang = lang;
        self.settings = Some((settings, lang));
        self
    }

    pub(crate) fn config_panel(&self) -> Option<&ConfigPanel> {
        self.config.as_ref()
    }

    /// Opens with the screen of the first launch: the machine of `report` and what is proposed
    /// for it. Accepting it closes it; adjusting goes on to `/config`.
    #[must_use]
    pub fn with_welcome(mut self, report: &Report<'_>) -> Self {
        self.welcome = Some(WelcomePanel::new(report));
        self
    }

    /// The screen of the first launch also offers what `host` finds to import, and the login
    /// when no account is found (decision L13-4): one screen, all checked, Enter.
    #[must_use]
    pub fn with_onboarding(mut self, host: Arc<dyn crate::onboarding::Onboarding>) -> Self {
        self.welcome = self.welcome.take().map(|panel| panel.with_onboarding(host));
        self
    }

    /// A line over the input offers to install the service; `i` then Enter installs it, `n`
    /// then Enter declines, and nothing waits on the answer.
    #[must_use]
    pub fn with_service_offer(mut self, offer: Arc<dyn crate::host::ServiceOffer>) -> Self {
        self.service_offer = Some(offer);
        self
    }

    /// Whether the offer of the service shows over the input.
    pub(crate) fn offers_service(&self) -> bool {
        self.service_offer.is_some()
    }

    pub(crate) fn welcome_panel(&self) -> Option<&WelcomePanel> {
        self.welcome.as_ref()
    }

    /// Puts the settings over the conversation.
    pub(crate) fn open_config(&mut self) {
        let Some((settings, lang)) = &self.settings else {
            self.notice(Level::Warning, "/config is not available in this session.");
            return;
        };
        match ConfigPanel::open(settings.clone(), *lang) {
            Ok(panel) => self.config = Some(panel),
            Err(message) => self.notice(Level::Error, format!("/config failed: {message}")),
        }
    }

    /// `/config key=value` saves a setting without the panel; `/config key` says what it is.
    pub(crate) fn config_line(&mut self, args: &str) {
        let Some((settings, _)) = &self.settings else {
            self.notice(Level::Warning, "/config is not available in this session.");
            return;
        };
        let (key, value) = match args.split_once('=') {
            Some((key, value)) => (key.trim(), Some(value.trim())),
            None => (args.trim(), None),
        };
        let effective = match settings.get(key, None) {
            Ok(effective) => effective,
            Err(error) => return self.notice(Level::Error, format!("/config: {error}")),
        };
        let Some(value) = value else {
            return self.notice(Level::Info, format!("{key} = {}", effective.shown()));
        };
        let setting = effective.setting();
        let scope = [
            effective.decided_by().cloned(),
            Some(Scope::User),
            Some(Scope::Project),
        ]
        .into_iter()
        .flatten()
        .find(|scope| !matches!(scope, Scope::Objective(_)) && setting.allows(scope));
        let Some(scope) = scope else {
            return self.notice(Level::Error, format!("/config: {key} cannot be set here."));
        };
        let text = match settings.set(key, value, &scope) {
            Ok(()) => (
                Level::Info,
                format!(
                    "{key} set in {scope}: {}",
                    settings.file_of(&scope).display()
                ),
            ),
            Err(error) => (Level::Error, format!("/config: {error}")),
        };
        self.notice(text.0, text.1);
    }

    /// `/debug-config`: the files of each scope, and the settings each one decides.
    pub(crate) fn debug_config(&mut self) {
        let Some((settings, _)) = &self.settings else {
            self.notice(
                Level::Warning,
                "/debug-config is not available in this session.",
            );
            return;
        };
        let all = match settings.list(None) {
            Ok(all) => all,
            Err(error) => return self.notice(Level::Error, format!("/debug-config: {error}")),
        };
        let mut text = String::new();
        for scope in [Scope::User, Scope::Project] {
            let file = settings.file_of(&scope);
            let found = if file.exists() { "found" } else { "not found" };
            text.push_str(&format!("{scope}: {} ({found})\n", file.display()));
            for effective in all.iter().flat_map(|(_, list)| list) {
                if effective.decided_by() == Some(&scope) {
                    text.push_str(&format!(
                        "  {} = {}\n",
                        effective.setting().key(),
                        effective.shown()
                    ));
                }
            }
        }
        text.push_str("Every other setting has its default.");
        self.notice(Level::Info, text);
    }

    /// `/experimental`: the switches of the advanced group, off unless a file turns them on;
    /// `/experimental key=value` saves one like `/config`.
    pub(crate) fn experimental(&mut self, args: &str) {
        if !args.is_empty() {
            return self.config_line(args);
        }
        let Some((settings, _)) = &self.settings else {
            self.notice(
                Level::Warning,
                "/experimental is not available in this session.",
            );
            return;
        };
        let all = match settings.list(None) {
            Ok(all) => all,
            Err(error) => return self.notice(Level::Error, format!("/experimental: {error}")),
        };
        let lines: Vec<String> = all
            .iter()
            .filter(|(group, _)| *group == tmrw_config::Group::Advanced)
            .flat_map(|(_, list)| list)
            .filter(|effective| {
                matches!(effective.setting().kind(), tmrw_config::Kind::Bool { .. })
            })
            .map(|effective| format!("{} = {}", effective.setting().key(), effective.shown()))
            .collect();
        let text = if lines.is_empty() {
            "No experimental switch.".to_owned()
        } else {
            format!(
                "{}\n/experimental key=on|off turns one on or off.",
                lines.join("\n")
            )
        };
        self.notice(Level::Info, text);
    }

    /// `/warnings`: the warnings and errors of this session, which scrolled away.
    pub(crate) fn warnings(&mut self) {
        let text = self.conversation.warnings();
        if text.is_empty() {
            self.notice(Level::Info, "No warnings in this session.");
        } else {
            self.notice(Level::Info, text);
        }
    }

    /// Shows the next wakeup of the session in the status row.
    #[must_use]
    pub fn with_wakeups(mut self, wakeups: Arc<dyn crate::host::Wakeups>) -> Self {
        self.wakeups = Some(wakeups);
        self
    }

    /// When the session wakes by itself, in Unix seconds.
    pub fn next_wakeup(&self) -> Option<u64> {
        self.wakeups.as_ref()?.next()
    }

    /// Shows the account of the session, what its windows leave and the hour of the reopening
    /// in the status row.
    #[must_use]
    pub fn with_accounting(mut self, accounting: Arc<dyn crate::host::Accounting>) -> Self {
        self.accounting = Some(accounting);
        self
    }

    /// The account of the session and what its windows leave.
    pub fn standing(&self) -> Option<crate::host::Standing> {
        self.accounting.as_ref()?.standing()
    }

    /// Gives `/clear`, `/model` and `/resume` a host to open sessions with.
    #[must_use]
    pub fn with_host(mut self, host: Arc<dyn SessionHost>) -> Self {
        // A list the journal cannot give is no reason to stop: the welcome goes without it.
        self.resume_point = host
            .sessions()
            .ok()
            .and_then(|sessions| ResumePoint::new(sessions, &self.header.session_id));
        self.day = host.activity_since(crate::narration::now_ms() - 86_400_000);
        // The input left unsent in this project, by a crash or a switch, comes back.
        if self.composer.is_empty()
            && let Some(draft) = host.draft()
        {
            self.composer.paste(&draft);
            self.saved_draft = draft;
        }
        self.host = Some(host);
        self.conversation.set_evicting(true);
        self.context.set_window(self.window());
        self
    }

    /// The keys of what the last interruption left to choose, while they hold: the input is
    /// empty or holds only the letter of a choice, and nothing runs or asks.
    pub(crate) fn interruption_keys(&self) -> Option<&str> {
        let choices = self.interruption()?;
        let shown = match self.composer.single() {
            Some(key) => choices.offers(key),
            None => self.composer.is_empty(),
        };
        self.interrupted
            .as_ref()
            .filter(|_| shown)
            .map(|(_, keys)| keys.as_str())
    }

    /// What the last interruption left to choose, while nothing runs or asks.
    fn interruption(&self) -> Option<Choices> {
        self.interrupted
            .as_ref()
            .filter(|_| !self.is_running() && !self.dialog.is_open() && self.preparing.is_none())
            .map(|(choices, _)| *choices)
    }

    /// What the last interruption leaves to choose is now `choices`.
    fn offer(&mut self, choices: Choices) {
        let keys = words::interruption::keys(self.lang(), choices.undo(), choices.stop());
        self.interrupted = Some((choices, keys));
    }

    /// Whether Enter resumes a session of the welcome: the list is there and the input empty.
    pub(crate) fn resume_armed(&self) -> bool {
        self.resume_point().is_some() && self.composer.is_empty() && !self.is_running()
    }

    /// The last sessions of the folder while the welcome shows: Enter on an empty input resumes
    /// the one chosen.
    /// The sessions of the folder that moved in the last day, and what they cost.
    pub(crate) fn day(&self) -> Option<(u64, u64)> {
        self.day
    }

    pub(crate) fn resume_point(&self) -> Option<&ResumePoint> {
        self.resume_point
            .as_ref()
            .filter(|_| self.conversation.is_empty())
    }

    /// Gives `@` the files of the project to offer.
    #[must_use]
    pub fn with_files(mut self, files: FileIndex) -> Self {
        self.files = Some(files);
        self
    }

    /// Opens the list of the project's sessions to resume, filtered by `search`, as `tmrw -r`
    /// does without a known session. Needs the host: call it after [`Self::with_host`].
    pub fn with_session_picker(mut self, search: &str) -> Self {
        slash::pick_session(&mut self, search);
        self
    }

    pub fn host(&self) -> Option<Arc<dyn SessionHost>> {
        self.host.clone()
    }

    /// The id of the session on the screen.
    pub(crate) fn session_id(&self) -> &str {
        &self.header.session_id
    }

    /// Asks to go to another session; the loop of the screen does it.
    pub(crate) fn request(&mut self, switch: Switch) {
        self.switch = Some(switch);
    }

    /// `/rewind` cut the conversation before `prompt`: it comes back to the input, unless the
    /// person typed something meanwhile.
    pub(crate) fn take_back_prompt(&mut self, prompt: &str) {
        if self.composer.is_empty() {
            self.composer.paste(prompt);
        }
    }

    /// The session `/clear` opens next gets `name`, unless it is empty.
    pub(crate) fn name_next_session(&mut self, name: &str) {
        self.next_name = Some(name.trim().to_owned()).filter(|name| !name.is_empty());
    }

    /// The session the user asked to go to, once.
    pub fn take_switch(&mut self) -> Option<Switch> {
        self.switch.take()
    }

    /// Whether a command that changes session or model cannot go on, and says why.
    pub(crate) fn refuses_to_switch(&mut self, command: &str) -> bool {
        if self.is_running() {
            self.notice(
                Level::Warning,
                format!("A turn is running: wait for it, or press Esc, before {command}."),
            );
            return true;
        }
        if let Some(busy) = self.busy {
            self.notice(
                Level::Warning,
                format!(
                    "{} is still running: wait for it before {command}.",
                    busy.name()
                ),
            );
            return true;
        }
        if self.shell_run.is_busy() {
            self.notice(
                Level::Warning,
                format!(
                    "A ! command is still running: wait for it, or press Esc, before {command}."
                ),
            );
            return true;
        }
        if self.host.is_none() {
            self.notice(
                Level::Warning,
                format!("{command} is not available in this session."),
            );
            return true;
        }
        false
    }

    /// Asks `request` of the core's snapshots; the screen waits for the answer
    /// ([`Self::on_event`]) before it sends a prompt. One at a time.
    pub(crate) fn ask_files(&mut self, request: FilesRequest) {
        if let Some(busy) = self.busy {
            self.notice(
                Level::Warning,
                format!("{} is still running: wait for it.", busy.name()),
            );
            return;
        }
        self.busy = Some(request);
        self.ask(request.command());
    }

    pub(crate) fn picker(&self) -> Option<&Picker> {
        self.picker.as_ref()
    }

    pub(crate) fn picker_mut(&mut self) -> Option<&mut Picker> {
        self.picker.as_mut()
    }

    pub(crate) fn skills_panel(&self) -> Option<&SkillsPanel> {
        self.skills_panel.as_ref()
    }

    pub(crate) fn skills_panel_mut(&mut self) -> Option<&mut SkillsPanel> {
        self.skills_panel.as_mut()
    }

    pub(crate) fn agents_panel(&self) -> Option<&AgentsPanel> {
        self.agents_panel.as_ref()
    }

    pub(crate) fn memory_panel(&self) -> Option<&MemoryPanel> {
        self.memory_panel.as_ref()
    }

    pub(crate) fn permissions_panel(&self) -> Option<&PermissionsPanel> {
        self.permissions_panel.as_ref()
    }

    /// Opens the `/permissions` dialog, when the host has one; `false` leaves the command to
    /// the host's text.
    fn open_permissions(&mut self) -> bool {
        let Some(dialog) = self
            .commands
            .as_ref()
            .and_then(|commands| commands.permissions_dialog())
        else {
            return false;
        };
        self.composer.take();
        self.permissions_panel = Some(PermissionsPanel::new(dialog, self.is_running()));
        self.suggestions = None;
        true
    }

    /// The keys of the `/permissions` dialog. Closing it with blocked calls approved grants
    /// them; retried while no turn runs, the model is told at once in a turn of its own.
    fn read_permissions(&mut self, action: &Action) -> bool {
        if matches!(action, Action::Quit | Action::EndOfInput) {
            return false;
        }
        let Some(panel) = self.permissions_panel.as_mut() else {
            return false;
        };
        let outcome = panel.handle(action);
        let Some(commands) = self.commands.clone() else {
            self.permissions_panel = None;
            return true;
        };
        match outcome {
            PermissionsOutcome::Stay => {}
            PermissionsOutcome::Add(kind, rule, place) => {
                let text = commands.add_permission_rule(kind, &rule, place);
                self.refresh_permissions(text);
            }
            PermissionsOutcome::Remove(rule) => {
                let text = commands.remove_permission_rule(&rule);
                self.refresh_permissions(text);
            }
            PermissionsOutcome::Close { approved, retry } => {
                self.permissions_panel = None;
                let now = retry && !self.is_running();
                let Some((calls, told)) = (!approved.is_empty())
                    .then(|| commands.approve_blocked(&approved, now))
                    .flatten()
                else {
                    self.notice(Level::Info, "Permissions dialog dismissed");
                    return true;
                };
                let them = if calls.len() == 1 { "it" } else { "them" };
                let heard = match now {
                    true => "Told Claude it may retry",
                    false => "At your next prompt, Claude will be told it may retry",
                };
                self.notice(
                    Level::Info,
                    format!(
                        "{heard} {}. Auto mode checks {them} again; this adds no rule.",
                        calls.join(", ")
                    ),
                );
                if now {
                    self.ask(Command::Enqueue {
                        text: "/permissions".to_owned(),
                        images: Vec::new(),
                        after_turn: false,
                        prepared: Some(told),
                        now: false,
                    });
                }
            }
        }
        true
    }

    /// A rule was added or removed: the person is told, and the dialog shows the rules again.
    fn refresh_permissions(&mut self, text: String) {
        self.notice(Level::Info, text);
        let dialog = self
            .commands
            .as_ref()
            .and_then(|commands| commands.permissions_dialog());
        match (dialog, self.permissions_panel.as_mut()) {
            (Some(dialog), Some(panel)) => panel.refresh(dialog),
            _ => self.permissions_panel = None,
        }
    }

    /// `/memory` with a host that has the dialog: it opens. `false` leaves `/memory` to the
    /// host's text.
    fn open_memory(&mut self) -> bool {
        let Some(dialog) = self
            .commands
            .as_ref()
            .and_then(|commands| commands.memory_dialog())
        else {
            return false;
        };
        self.composer.take();
        self.memory_panel = Some(MemoryPanel::new(dialog));
        self.suggestions = None;
        true
    }

    /// The keys of the `/memory` dialog: Enter turns the auto memory on or off, opens a file in
    /// the editor or a folder with the opener of the system; Esc closes.
    fn read_memory(&mut self, action: &Action) -> bool {
        let Some(panel) = self.memory_panel.as_mut() else {
            return false;
        };
        let outcome = match action {
            Action::Quit | Action::EndOfInput => return false,
            Action::Up | Action::ScrollUp(_) | Action::PageUp => {
                panel.up();
                MemoryOutcome::Stay
            }
            Action::Down | Action::ScrollDown(_) | Action::PageDown => {
                panel.down();
                MemoryOutcome::Stay
            }
            Action::Submit | Action::Insert(' ') => panel.enter(),
            Action::Interrupt => MemoryOutcome::Close,
            _ => MemoryOutcome::Stay,
        };
        match outcome {
            MemoryOutcome::Stay => {}
            MemoryOutcome::Close => {
                self.memory_panel = None;
                self.notice(Level::Info, "Memory dialog dismissed");
            }
            MemoryOutcome::Toggle(on) => {
                let saved = self
                    .commands
                    .as_ref()
                    .map(|commands| commands.set_auto_memory(on));
                match saved {
                    Some(Ok(())) => {
                        if let Some(panel) = self.memory_panel.as_mut() {
                            panel.toggled(on);
                        }
                    }
                    Some(Err(error)) => {
                        self.notice(Level::Error, format!("Auto-memory not saved: {error}"));
                    }
                    None => {}
                }
            }
            MemoryOutcome::ToggleDream(on) => {
                let saved = self
                    .commands
                    .as_ref()
                    .map(|commands| commands.set_auto_dream(on));
                match saved {
                    Some(Ok(())) => {
                        if let Some(panel) = self.memory_panel.as_mut() {
                            panel.dream_toggled(on);
                        }
                    }
                    Some(Err(error)) => {
                        self.notice(Level::Error, format!("Auto-dream not saved: {error}"));
                    }
                    None => {}
                }
            }
            MemoryOutcome::Edit(file) => {
                self.memory_panel = None;
                if !file.exists() {
                    let created = file
                        .parent()
                        .map_or(Ok(()), std::fs::create_dir_all)
                        .and_then(|()| std::fs::write(&file, ""));
                    if let Err(error) = created {
                        self.notice(
                            Level::Error,
                            format!("Cannot create {}: {error}", file.display()),
                        );
                        return true;
                    }
                }
                self.notice(
                    Level::Info,
                    format!("Opened memory file at {}", file.display()),
                );
                self.open_in_editor(&file);
            }
            MemoryOutcome::Open(dir) => {
                let _ = std::fs::create_dir_all(&dir);
                if let Err(error) = open_with_system(&dir) {
                    self.notice(
                        Level::Error,
                        format!("Cannot open {}: {error}", dir.display()),
                    );
                }
            }
        }
        true
    }

    /// `/agents` with a host that has the dialog: it opens. `false` leaves `/agents` to the
    /// host's text.
    pub(crate) fn open_agents(&mut self) -> bool {
        let Some(rows) = self
            .commands
            .as_ref()
            .and_then(|commands| commands.agent_rows())
        else {
            return false;
        };
        self.composer.take();
        self.agents_panel = Some(AgentsPanel::new(rows));
        self.suggestions = None;
        true
    }

    /// The keys of the `/agents` dialog. A generated agent is a prompt to the model.
    fn read_agents(&mut self, action: &Action) -> Read {
        let Some(panel) = self.agents_panel.as_mut() else {
            return Read::Passed;
        };
        let key = match action {
            Action::Quit | Action::EndOfInput => return Read::Passed,
            Action::Insert(ch) => AgentsKey::Char(*ch),
            Action::Paste(text) => {
                text.chars().for_each(|ch| {
                    panel.handle(AgentsKey::Char(ch));
                });
                return Read::Taken(None);
            }
            Action::Backspace => AgentsKey::Backspace,
            Action::Up | Action::ScrollUp(_) | Action::PageUp => AgentsKey::Up,
            Action::Down | Action::ScrollDown(_) | Action::PageDown => AgentsKey::Down,
            Action::Submit => AgentsKey::Enter,
            Action::Interrupt => AgentsKey::Back,
            _ => return Read::Taken(None),
        };
        match panel.handle(key) {
            AgentsOutcome::Stay => {}
            AgentsOutcome::Close => {
                self.agents_panel = None;
                self.notice(Level::Info, "Agents dialog dismissed");
            }
            AgentsOutcome::View(row) => self.show(Pager::new(row.name.clone(), &row.page())),
            AgentsOutcome::Edit(file) => self.open_in_editor(&file),
            AgentsOutcome::Delete(name) => {
                let deleted = self.commands.as_ref().map(|commands| {
                    commands
                        .delete_agent(&name)
                        .map(|()| commands.agent_rows().unwrap_or_default())
                });
                match deleted {
                    Some(Ok(rows)) => {
                        if let Some(panel) = self.agents_panel.as_mut() {
                            panel.refresh(rows);
                        }
                        self.notice(Level::Info, format!("Deleted agent: {name}"));
                    }
                    Some(Err(error)) => {
                        if let Some(panel) = self.agents_panel.as_mut() {
                            panel.fail(format!("Failed to delete agent: {error}"));
                        }
                    }
                    None => {}
                }
            }
            AgentsOutcome::Create(draft) => {
                let created = self.commands.as_ref().map(|commands| {
                    commands
                        .create_agent(&draft)
                        .map(|file| (file, commands.agent_rows().unwrap_or_default()))
                });
                match created {
                    Some(Ok((file, rows))) => {
                        if let Some(panel) = self.agents_panel.as_mut() {
                            panel.refresh(rows);
                        }
                        self.notice(Level::Info, format!("Created agent: {}", draft.name));
                        self.open_in_editor(&file);
                    }
                    Some(Err(error)) => {
                        if let Some(panel) = self.agents_panel.as_mut() {
                            panel.fail(format!("Failed to save agent: {error}"));
                        }
                    }
                    None => {}
                }
            }
            AgentsOutcome::Generate {
                personal,
                description,
            } => {
                let dir = self
                    .commands
                    .as_ref()
                    .and_then(|commands| commands.agents_dir(personal));
                self.agents_panel = None;
                let Some(dir) = dir else {
                    self.notice(Level::Error, "No folder to write the agent in");
                    return Read::Taken(None);
                };
                return Read::Taken(self.send(generation_prompt(&dir, &description)));
            }
        }
        Read::Taken(None)
    }

    /// `/skills` with a host that has the dialog: it opens, or says how to make a skill when
    /// there is none, as Claude Code 2.1.330 does. `false` leaves `/skills` to the host's text.
    fn open_skills(&mut self) -> bool {
        let Some(rows) = self
            .commands
            .as_ref()
            .and_then(|commands| commands.skill_rows())
        else {
            return false;
        };
        self.composer.take();
        if rows.is_empty() {
            self.notice(
                Level::Info,
                "No skills yet\nCreate skills in .claude/skills/ or ~/.claude/skills/",
            );
            return true;
        }
        self.skills_panel = Some(SkillsPanel::new(rows));
        self.suggestions = None;
        true
    }

    /// The keys of the `/skills` dialog: typing narrows it, ←→ change the visibility of the
    /// skill under the cursor, Enter saves and closes, Esc closes without saving.
    fn read_skills(&mut self, action: &Action) -> bool {
        let Some(panel) = self.skills_panel.as_mut() else {
            return false;
        };
        match action {
            Action::Quit | Action::EndOfInput => return false,
            Action::Insert(ch) => panel.type_char(*ch),
            Action::Paste(text) => text.chars().for_each(|ch| panel.type_char(ch)),
            Action::Backspace => panel.backspace(),
            Action::Up | Action::ScrollUp(_) | Action::PageUp => panel.up(),
            Action::Down | Action::ScrollDown(_) | Action::PageDown => panel.down(),
            Action::Right | Action::Complete => panel.cycle(true),
            Action::Left => panel.cycle(false),
            Action::Interrupt => {
                self.skills_panel = None;
                self.notice(Level::Info, "Skills dialog dismissed");
            }
            Action::Submit => {
                let changes = panel.changes();
                self.skills_panel = None;
                if changes.is_empty() {
                    self.notice(Level::Info, "No changes");
                    return true;
                }
                let saved = self
                    .commands
                    .as_ref()
                    .map(|commands| commands.save_visibility(&changes));
                match saved {
                    Some(Ok(())) => {
                        let list = changes
                            .iter()
                            .map(|(name, shown)| format!("{name}: {}", shown.name()))
                            .collect::<Vec<_>>()
                            .join(", ");
                        self.notice(
                            Level::Info,
                            format!("Updated skill visibility in this project ({list})"),
                        );
                    }
                    Some(Err(error)) => {
                        self.notice(
                            Level::Error,
                            format!("Couldn't save skill settings: {error}"),
                        );
                    }
                    None => {}
                }
            }
            _ => {}
        }
        true
    }

    /// Puts `picker` over the conversation: the keys go to it until it is closed.
    pub(crate) fn pick(&mut self, picker: Picker) {
        self.picker = Some(picker);
        self.suggestions = None;
    }

    pub(crate) fn suggestions(&self) -> Option<&Suggestions> {
        self.suggestions.as_ref()
    }

    /// The user leaves.
    pub(crate) fn leave(&mut self) {
        self.quit = true;
    }

    /// The user leaves and `exit` says what becomes of the session.
    pub(crate) fn leave_with(&mut self, exit: Exit) {
        self.exit = exit;
        self.quit = true;
    }

    pub(crate) fn leave_for(&mut self, host: &str) {
        self.teleport = Some(host.to_owned());
        self.leave_with(Exit::Teleport);
    }

    pub fn teleport_host(&self) -> Option<&str> {
        self.teleport.as_deref()
    }

    pub fn exit(&self) -> Exit {
        self.exit
    }

    /// Whether a turn, a task, a subagent or a plan step is still at work: what leaving would cut.
    pub fn has_work(&self) -> bool {
        self.is_running()
            || self.tasks.running().next().is_some()
            || self
                .conversation()
                .recap()
                .is_some_and(|recap| !recap.agents.is_empty())
    }

    /// The host opened the session `switch` led to: the screen is now that session's.
    pub fn enter(&mut self, switch: &Switch, header: Header, past: &[Message]) {
        match switch {
            Switch::Model(_)
            | Switch::Picked(_)
            | Switch::Sdk(_)
            | Switch::Confirmed(_)
            | Switch::Routed(_) => {
                self.conversation.use_model(&header.model);
                let notice = match switch {
                    Switch::Routed(_) => format!(
                        "Router: {}, at this frontier (cold cache), cheaper for the odds it has.",
                        header.model
                    ),
                    _ => format!("Model: {}, from the next turn on.", header.model),
                };
                self.notice(Level::Info, notice);
                self.header = header;
                if let Some(effort) = self.effort_after_switch.take()
                    && Some(effort) != self.header.effort
                {
                    self.set_effort(effort);
                }
                self.context.set_window(self.window());
                self.status_line.invalidate();
            }
            Switch::New | Switch::Resume(_) | Switch::Branch(_) => {
                self.conversation = Conversation::new(&header.model);
                self.lines = LineCache::default();
                self.viewport = Viewport::default();
                self.totals = Usage::default();
                self.cost = Some(0.0);
                self.turn_started = None;
                self.hint = None;
                self.stopped = false;
                self.pager = None;
                self.notes.clear();
                self.attachments.reset();
                self.context = Context::default();
                self.since = Instant::now();
                self.status_line.reset();
                let note = match switch {
                    Switch::New => format!("New session {}.", header.session_id),
                    Switch::Branch(_) => format!(
                        "Branched into session {}. The original conversation stays in /resume.",
                        header.session_id
                    ),
                    _ => format!("Resumed session {}.", header.session_id),
                };
                self.header = header;
                self.refresh_session_name();
                self.context.set_window(self.window());
                self.tasks = Tasks::default();
                self.tasks.replay(past);
                self.conversation.replay(past);
                self.notice(Level::Info, note);
                if let Some(name) = self.next_name.take()
                    && matches!(switch, Switch::New)
                    && let Some(host) = &self.host
                    && let Err(message) = host.rename(&self.header.session_id, &name)
                {
                    self.notice(
                        Level::Error,
                        format!("/clear could not name the session: {message}"),
                    );
                }
            }
        }
    }

    /// The window of the model of the session, when the host knows it.
    fn window(&self) -> Option<u64> {
        self.host
            .as_ref()
            .and_then(|host| host.context_window(&self.header.model))
    }

    /// The host could not open the session.
    pub fn switch_failed(&mut self, message: &str) {
        self.next_name = None;
        let asked = self.host().and_then(|host| host.take_confirmation());
        let Some(model) = asked else {
            self.notice(Level::Error, message);
            return;
        };
        let reason = message
            .split_once(": ")
            .map_or(message, |(_, reason)| reason)
            .to_owned();
        let items = vec![
            Item::new(
                Picked::ConfirmSwitch(model.clone()),
                format!("Switch to {model}"),
                "",
            ),
            Item::new(Picked::NeverMind, format!("Keep {}", self.header.model), ""),
        ];
        self.pick(
            Picker::new("A PreModelSwitch hook asks to confirm the switch", items)
                .with_note(reason),
        );
    }

    pub(crate) fn pager(&self) -> Option<&Pager> {
        self.pager.as_ref()
    }

    pub(crate) fn pager_mut(&mut self) -> Option<&mut Pager> {
        self.pager.as_mut()
    }

    /// Puts `pager` over the conversation.
    pub(crate) fn show(&mut self, pager: Pager) {
        self.pager = Some(pager);
    }

    /// What a slash command asked of the core, once.
    pub(crate) fn take_asked(&mut self) -> Option<Command> {
        self.asked.take()
    }

    /// Opens `path` in the user's editor.
    pub(crate) fn open_in_editor(&mut self, path: &Path) {
        self.editing = Some(Place::file(&path.to_string_lossy()));
    }

    /// `/compact [instructions]`: the core summarizes the conversation, the spinner says so.
    pub(crate) fn compact(&mut self, instructions: Option<String>) {
        self.turn_started = Some(Instant::now());
        self.conversation.compacting();
        self.viewport.follow();
        self.ask(Command::Compact { instructions });
    }

    /// `/context` or `/context all`: the page that answers shows its sections folded or not.
    pub(crate) fn ask_context(&mut self, all: bool) {
        self.context_all = all;
        self.ask(Command::Context);
    }

    /// Asks `command` of the core: the submission of the slash command that asked returns it.
    pub(crate) fn ask(&mut self, command: Command) {
        self.asked = Some(command);
    }

    /// The session reasons with `effort` from its next call on: the screen shows it, and the core
    /// is asked to change it.
    pub(crate) fn set_effort(&mut self, effort: Effort) {
        self.header.effort = Some(effort);
        self.ask(Command::Effort { effort });
        self.notice(
            Level::Info,
            format!("Effort: {}, from the next call on.", effort.as_str()),
        );
    }

    /// `/effort <level>`: the session reasons with `effort`, and, when `remember`, the level of
    /// the model is written into the user's settings for the sessions to come.
    pub(crate) fn choose_effort(&mut self, effort: Effort, remember: bool) {
        self.set_effort(effort);
        if !remember {
            self.notice(Level::Info, "Effort kept for this session only.");
            return;
        }
        let model = self.header.model.clone();
        if let Some(host) = self.host()
            && let Err(error) = host.remember_effort(&model, Some(effort))
        {
            self.notice(Level::Warning, format!("Effort not saved: {error}"));
        }
    }

    /// What `/fast` chose in this session, if anything.
    pub(crate) fn fast(&self) -> Option<bool> {
        self.fast
    }

    /// The requests go to the fast tier of the provider, or leave it, from the next call on.
    pub(crate) fn set_fast(&mut self, on: bool) {
        self.fast = Some(on);
        self.ask(Command::Fast { on });
    }

    /// `/effort auto`: no level is chosen any more, the table of the core decides each call, and
    /// the settings forget the level of the model.
    pub(crate) fn auto_effort(&mut self) {
        self.header.effort = None;
        self.ask(Command::AutoEffort);
        let model = self.header.model.clone();
        if let Some(host) = self.host()
            && let Err(error) = host.remember_effort(&model, None)
        {
            self.notice(Level::Warning, format!("Effort not saved: {error}"));
        }
        self.notice(
            Level::Info,
            "Effort: auto, each call reasons as its kind of step needs.",
        );
    }

    /// Has the model told `note` with the next prompt.
    pub(crate) fn tell_model(&mut self, note: String) {
        self.notes.push(note);
    }

    /// Where the messages of other sessions held for the user wait for their answer.
    #[must_use]
    pub fn with_inbound(mut self, desk: Option<Arc<tmrw_core::InboundDesk>>) -> Self {
        self.inbound = desk;
        self
    }

    /// Lets the user save the rule of a question and change the permission mode.
    #[must_use]
    pub fn with_control(mut self, control: Arc<dyn PermissionControl>) -> Self {
        self.control = Some(control);
        self.dialog = Dialog::new(true);
        self
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The permission questions waiting for the user.
    /// Lets the question in front take keys at once, as if it had been up for long.
    #[cfg(test)]
    pub(crate) fn settle_dialog(&mut self) {
        self.dialog.settle();
    }

    pub fn dialog(&self) -> &Dialog {
        &self.dialog
    }

    pub fn conversation(&self) -> &Conversation {
        &self.conversation
    }

    /// Puts `text` in the composer, its cursor at the end, for the user to finish.
    pub(crate) fn prefill(&mut self, text: &str) {
        self.composer.set_text(text, text.chars().count());
    }

    pub fn composer(&self) -> &Composer {
        &self.composer
    }

    pub fn viewport_mut(&mut self) -> &mut Viewport {
        &mut self.viewport
    }

    /// What the view reads and updates to draw the conversation.
    pub(crate) fn render_parts(
        &mut self,
    ) -> (
        &Conversation,
        &mut LineCache,
        &mut Viewport,
        &mut Hyperlinks,
    ) {
        (
            &self.conversation,
            &mut self.lines,
            &mut self.viewport,
            &mut self.links,
        )
    }

    /// The paths the frame shows, to make clickable once it is drawn.
    pub(crate) fn links(&self) -> &Hyperlinks {
        &self.links
    }

    /// A frame begins: the paths of the last one are gone.
    pub(crate) fn begin_frame(&mut self) {
        self.links.begin_frame();
        self.drawn = None;
    }

    /// The frame drew the conversation there.
    pub(crate) fn set_drawn(&mut self, drawn: crate::selection::Drawn) {
        self.drawn = Some(drawn);
    }

    pub(crate) fn selection(&self) -> Option<&crate::selection::Selection> {
        self.selector.selection()
    }

    /// Drops the selection; whether there was one.
    pub(crate) fn clear_selection(&mut self) -> bool {
        self.selector.clear()
    }

    /// The left button of the mouse went down, moved or came up at `x`, `y`. The selection is
    /// the conversation's only: a press elsewhere drops it. Coming up, the selected text goes to
    /// the clipboard.
    pub(crate) fn mouse(&mut self, kind: crossterm::event::MouseEventKind, x: u16, y: u16) {
        use crossterm::event::{MouseButton, MouseEventKind};
        let Some(drawn) = self.drawn else {
            self.selector.clear();
            return;
        };
        match kind {
            MouseEventKind::Down(MouseButton::Left) => match drawn.covers(x, y) {
                true => {
                    if let Some(point) = drawn.point(x, y) {
                        let row = self
                            .rows(point.line..point.line + 1)
                            .pop()
                            .unwrap_or_default();
                        self.selector.press(point, &row, std::time::Instant::now());
                    }
                }
                false => {
                    self.selector.clear();
                }
            },
            MouseEventKind::Drag(MouseButton::Left) => {
                // Past an edge, the view scrolls a line at a time under the mouse.
                if y < drawn.area.y {
                    self.viewport.scroll_up(1);
                } else if y >= drawn.area.bottom() {
                    self.viewport.scroll_down(1);
                }
                if let Some(point) = drawn.point(x, y) {
                    self.selector.drag(point);
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(selection) = self.selector.release().cloned() else {
                    return;
                };
                let (start, end) = selection.bounds();
                let rows = self.rows(start.line..end.line + 1);
                let text = crate::selection::text(&selection, &rows, drawn.area.width.into());
                if !text.is_empty() {
                    self.copy(text);
                    self.hint = Some(Hint::Copied);
                }
            }
            _ => {}
        }
    }

    /// The text of the lines `range` of the conversation, as the last frame wrapped them.
    fn rows(&self, range: std::ops::Range<usize>) -> Vec<String> {
        let mut rows = Vec::new();
        let mut start = 0;
        for at in 0..self.conversation.entries().len() {
            let lines = self.lines.lines(at);
            let end = start + lines.len();
            if end > range.start && start < range.end {
                let from = range.start.saturating_sub(start);
                let to = (range.end - start).min(lines.len());
                rows.extend(lines[from..to].iter().map(|line| {
                    line.spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect::<String>()
                }));
            }
            if end >= range.end {
                break;
            }
            start = end;
        }
        rows
    }

    /// What `area` shows was drawn over the conversation: no path under it is clickable.
    pub(crate) fn cover(&mut self, area: Rect) {
        self.links.hide(area);
    }

    /// The frame is drawn: the paths it shows take their cells from it.
    pub(crate) fn drawn(&mut self, frame: &Buffer) {
        self.links.capture(frame);
    }

    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    pub fn set_status(&mut self, status: Option<String>) {
        self.status = status;
    }

    /// Takes what the host reports.
    pub fn update(&mut self, update: Update) {
        match update {
            Update::Notice(level, text) => self.notice(level, text),
            Update::Status(status) => self.set_status(status),
        }
    }

    pub fn hint(&self) -> Option<Hint> {
        self.hint
    }

    /// Why Shift+Tab passed the auto mode by, for the few seconds the footer says it.
    pub(crate) fn auto_skipped(&self) -> Option<AutoUnavailable> {
        self.auto_skipped
            .filter(|(_, at)| at.elapsed() < crate::mode::SKIPPED_FOR)
            .map(|(why, _)| why)
    }

    /// Shift+Tab: the next mode, the auto mode passed by with its reason, or its screen of
    /// accord the first time.
    fn cycle_mode(&mut self) {
        let Some(control) = &self.control else {
            return;
        };
        self.auto_skipped = None;
        match control.cycle_mode() {
            Cycle::To(mode) => self.header.permission_mode = mode,
            Cycle::Skipped { mode, why } => {
                self.header.permission_mode = mode;
                self.auto_skipped = Some((why, Instant::now()));
            }
            Cycle::Consent => {
                let lang = self.lang;
                let items = vec![
                    Item::new(Picked::AcceptAuto, crate::mode::ACCEPT.get(lang), ""),
                    Item::new(Picked::NeverMind, crate::mode::REFUSE.get(lang), ""),
                ];
                self.pick(
                    Picker::new(crate::mode::CONSENT_TITLE.get(lang), items)
                        .with_note(crate::mode::CONSENT.get(lang).to_owned()),
                );
            }
        }
        self.status_line.invalidate();
    }

    /// The person accepted the auto mode on its screen.
    fn accept_auto(&mut self) {
        let Some(control) = &self.control else {
            return;
        };
        match control.accept_auto() {
            Ok(mode) => self.header.permission_mode = mode,
            Err(error) => {
                self.header.permission_mode = control.mode();
                self.notice(Level::Error, error);
            }
        }
        self.status_line.invalidate();
    }

    pub fn is_running(&self) -> bool {
        self.turn_started.is_some()
    }

    /// What the session and its subagents spent, against its budget.
    pub fn tree_cost(&self) -> Option<&TreeCost> {
        self.tree_cost.as_ref()
    }

    /// Where the windows of the subscription stand.
    pub fn quota(&self) -> &[WindowPace] {
        &self.quota
    }

    /// The steps of the plan, as the core last told them.
    pub fn steps(&self) -> &[PlanStep] {
        &self.steps
    }

    /// The state the session last pushed.
    pub fn progress(&self) -> Option<&tmrw_core::Progress> {
        self.progress.as_ref()
    }

    /// The entry under the cursor of Ctrl+O while it is open, and whether the cursor moved since
    /// the window last showed it.
    pub(crate) fn transcript_cursor(&mut self) -> Option<(usize, bool)> {
        let transcript = self.transcript.as_mut()?;
        transcript.settle(&self.conversation);
        Some((transcript.cursor(), transcript.take_moved()))
    }

    pub(crate) fn shows_transcript(&self) -> bool {
        self.transcript.is_some()
    }

    /// `text` goes to the clipboard of the terminal.
    pub(crate) fn copy(&mut self, text: String) {
        self.clipboard = Some(text);
    }

    /// What the user copied, once: the loop of the screen hands it to the terminal.
    pub fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard.take()
    }

    /// The file to open in the user's editor, once.
    pub(crate) fn take_editor(&mut self) -> Option<Place> {
        self.editing.take()
    }

    /// What the edit of the question in front proposes, while it waits to run: the text `e`
    /// rewrites and the lines it would change.
    pub(crate) fn proposal(&self) -> Option<(&Proposal, Option<&EditDiff>)> {
        let call = self.dialog.call()?;
        self.conversation.call(call)?.proposal()
    }

    /// The editor ended: what went wrong, if anything, shows in the conversation. An edit the
    /// user rewrote answers its question: the command for the core.
    pub(crate) fn edited(&mut self, outcome: Result<(), String>) -> Option<Command> {
        if let Some(path) = self.prompt_file.take() {
            let text = std::fs::read_to_string(&path).map_err(|error| error.to_string());
            let _ = std::fs::remove_file(&path);
            match outcome.and(text) {
                Ok(text) => {
                    self.composer.take();
                    self.composer.paste(text.trim_end_matches('\n'));
                }
                Err(error) => self.notice(
                    Level::Error,
                    crate::narration::editor_failed(self.lang, &error),
                ),
            }
            return None;
        }
        let rewrite = self.rewriting.take();
        if let Err(error) = outcome {
            self.notice(
                Level::Error,
                crate::narration::editor_failed(self.lang, &error),
            );
            return None;
        }
        let rewrite = rewrite?;
        match rewrite.finish() {
            Ok(Some(answer)) if self.dialog.answered(rewrite.id()) => Some(Command::Permission {
                id: rewrite.id().to_owned(),
                answer,
            }),
            // Nothing changed, or the question is gone: the choices stay as they were.
            Ok(_) => None,
            Err(error) => {
                self.notice(
                    Level::Error,
                    crate::narration::editor_failed(self.lang, &error),
                );
                None
            }
        }
    }

    /// `e` on the question of an edit: what it proposes opens in the user's editor. Returns
    /// whether the question in front is one.
    fn rewrite(&mut self) -> bool {
        let Some(id) = self.dialog.id().map(str::to_owned) else {
            return false;
        };
        let proposal = self.proposal().map(|(proposal, _)| proposal.clone());
        let Some(proposal) = proposal else {
            return false;
        };
        match Rewrite::start(&id, &proposal) {
            Ok(rewrite) => {
                self.editing = Some(rewrite.place());
                self.rewriting = Some(rewrite);
            }
            Err(error) => self.notice(
                Level::Error,
                crate::narration::editor_failed(self.lang, &error.to_string()),
            ),
        }
        true
    }

    /// Whether the team and the detailed plan stand over the conversation.
    pub fn shows_details(&self) -> bool {
        self.details
    }

    /// The agent of the pile under the cursor of Ctrl+T.
    pub fn agent_cursor(&self) -> usize {
        self.agent_cursor
    }

    /// Ctrl+T lists the agents of the pile: ↑↓ move among them, Enter opens the one chosen.
    fn read_details(&mut self, action: &Action) -> Option<Option<Command>> {
        let count = self.tasks.agents_in_pile().count();
        if !self.details || count == 0 {
            return None;
        }
        match action {
            Action::Up => self.agent_cursor = self.agent_cursor.saturating_sub(1),
            Action::Down => self.agent_cursor = (self.agent_cursor + 1).min(count - 1),
            Action::Submit if self.composer.is_empty() => {
                let task = self
                    .tasks
                    .agents_in_pile()
                    .nth(self.agent_cursor.min(count - 1))
                    .cloned()?;
                return Some(Some(self.open_agent(
                    &task.id,
                    &task.name,
                    task.ending().is_none(),
                )));
            }
            _ => return None,
        }
        Some(None)
    }

    /// The story of the agent the view shows, asked again once its events moved it on.
    pub(crate) fn take_agent_refresh(&mut self) -> Option<Command> {
        if !std::mem::take(&mut self.agent_behind) {
            return None;
        }
        self.refresh_agent_page()
    }

    /// The worktree and the branch the session works in, out of a repository `None`.
    pub fn checkout(&self) -> Option<&Checkout> {
        self.checkout.as_ref()
    }

    /// The other sessions that wait for the user.
    pub fn waiting(&self) -> &[WaitingSession] {
        &self.waiting
    }

    /// How full the context window is, when the host knows its size.
    pub fn context_gauge(&self) -> Option<Gauge> {
        Gauge::share(self.context.used(), self.context.window()?)
    }

    /// The prompts that wait for the model, in order.
    pub fn queued(&self) -> &[QueuedPrompt] {
        &self.queue
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// How long the running turn has run.
    pub fn elapsed(&self) -> Option<Duration> {
        self.turn_started.map(|started| started.elapsed())
    }

    /// How long the session has been on the screen, as the status line and the recap at exit
    /// tell it.
    pub(crate) fn open_for(&self) -> Duration {
        self.since.elapsed()
    }

    /// What the session used so far, and what it cost when the model has a price.
    pub fn totals(&self) -> (Usage, Option<f64>) {
        (self.totals, self.cost)
    }

    /// The turns that ended in this session.
    pub fn turns_ended(&self) -> usize {
        self.turns_ended
    }

    /// The spinner frame to show.
    pub fn frame(&self) -> usize {
        self.frame
    }

    pub fn tick(&mut self) {
        self.poll_chores();
        if self.spinner.still() {
            return;
        }
        self.frame = self.frame.wrapping_add(1);
    }

    /// Runs `/<name> <label>` in the background: a line in the pile, then a notice with its answer.
    pub(crate) fn start_chore(
        &mut self,
        name: &str,
        label: &str,
        done: std::sync::mpsc::Receiver<Result<String, String>>,
    ) {
        self.chores_started += 1;
        let id = format!("chore-{}", self.chores_started);
        self.tasks.start_chore(id.clone(), name, label);
        self.chores.push((id, done));
        self.poll_chores();
    }

    /// Whether a chore of the screen still runs: the ticks go on to see it end.
    pub fn has_chores(&self) -> bool {
        !self.chores.is_empty()
    }

    fn poll_chores(&mut self) {
        let mut ended = Vec::new();
        self.chores.retain(|(id, done)| match done.try_recv() {
            Ok(answer) => {
                ended.push((id.clone(), answer));
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                ended.push((id.clone(), Err("stopped".to_owned())));
                false
            }
        });
        for (id, answer) in ended {
            let ok = answer.is_ok();
            let text = answer.unwrap_or_else(|error| error);
            self.tasks.end_chore(&id, ok, text.clone());
            match ok {
                true => self.notice(Level::Info, text),
                false => self.notice(Level::Error, format!("/project: {text}")),
            }
        }
    }

    /// Shows the messages of a resumed session.
    pub fn replay(&mut self, messages: &[Message]) {
        self.conversation.replay(messages);
    }

    pub fn notice(&mut self, level: Level, text: impl Into<String>) {
        self.conversation.notice(level, text);
    }

    /// Starts a turn with `text`, as if the user had typed and sent it. `None` when the agent
    /// cannot take it.
    pub fn send(&mut self, text: String) -> Option<Command> {
        self.send_with(text, Vec::new())
    }

    /// Goes back from the summary to the whole history and redoes the turn: the core cuts the one
    /// that runs, if any. The screen waits for a turn, as it does after a prompt.
    pub(crate) fn full_history(&mut self) -> Option<Command> {
        if self.stopped {
            return None;
        }
        if !self.is_running() {
            self.turn_started = Some(Instant::now());
        }
        self.viewport.follow();
        Some(Command::Full)
    }

    /// Like [`App::send`], with the images that go with the prompt.
    fn send_with(&mut self, text: String, images: Vec<ImageSource>) -> Option<Command> {
        if self.stopped || self.is_running() || text.trim().is_empty() {
            return None;
        }
        self.conversation.say(text.clone());
        if asks_deeper(&text) {
            self.notice(Level::Info, "Deeper reasoning requested for this turn");
        }
        let first = self.titled.as_deref() != Some(self.header.session_id.as_str());
        if self.depth.is_none() {
            let depth = tmrw_core::Depth::choose(&text);
            self.depth = Some(depth);
            self.notice(Level::Info, crate::words::keys::depth(self.lang, depth));
        }
        if first && self.depth == Some(tmrw_core::Depth::Autonomous) {
            let filed = match &self.host {
                Some(host) => host.launch_autonomous(&text),
                None => Err(String::new()),
            };
            match filed {
                Ok(()) => {
                    self.notice(
                        Level::Info,
                        "Filed as autonomous work: the planner frames it with questions in the inbox.",
                    );
                    return None;
                }
                Err(message) => {
                    if !message.is_empty() {
                        self.notice(Level::Error, &message);
                    }
                    self.frame_here();
                }
            }
        }
        if self.titled.as_deref() != Some(self.header.session_id.as_str()) {
            self.titled = Some(self.header.session_id.clone());
            if let Some(host) = &self.host {
                host.first_prompt(&self.header.session_id, &text);
            }
        }
        self.turn_started = Some(Instant::now());
        self.viewport.follow();
        match self.prepare(text, images, None) {
            Ok(()) => None,
            Err((text, images)) => Some(self.prompt(text, images)),
        }
    }

    /// A big intention that no daemon takes is framed in this session: plan mode, the open
    /// questions in one form (a tab each), then a short plan to approve before anything changes.
    fn frame_here(&mut self) {
        if let Some(control) = &self.control {
            let mode = control.restore_mode("plan");
            if mode != self.header.permission_mode {
                self.header.permission_mode = mode;
                self.status_line.invalidate();
            }
        }
        self.tell_model(FRAMING.to_owned());
        self.notice(
            Level::Info,
            "Framing here: the questions come in one form, then a plan to approve.",
        );
    }

    /// Whether `text` needs preparing before it goes: a skill or command, or mentioned files.
    fn needs_preparing(&self, text: &str) -> bool {
        skills::invoked(text).is_some_and(|name| self.knows_command(name))
            || !mentions::mentioned(text).is_empty()
    }

    /// Starts preparing `text` when it needs it; gives it back when it does not.
    fn prepare(
        &mut self,
        text: String,
        images: Vec<ImageSource>,
        queued: Option<Queued>,
    ) -> Result<(), (String, Vec<ImageSource>)> {
        // A skill or command: the host loads it, away from the screen's thread, since its body
        // may run commands.
        if skills::invoked(&text).is_some_and(|name| self.knows_command(name)) {
            self.to_expand = Some(text);
        // The files the prompt mentions go after it, the notes before it. Reading the files is
        // left to the loop, which does it away from the screen's thread.
        } else if !mentions::mentioned(&text).is_empty() {
            let root = PathBuf::from(&self.header.cwd);
            let job = mentions::Job::new(root, text, self.control.clone());
            self.mentions = Some(job.with_mcp(self.mcp.clone()));
        } else {
            return Err((text, images));
        }
        self.preparing = Some(Preparing { images, queued });
        Ok(())
    }

    /// The prepared prompt goes: to the queue when it was sent during a turn, else as the prompt
    /// of a turn. `None` when the agent stopped in the meantime, or nothing waited.
    fn prepared(&mut self, text: String) -> Option<Command> {
        let Preparing { images, queued } = self.preparing.take()?;
        if self.stopped {
            return None;
        }
        Some(match queued {
            None => self.prompt(text, images),
            Some(Queued {
                typed,
                after_turn,
                now,
            }) => Command::Enqueue {
                text: typed,
                images,
                after_turn,
                prepared: Some(self.noted(text)),
                now,
            },
        })
    }

    /// The prompt and its images, with the notes that wait for it before it.
    fn prompt(&mut self, text: String, images: Vec<ImageSource>) -> Command {
        Command::Prompt {
            text: self.noted(text),
            images,
        }
    }

    /// `text` after the notes that wait for the next prompt.
    fn noted(&mut self, text: String) -> String {
        if self.notes.is_empty() {
            return text;
        }
        let notes = self.notes.drain(..).map(|note| format!("[tmrw] {note}"));
        format!("{}\n\n{text}", notes.collect::<Vec<_>>().join("\n"))
    }

    /// The input, sent while a turn runs: the core queues it and it steers the turn, or waits
    /// for its end when `after_turn` (Ctrl+Q) or when it is a command. A command or a prompt that
    /// mentions files is prepared first, one at a time, and queued as typed once ready.
    fn enqueue(&mut self, queuing: Queuing) -> Option<Command> {
        let (after_turn, now) = (queuing == Queuing::AfterTurn, queuing == Queuing::Now);
        let typed = self.composer.text();
        if typed.trim().is_empty() {
            return None;
        }
        if self.preparing.is_some() && self.needs_preparing(&typed) {
            self.hint = Some(Hint::Preparing);
            return None;
        }
        let text = self.composer.take();
        let images = self
            .attachments
            .take_in(&text)
            .iter()
            .map(images::Image::source)
            .collect();
        self.viewport.follow();
        // A command runs after the turn, as in Claude Code: it never steers.
        let queued = Queued {
            typed: text.clone(),
            after_turn: after_turn
                || skills::invoked(&text).is_some_and(|name| self.knows_command(name)),
            now,
        };
        let (text, images) = match self.prepare(text, images, Some(queued)) {
            Ok(()) => return None,
            Err(unprepared) => unprepared,
        };
        let prepared = (!self.notes.is_empty()).then(|| self.noted(text.clone()));
        Some(Command::Enqueue {
            text,
            images,
            after_turn,
            prepared,
            now,
        })
    }

    /// ↑ on an empty input: the last queued prompt comes back into it, out of the queue, to be
    /// edited and sent again. One the model took meanwhile stays in the conversation too: the
    /// core ignores the `Unqueue`.
    fn recall(&mut self) -> Option<Command> {
        let prompt = self.queue.pop()?;
        self.composer.paste(prompt.text());
        Some(Command::Unqueue {
            id: prompt.id(),
            to: None,
        })
    }

    /// Alt+Up: the last queued prompt goes first; pressed again, the one before it.
    fn queue_to_front(&mut self) -> Option<Command> {
        let prompt = self.queue.pop()?;
        let id = prompt.id();
        self.queue.insert(0, prompt);
        Some(Command::Unqueue { id, to: Some(0) })
    }

    /// The request of the guess at the end of this turn: the last prompt and the last answer.
    fn suggest(&self) -> Option<BoxFuture<'static, Option<String>>> {
        let commands = self.commands.clone()?;
        let entries = self.conversation.entries();
        let answer = entries.iter().rev().find_map(|entry| match entry {
            Entry::Assistant(text) => Some(text.as_str()),
            _ => None,
        })?;
        let prompt = entries.iter().rev().find_map(|entry| match entry {
            Entry::User(text) => Some(text.as_str()),
            _ => None,
        })?;
        let tail: String = answer
            .chars()
            .rev()
            .take(2000)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        Some(commands.suggest_prompt(format!("User: {prompt}\n\nAssistant: {tail}")))
    }

    pub(crate) fn take_suggestion(&mut self) -> Option<BoxFuture<'static, Option<String>>> {
        self.suggestion_job.take().map(|guess| guess.0)
    }

    /// The guess arrived: it shows when the input is empty and no turn runs.
    pub(crate) fn finish_suggestion(&mut self, text: Option<String>) {
        if self.turn_started.is_none() {
            self.suggestion = text;
        }
    }

    /// The guess to show dim in the empty input.
    pub(crate) fn suggestion(&self) -> Option<&str> {
        self.suggestion
            .as_deref()
            .filter(|_| self.composer.is_empty())
    }

    /// The `/name` prompt to load, once, with what loads it and the session it is for.
    pub(crate) fn take_expansion(&mut self) -> Option<(String, Arc<dyn SlashCommands>, String)> {
        let commands = self.commands.clone()?;
        let text = self.to_expand.take()?;
        Some((text, commands, self.header.session_id.clone()))
    }

    /// The host loaded the `/name` prompt: what the model gets goes out, a skill of
    /// `context: fork` goes to the core to run in its agent, or the answer shows and the turn
    /// ends. `None` when the agent stopped in the meantime, or nothing waited.
    pub(crate) fn finish_expansion(&mut self, expanded: Expanded) -> Option<Command> {
        match expanded {
            Expanded::Prompt(text) => self.prepared(text),
            Expanded::Fork(skill) => {
                let preparing = self.preparing.take()?;
                if self.stopped {
                    return None;
                }
                Some(Command::Fork {
                    skill,
                    queued: preparing.queued.is_some(),
                })
            }
            Expanded::Local(text) => {
                let preparing = self.preparing.take()?;
                self.notice(Level::Info, text);
                // A queued command answered without the model leaves the turn that runs be.
                if preparing.queued.is_none() {
                    self.turn_started = None;
                }
                None
            }
        }
    }

    /// The dictation, from `voiceEnabled` and `voice`.
    #[must_use]
    pub fn with_voice(mut self, settings: voice::VoiceSettings) -> Self {
        self.voice = Voice::new(settings);
        self
    }

    pub(crate) fn voice(&self) -> &Voice {
        &self.voice
    }

    /// The key of the dictation is held, and its release ends the recording.
    pub fn voice_holding(&self) -> bool {
        self.voice.holding()
    }

    /// `/voice`: the dictation on or off, kept in the user's `voiceEnabled`.
    pub(crate) fn toggle_voice(&mut self) -> bool {
        let enabled = !self.voice.enabled();
        self.voice.set_enabled(enabled);
        if let Some((store, _)) = &self.settings
            && let Err(error) = store.set(
                "voiceEnabled",
                &enabled.to_string(),
                &tmrw_config::Scope::User,
            )
        {
            self.notice(Level::Warning, format!("voiceEnabled not saved: {error}"));
        }
        enabled
    }

    fn press_voice(&mut self) {
        if !self.voice.enabled() {
            self.notice(Level::Info, "Voice mode is off. Type /voice to turn it on.");
        } else if self.voice.is_transcribing() {
            self.notice(Level::Info, "Still transcribing the last recording.");
        } else if self.voice.is_recording() {
            if !self.voice.holding() {
                self.release_voice();
            }
        } else if let Err(error) = self.voice.start() {
            self.notice(Level::Error, error);
        } else {
            self.hint = None;
            self.notice(Level::Info, "Listening...");
        }
    }

    fn release_voice(&mut self) {
        if !self.voice.is_recording() {
            return;
        }
        match self.voice.stop() {
            Some(job) => self.dictation = Some(job),
            None => self.notice(Level::Info, "Nothing recorded."),
        }
    }

    /// The transcription to start, once.
    pub(crate) fn take_dictation(&mut self) -> Option<voice::Job> {
        self.dictation.take()
    }

    /// The text of the recording goes to the input, and is sent when `voice.autoSubmit` says so.
    pub(crate) fn finish_dictation(&mut self, text: Result<String, String>) -> Option<Command> {
        self.voice.finished();
        match text {
            Ok(text) if text.is_empty() => {
                self.notice(Level::Info, "No speech recognized.");
                None
            }
            Ok(text) => {
                if !self.composer.is_empty() && !self.composer.text().ends_with(char::is_whitespace)
                {
                    self.composer.paste(" ");
                }
                self.composer.paste(&text);
                if self.voice.settings().auto_submit {
                    self.submit(Queuing::Steer)
                } else {
                    None
                }
            }
            Err(error) => {
                self.notice(Level::Error, error);
                None
            }
        }
    }

    /// The reading of mentioned files to start, once.
    pub(crate) fn take_mentions(&mut self) -> Option<mentions::Job> {
        self.mentions.take()
    }

    /// The files are read: `text` is the prompt followed by them, and goes out. `None` when the
    /// agent stopped in the meantime.
    pub(crate) fn finish_mentions(&mut self, text: String) -> Option<Command> {
        self.prepared(text)
    }

    /// Takes an event of the core.
    pub fn on_event(&mut self, event: &Event) {
        let elapsed = self.elapsed();
        match event {
            Event::AssistantMessage { usage, .. } => {
                // One request's usage: what the model had in front of it, not the turn's sum.
                self.context.update(usage.context_tokens(), self.window());
                self.status_line.invalidate();
            }
            Event::Compacted { tokens_after, .. } => {
                if self.conversation.is_compacting() {
                    self.turn_started = None;
                }
                self.context.update(*tokens_after, self.window());
                self.status_line.invalidate();
            }
            Event::TurnEnd { usage, .. } => {
                self.refresh_session_name();
                self.status_line.invalidate();
                self.totals = self.totals + *usage;
                self.cost = self
                    .cost
                    .zip(usage.cost_usd(&self.header.model))
                    .map(|(sum, turn)| sum + turn);
                self.turn_started = None;
                self.dialog.end_turn();
                self.turns_ended += 1;
                self.suggestion = None;
                self.suggestion_job = self.suggesting.then(|| self.suggest()).flatten().map(Guess);
                if let Some(task) = self
                    .commands
                    .as_ref()
                    .and_then(|commands| commands.background_memory_task(self.turns_ended))
                {
                    self.ask(Command::Subtask { task });
                }
                // The turn may have made or removed files.
                if let Some(files) = &self.files {
                    files.rescan();
                }
            }
            Event::Queue { prompts, .. } => prompts.clone_into(&mut self.queue),
            Event::FastModeChanged { on, .. } => {
                self.fast = Some(*on);
                if let Some(control) = &self.control {
                    control.set_fast(*on);
                }
            }
            Event::Quota { windows, .. } => windows.clone_into(&mut self.quota),
            Event::Cost { cost, .. } => self.tree_cost = Some(*cost),
            Event::Checkout { checkout, .. } => self.checkout = Some(checkout.clone()),
            Event::Waiting { sessions, .. } => sessions.clone_into(&mut self.waiting),
            Event::Plan { steps, .. } => steps.clone_into(&mut self.steps),
            Event::Progress { progress, .. } => {
                // A question or a permission is told as a wait already.
                if !matches!(
                    progress.trigger(),
                    tmrw_core::ProgressTrigger::Question | tmrw_core::ProgressTrigger::Permission
                ) {
                    self.unnotified = Some(progress.summary(self.lang() != Lang::En));
                }
                self.progress = Some(progress.clone());
            }
            // A queued prompt opens a turn of its own, as a prompt sent now would.
            Event::Delivered {
                delivery: Delivery::Turn,
                ..
            } => {
                self.turn_started = Some(Instant::now());
                self.viewport.follow();
            }
            Event::Undone { undo, .. } => {
                let redo = self.busy.take() == Some(FilesRequest::Redo);
                if redo {
                    slash::finish_redo(self, undo.clone());
                } else {
                    slash::finish_undo(self, undo.clone());
                }
            }
            Event::Rewound {
                conversation,
                code,
                head_moved,
                ..
            } => {
                slash::finish_rewind(self, conversation.clone(), code.clone());
                if let Some(moved) = head_moved {
                    slash::warn_head_moved(self, moved);
                }
            }
            Event::Diff { scope, patch, .. } => {
                self.busy = None;
                slash::finish_diff(self, *scope, patch.clone());
            }
            Event::Review {
                review, snapshot, ..
            } => self.reviewed(review, snapshot.as_deref()),
            Event::Interrupted { interruption, .. } => {
                self.turn_started = None;
                self.dialog.end_turn();
                self.offer(Choices::of(interruption));
            }
            Event::AsideAnswer {
                question, answer, ..
            } => self.show(Pager::new(
                format!("/btw {question}"),
                answer.as_deref().unwrap_or(
                    "(No answer available for this side question. Try again, or ask in the main \
                     conversation.)",
                ),
            )),
            Event::Recap { recap, away, .. } => match (recap, away) {
                (Some(recap), _) => self.notice(Level::Info, format!("※ recap: {recap}")),
                (None, false) => self.notice(
                    Level::Warning,
                    "No recap: the conversation is empty, or the model gave none.",
                ),
                (None, true) => {}
            },
            Event::Subtask {
                message, is_error, ..
            } => {
                let level = match is_error {
                    true => Level::Error,
                    false => Level::Info,
                };
                self.notice(level, message.clone());
            }
            Event::MissionView { nodes, error, .. } => {
                self.mission.clone_from(nodes);
                if let Some(error) = error {
                    self.notice(Level::Error, error.clone());
                }
            }
            Event::WorktreesCleaned { count, .. } => {
                self.notice(Level::Info, format!("worktree pool: {count} places purged"))
            }
            Event::Insights { path, error, .. } => match (path, error) {
                (_, Some(error)) => self.notice(Level::Error, format!("/insights failed: {error}")),
                (Some(path), None) => self.notice(Level::Info, format!("Report written: {path}")),
                (None, None) => self.notice(Level::Info, "No session qualified"),
            },
            Event::AgentTranscript {
                id, lines, running, ..
            } => self.fill_agent_page(id, lines, *running),
            Event::SubagentActivity { id, .. } => {
                if self.shows_agent() && self.agent_page.as_ref().is_some_and(|page| page.id == *id)
                {
                    self.agent_behind = true;
                }
            }
            Event::AgentWritten {
                error: Some(error), ..
            } => self.notice(Level::Warning, error.clone()),
            Event::AgentWritten { .. } => {}
            Event::BackgroundStopped { count, .. } => {
                if let Some((mut choices, _)) = self.interrupted.take() {
                    choices.stopped();
                    self.offer(choices);
                }
                self.notice(
                    Level::Info,
                    words::interruption::stopped_tasks(self.lang(), *count),
                );
            }
            Event::TurnStarted { .. } => self.interrupted = None,
            // A skill the person typed ran in its agent: its turn is over.
            Event::SkillForked { .. } => {
                self.turn_started = None;
                self.dialog.end_turn();
                // Its agent may have made or removed files.
                if let Some(files) = &self.files {
                    files.rescan();
                }
            }
            Event::Error { .. } | Event::PromptStopped { .. } => {
                self.turn_started = None;
                self.dialog.end_turn();
            }
            Event::PermissionRequest {
                id, question, call, ..
            } => {
                let typing = !self.composer.is_empty();
                self.dialog
                    .push(id.clone(), question.clone(), call.clone(), typing);
            }
            Event::PermissionWithdrawn { id, .. } => self.dialog.withdraw(id),
            // A message of another session waits for approval: the same dialog asks, and the
            // answer goes to the desk that holds it.
            Event::InboundHeld {
                id, from, preview, ..
            } => {
                let question = Question {
                    tool: "SendMessage".to_owned(),
                    agent: None,
                    topic: Topic::Call {
                        summary: preview.clone(),
                        reason: format!("{from} sent a message to this session"),
                        rule: Some("InboundMessage".to_owned()),
                        caution: None,
                    },
                };
                let typing = !self.composer.is_empty();
                self.dialog
                    .push(format!("{INBOUND}{id}"), question, None, typing);
            }
            // A question parked in the inbox is answered in the same dialog; `a` accepts the
            // recommendations left, and the answer goes back through `Command::Decide`.
            Event::DecisionParked { decision, .. } if decision.kind == InboxKind::Question => {
                if let Ok(inquiry) = serde_json::from_value(decision.question.clone()) {
                    let question = Question {
                        tool: "AskUserQuestion".to_owned(),
                        agent: None,
                        topic: Topic::Inquiry(inquiry),
                    };
                    let typing = !self.composer.is_empty();
                    self.dialog
                        .push(format!("{DECISION}{}", decision.id), question, None, typing);
                    self.parked.insert(decision.id.clone(), decision.due_at);
                }
            }
            Event::DecisionSettled { decision, .. } => {
                self.parked.remove(&decision.id);
            }
            // A tool may have changed the mode: `EnterPlanMode`, an approved plan.
            Event::ToolResult { .. } => {
                if let Some(control) = &self.control {
                    let mode = control.mode();
                    if mode != self.header.permission_mode {
                        self.header.permission_mode = mode;
                        self.status_line.invalidate();
                    }
                }
            }
            Event::Context { report, .. } => {
                let page = ContextPage {
                    report,
                    model: &self.header.model,
                    all: std::mem::take(&mut self.context_all),
                };
                self.show(Pager::new("Context", &page.to_string()));
            }
            _ => {}
        }
        self.tasks.apply(event);
        self.conversation.apply(event, elapsed);
    }

    /// The nodes of the mission.
    pub(crate) fn mission(&self) -> &[MissionNode] {
        &self.mission
    }

    /// The work of the session in the background.
    pub(crate) fn tasks(&self) -> &Tasks {
        &self.tasks
    }

    /// The channel of events closed: the session ended without telling.
    pub fn agent_stopped(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.turn_started = None;
            self.dialog.clear();
            self.conversation.notice(
                Level::Error,
                "The agent stopped. Press Ctrl+C twice to quit.",
            );
        }
    }

    /// Does what the user asked. Returns the commands for the core: none or one, but one per
    /// agent answered when the form of their questions sends.
    pub fn commands(&mut self, action: Action) -> Vec<Command> {
        let back = self
            .away
            .key(self.conversation.turn_count(), self.is_running())
            .then_some(Command::Recap { away: true });
        let mut commands: Vec<Command> = if self.dialog.form().is_some()
            && !self.shows_transcript()
            && !passes_dialog(&action)
        {
            self.hint = None;
            self.fill(action)
        } else {
            self.step(action).into_iter().collect()
        };
        commands.extend(back);
        commands
    }

    /// [`App::commands`] for an action that gives at most one command.
    #[cfg(test)]
    pub(crate) fn apply(&mut self, action: Action) -> Option<Command> {
        let mut commands = self.commands(action);
        assert!(commands.len() <= 1, "{commands:?}: use `commands`");
        commands.pop()
    }

    /// Does what the user asked outside the form of the questions. Returns the command for the
    /// core, if the action needs one.
    fn step(&mut self, action: Action) -> Option<Command> {
        if let Some(command) = self.read_details(&action) {
            return command;
        }
        let hint = self.hint.take();
        let help = std::mem::take(&mut self.help);
        if action == Action::Complete
            && !self.dialog.is_open()
            && !self.shows_transcript()
            && let Some(text) = self.suggestion().map(str::to_owned)
        {
            self.suggestion = None;
            self.composer.paste(&text);
            return None;
        }
        if !help
            && action == Action::Insert('?')
            && self.composer.is_empty()
            && !self.dialog.is_open()
            && !self.shows_transcript()
        {
            self.help = true;
            return None;
        }
        // A plan to approve scrolls with the page keys, the conversation does not.
        if self.reads_plan() {
            match action {
                Action::PageUp => {
                    self.dialog.scroll_up(PLAN_PAGE);
                    return None;
                }
                Action::PageDown => {
                    self.dialog.scroll_down(PLAN_PAGE);
                    return None;
                }
                _ => {}
            }
        }
        // Ctrl+O shows the story behind a question too; it takes the keys until it closes.
        if self.dialog.is_open()
            && let Read::Taken(command) = self.read_transcript(&action)
        {
            return command;
        }
        // A question of the core comes before everything else the user could be doing.
        if self.dialog.is_open() && !passes_dialog(&action) {
            return self.answer(action);
        }
        if let Read::Taken(command) = self.read_agent_page(&action) {
            return command;
        }
        if self.greet(&action) || self.configure(&action) || self.page(&action) {
            return None;
        }
        if let Read::Taken(command) = self.read_review(&action) {
            return command;
        }
        if let Read::Taken(command) = self.read_transcript(&action) {
            return command;
        }
        if self.read_skills(&action) || self.read_memory(&action) {
            return None;
        }
        if self.read_permissions(&action) {
            return self.asked.take();
        }
        if let Read::Taken(command) = self.read_agents(&action) {
            return command;
        }
        // Choosing in a list can ask something of the core.
        if self.choose(&action) {
            return self.asked.take();
        }
        if self.navigate(&action) || self.resume(&action) || self.select_image(&action) {
            return None;
        }
        if let Read::Taken(command) = self.after_interrupt(&action) {
            return command;
        }
        if self.answer_service_offer(&action) {
            return None;
        }
        let scrolls = matches!(
            action,
            Action::ScrollUp(_) | Action::ScrollDown(_) | Action::PageUp | Action::PageDown
        );
        let command = self.act(action, hint);
        if !scrolls {
            self.refresh_suggestions();
        }
        self.keep_draft();
        command
    }

    /// The host keeps the input as the draft of the project whenever it changes.
    fn keep_draft(&mut self) {
        let Some(host) = &self.host else {
            return;
        };
        let text = self.composer.text();
        if text != self.saved_draft {
            host.save_draft(&text);
            self.saved_draft = text;
        }
    }

    /// ↑: the prompt typed before the one in the input, this project's.
    fn history_previous(&mut self) {
        let mut browsing = match self.browsing.take() {
            Some(browsing) => browsing,
            None => {
                let entries: Vec<String> = self
                    .host
                    .as_ref()
                    .map(|host| host.prompt_history(false))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|prompt| prompt.text)
                    .collect();
                if entries.is_empty() {
                    return;
                }
                Browsing {
                    entries,
                    at: None,
                    draft: self.composer.text(),
                }
            }
        };
        let next = browsing.at.map_or(0, |at| at + 1);
        if let Some(text) = browsing.entries.get(next) {
            self.composer.take();
            self.composer.paste(text);
            browsing.at = Some(next);
        }
        self.browsing = Some(browsing);
    }

    /// ↓ after ↑: the prompt typed after the one in the input, or the input as it was.
    fn history_next(&mut self) {
        let Some(mut browsing) = self.browsing.take() else {
            return;
        };
        self.composer.take();
        match browsing.at {
            Some(at) if at > 0 => {
                self.composer.paste(&browsing.entries[at - 1]);
                browsing.at = Some(at - 1);
                self.browsing = Some(browsing);
            }
            _ => self.composer.paste(&browsing.draft),
        }
    }

    /// Ctrl+R: the prompts typed earlier, in every project, to search.
    fn search_history(&mut self) {
        let Some(host) = &self.host else {
            return;
        };
        let here = self.header.cwd.clone();
        let items: Vec<Item> = host
            .prompt_history(true)
            .into_iter()
            .map(|prompt| {
                let label = prompt.text.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut detail = match prompt.project == here {
                    true => String::new(),
                    false => std::path::Path::new(&prompt.project)
                        .file_name()
                        .map_or(prompt.project.clone(), |name| {
                            name.to_string_lossy().into_owned()
                        }),
                };
                if prompt.from_claude_code {
                    detail = match detail.is_empty() {
                        true => "Claude Code".to_owned(),
                        false => format!("{detail} · Claude Code"),
                    };
                }
                Item::new(Picked::Prompt(prompt.text), label, detail)
            })
            .collect();
        if items.is_empty() {
            self.notice(Level::Info, "No prompt typed yet to search.");
            return;
        }
        self.pick(Picker::new("Search prompts", items));
    }

    /// Keeps the input as it is before an action that may change it.
    fn remember_for_undo(&mut self, action: &Action) {
        if matches!(
            action,
            Action::Undo
                | Action::Up
                | Action::Down
                | Action::Left
                | Action::Right
                | Action::LineStart
                | Action::LineEnd
                | Action::PageUp
                | Action::PageDown
        ) || self.undo.last() == Some(&self.composer)
        {
            return;
        }
        if self.undo.len() == 100 {
            self.undo.remove(0);
        }
        self.undo.push(self.composer.clone());
    }

    /// `chat:undo`: the input as it was before its last edit.
    fn undo_edit(&mut self) {
        while let Some(before) = self.undo.pop() {
            if before != self.composer {
                self.composer = before;
                return;
            }
        }
    }

    /// The keys of the input.
    fn act(&mut self, action: Action, hint: Option<Hint>) -> Option<Command> {
        if let Some(vim) = &mut self.vim
            && vim.key(&action, &mut self.composer)
        {
            return None;
        }
        if !matches!(action, Action::Up | Action::Down) {
            self.browsing = None;
        }
        self.remember_for_undo(&action);
        match action {
            Action::Undo => self.undo_edit(),
            Action::Insert(ch) => self.composer.insert(ch),
            Action::Paste(text) => self.paste(&text),
            Action::PasteImage => self.paste_clipboard_image(),
            Action::Voice => self.press_voice(),
            Action::VoiceRelease => self.release_voice(),
            Action::Newline => self.composer.newline(),
            Action::Submit | Action::OpenQuestions
                if self.composer.is_empty() && self.dialog.has_announced() =>
            {
                self.dialog.open_announced();
            }
            Action::OpenQuestions if self.dialog.has_announced() => self.dialog.open_announced(),
            // Enter or Ctrl+Enter on an empty input while prompts wait: the turn stops and they
            // go now, as in Claude Code.
            Action::Submit | Action::SendNow
                if self.composer.is_empty() && self.is_running() && !self.queue.is_empty() =>
            {
                return Some(Command::Interrupt);
            }
            // Enter on an empty input opens the first agent of the pile that runs.
            Action::Submit
                if self.composer.is_empty() && self.tasks.first_running_agent().is_some() =>
            {
                let task = self.tasks.first_running_agent().cloned();
                if let Some(task) = task {
                    return Some(self.open_agent(&task.id, &task.name, true));
                }
            }
            // Enter on an empty input, with no question to open, no agent running and no turn:
            // « go », the next item of the project's backlog.
            Action::Submit
                if self.composer.is_empty() && !self.is_running() && self.host().is_some() =>
            {
                self.go();
            }
            Action::Submit | Action::OpenQuestions | Action::SendNow => {
                let queuing = match action {
                    Action::SendNow => Queuing::Now,
                    _ => Queuing::Steer,
                };
                let command = self.submit(queuing);
                self.unstash_after_send();
                return command;
            }
            // With no turn running, Ctrl+Q sends as Enter does.
            Action::QueueAfterTurn => {
                let command = self.submit(Queuing::AfterTurn);
                self.unstash_after_send();
                return command;
            }
            Action::QueueToFront if self.composer.is_empty() => return self.queue_to_front(),
            Action::QueueToFront => {}
            Action::KillAgents => return Some(Command::StopBackground),
            Action::ExternalEditor => self.edit_input(),
            Action::ClearInput => {
                self.composer.take();
            }
            Action::Stash => self.stash(),
            Action::Effort(up) => return self.step_effort(up),
            Action::ModelPicker => return slash::run(self, "model"),
            Action::EditTheme => {
                let name = self.theme_name.strip_prefix("custom:").map(str::to_owned);
                match name.map(|name| self.edit_custom_theme(&name)) {
                    Some(Ok(_)) => {}
                    Some(Err(error)) => self.notice(Level::Error, error),
                    None => {
                        self.notice(Level::Info, "Pick a custom theme first: /theme edit <name>")
                    }
                }
            }
            Action::SidePanel => self.side = Some(!self.shows_side()),
            Action::Palette if self.composer.is_empty() => self.open_palette(),
            Action::Palette => self.composer.kill_to_end(),
            Action::Details => {
                self.details = !self.details;
                if self.details {
                    return Some(Command::MissionView);
                }
            }
            Action::Transcript => self.transcript = Transcript::open(&mut self.conversation),
            Action::Backspace => self.composer.backspace(),
            Action::Delete => self.composer.delete(),
            Action::Left => self.composer.left(),
            Action::Right => self.composer.right(),
            Action::Up if self.composer.is_empty() && !self.queue.is_empty() => {
                return self.recall();
            }
            // Up again for the history, as in Claude Code: from the first line of the input.
            Action::Up if self.browsing.is_some() || self.composer.cursor().0 == 0 => {
                self.history_previous();
            }
            Action::Up => self.composer.up(),
            Action::Down if self.browsing.is_some() => self.history_next(),
            Action::Down
                if self.composer.is_empty() && self.tasks.first_running_agent().is_some() =>
            {
                let task = self.tasks.first_running_agent().cloned();
                if let Some(task) = task {
                    return Some(self.open_agent(&task.id, &task.name, true));
                }
            }
            Action::Down => self.composer.down(),
            Action::SearchHistory => self.search_history(),
            Action::LineStart => self.composer.line_start(),
            Action::LineEnd => self.composer.line_end(),
            Action::Interrupt if self.is_running() => return Some(Command::Interrupt),
            Action::Interrupt if self.shell_run.is_busy() => self.interrupt_shell(),
            // Esc twice on an empty input opens `/rewind`, as in Claude Code.
            Action::Interrupt if self.composer.is_empty() => {
                let twice = self
                    .last_escape
                    .is_some_and(|at| at.elapsed() < DOUBLE_ESCAPE);
                self.last_escape = (!twice).then(Instant::now);
                if twice {
                    slash::open_rewind(self);
                }
            }
            Action::Interrupt | Action::Complete => {}
            Action::CycleMode => self.cycle_mode(),
            Action::ToggleDepth => self.toggle_depth(),
            Action::TogglePilot => self.toggle_pilot(),
            Action::FullHistory => return self.full_history(),
            // As in Claude Code: Ctrl+C clears what is typed, then quits on two presses.
            Action::Quit if !self.composer.is_empty() => {
                self.composer.take();
            }
            Action::Quit if hint == Some(Hint::QuitArmed) => self.quit = true,
            Action::Quit => self.hint = Some(Hint::QuitArmed),
            Action::EndOfInput if self.composer.is_empty() => self.quit = true,
            Action::EndOfInput => self.composer.delete(),
            Action::ScrollUp(lines) => self.viewport.scroll_up(lines),
            Action::ScrollDown(lines) => self.viewport.scroll_down(lines),
            Action::PageUp => self.viewport.page_up(),
            Action::PageDown => self.viewport.page_down(),
        }
        None
    }

    /// Ctrl+K: one list over everything the user may reach: what waits first, then the commands
    /// and skills, the other sessions and the models.
    fn open_palette(&mut self) {
        self.open_palette_with(false);
    }

    /// The palette, with the sessions finished today one by one when `unfold`.
    fn open_palette_with(&mut self, unfold: bool) {
        let hosted = self
            .commands
            .as_ref()
            .map(|commands| commands.menu())
            .unwrap_or_default();
        let host = self.host();
        let sessions = host
            .as_ref()
            .and_then(|host| host.sessions().ok())
            .unwrap_or_default();
        let models = host.as_ref().map(|host| host.models()).unwrap_or_default();
        let accounts = host
            .as_ref()
            .map(|host| host.accounts())
            .unwrap_or_default();
        let sessions = crate::palette::Sessions::group(
            self.lang,
            &self.header.session_id,
            &self.waiting,
            sessions,
            crate::palette::Unfold {
                open: unfold,
                palette: true,
            },
        );
        let items = crate::palette::items(
            self.lang,
            &self.header,
            sessions,
            slash::catalog(hosted, self.lang),
            models,
            accounts,
        );
        self.pick(Picker::new(
            crate::words::keys::palette_title(self.lang),
            items,
        ));
    }

    /// A command chosen in the palette: one of the screen runs; a skill or a command of the
    /// session goes into the input for its arguments.
    fn run_from_palette(&mut self, name: &str) -> bool {
        if slash::is_own(name) {
            let command = slash::run(self, name);
            if command.is_some() {
                self.asked = command;
            }
        } else {
            self.composer.take();
            self.composer.paste(&format!("/{name} "));
        }
        true
    }

    /// Ctrl+S: the input goes aside; on an empty input, the draft aside comes back.
    fn stash(&mut self) {
        if self.composer.is_empty() {
            if let Some(draft) = self.stash.take() {
                self.composer.paste(&draft);
            }
        } else {
            self.stash = Some(self.composer.take());
        }
    }

    /// Once the input is sent, the draft put aside comes back into it, as in Claude Code.
    fn unstash_after_send(&mut self) {
        if self.composer.is_empty()
            && let Some(draft) = self.stash.take()
        {
            self.composer.paste(&draft);
        }
    }

    /// Ctrl+G: the input goes to a file the user's editor opens; it comes back from it.
    fn edit_input(&mut self) {
        let path = std::env::temp_dir().join(format!("tmrw-prompt-{}.md", std::process::id()));
        match std::fs::write(&path, self.composer.text()) {
            Ok(()) => {
                self.editing = Some(Place::file(&path.to_string_lossy()));
                self.prompt_file = Some(path);
            }
            Err(error) => self.notice(
                Level::Error,
                crate::narration::editor_failed(self.lang, &error.to_string()),
            ),
        }
    }

    /// Shift+Up, Shift+Down: the next effort the model has, up or down, from the current one.
    fn step_effort(&mut self, up: bool) -> Option<Command> {
        let host = self.host()?;
        let levels = host.efforts(&self.header.model);
        if levels.is_empty() {
            return None;
        }
        let at = self
            .header
            .effort
            .and_then(|effort| levels.iter().position(|level| *level == effort));
        let next = match (at, up) {
            (None, _) => levels.len() / 2,
            (Some(at), true) => (at + 1).min(levels.len() - 1),
            (Some(at), false) => at.saturating_sub(1),
        };
        if Some(next) == at {
            return None;
        }
        self.set_effort(levels[next]);
        self.asked.take()
    }

    /// While the screen of the first launch is up, the keys go to it. Quitting and the permission
    /// mode stay available. Returns whether the screen took `action`.
    fn greet(&mut self, action: &Action) -> bool {
        if matches!(
            action,
            Action::Quit | Action::EndOfInput | Action::CycleMode
        ) {
            return false;
        }
        let Some(panel) = self.welcome.as_mut() else {
            return false;
        };
        match panel.handle(action) {
            WelcomeChoice::Stay => {}
            WelcomeChoice::Skip => self.welcome = None,
            WelcomeChoice::Accept => {
                let (imported, login) = panel.run();
                self.welcome = None;
                if let Some(text) = imported {
                    self.notice(Level::Info, text);
                }
                if login {
                    self.begin_login();
                }
            }
            WelcomeChoice::Adjust => {
                self.welcome = None;
                self.open_config();
            }
        }
        true
    }

    /// A paste: the text, or chips for the image files it is made of.
    fn paste(&mut self, text: &str) {
        let Some(files) = images::pasted_files(Path::new(&self.header.cwd), text) else {
            self.composer.paste(text);
            return;
        };
        let mut chips = Vec::new();
        for (path, mime) in files {
            match images::read_file(&path).and_then(|data| self.attach(mime, data)) {
                Ok(chip) => chips.push(chip),
                Err(error) => self.notice(Level::Warning, format!("Image not attached: {error}")),
            }
        }
        self.composer.paste(&chips.join(" "));
    }

    /// Ctrl+V: the image on the clipboard.
    fn paste_clipboard_image(&mut self) {
        let attached = images::clipboard_image().and_then(|data| self.attach("image/png", data));
        match attached {
            Ok(chip) => self.composer.paste(&chip),
            Err(error) => self.notice(Level::Info, format!("No image pasted: {error}.")),
        }
    }

    /// Attaches an image and says so; returns the chip for the input.
    fn attach(&mut self, mime: &'static str, data: Vec<u8>) -> Result<String, String> {
        let image = self.attachments.add(mime, data)?;
        let (chip, description) = (image.chip(), image.describe());
        self.notice(Level::Info, format!("Attached {description}"));
        Ok(chip)
    }

    /// Esc while a `!` command runs: it is cut, and what it printed so far is lost.
    fn interrupt_shell(&mut self) {
        if self.shell_run.interrupt().is_some() {
            self.conversation.finish_command(ShellOutput {
                ok: false,
                text: "Interrupted".to_owned(),
            });
        }
    }

    /// While the settings are over the conversation, the keys go to them. Quitting and the
    /// permission mode stay available. Returns whether the panel took `action`.
    fn configure(&mut self, action: &Action) -> bool {
        if matches!(
            action,
            Action::Quit | Action::EndOfInput | Action::CycleMode
        ) {
            return false;
        }
        let Some(panel) = self.config.as_mut() else {
            return false;
        };
        match panel.handle(action) {
            Outcome::Stay => {}
            Outcome::Close => self.config = None,
            Outcome::Saved(text) => self.notice(Level::Info, text),
        }
        true
    }

    /// Opens the view of the subagent `id`: the story is asked of the core.
    pub(crate) fn open_agent(&mut self, id: &str, name: &str, running: bool) -> Command {
        let page = AgentPage {
            id: id.to_owned(),
            name: name.to_owned(),
            running,
            draft: String::new(),
        };
        self.pager = Some(Pager::new(page.title(), "Reading the story of the agent…"));
        self.agent_page = Some(page);
        Command::AgentView { id: id.to_owned() }
    }

    /// Whether the view of a subagent that still runs is open.
    pub(crate) fn watches_agent(&self) -> bool {
        self.pager.is_some() && self.agent_page.as_ref().is_some_and(|page| page.running)
    }

    /// Asks again for the story of the subagent the view shows.
    pub(crate) fn refresh_agent_page(&self) -> Option<Command> {
        let page = self.agent_page.as_ref().filter(|_| self.pager.is_some())?;
        Some(Command::AgentView {
            id: page.id.clone(),
        })
    }

    /// Whether the pager shows a subagent: its title carries its own keys.
    pub(crate) fn shows_agent(&self) -> bool {
        self.agent_page.is_some() && self.pager.is_some()
    }

    /// The keys of the view of a subagent: typing writes to it, Enter sends or refreshes, Ctrl+X
    /// Ctrl+K stops it, Esc, ← or Ctrl+C go back to the conversation. Quitting stays the screen's.
    fn read_agent_page(&mut self, action: &Action) -> Read {
        if self.pager.is_none() {
            self.agent_page = None;
        }
        let Some(page) = self.agent_page.as_mut() else {
            return Read::Passed;
        };
        let mut command = None;
        let mut leave = false;
        match action {
            Action::EndOfInput => return Read::Passed,
            Action::Quit | Action::Left => leave = true,
            Action::Insert(c) => page.draft.push(*c),
            Action::Paste(text) => page.draft.push_str(text),
            Action::Backspace => {
                page.draft.pop();
            }
            Action::Submit | Action::Complete => {
                let text = std::mem::take(&mut page.draft);
                command = Some(if text.trim().is_empty() || *action == Action::Complete {
                    page.draft = text;
                    Command::AgentView {
                        id: page.id.clone(),
                    }
                } else {
                    Command::AgentWrite {
                        id: page.id.clone(),
                        text,
                    }
                });
            }
            Action::KillAgents if page.running => {
                command = Some(Command::AgentStop {
                    id: page.id.clone(),
                });
            }
            Action::Interrupt => leave = true,
            _ => {
                self.page(action);
                return Read::Taken(None);
            }
        }
        if leave {
            self.pager = None;
            self.agent_page = None;
        } else if let (Some(page), Some(pager)) = (self.agent_page.as_ref(), self.pager.as_mut()) {
            pager.set_title(page.title());
        }
        Read::Taken(command)
    }

    /// The story of the subagent the view shows, as the journal holds it.
    fn fill_agent_page(&mut self, id: &str, lines: &[tmrw_core::AgentLine], running: bool) {
        let (Some(page), Some(pager)) = (self.agent_page.as_mut(), self.pager.as_mut()) else {
            return;
        };
        if page.id != id {
            return;
        }
        page.running = running;
        let text = lines
            .iter()
            .map(|line| match line.role.as_str() {
                "assistant" => line.text.clone(),
                "tool" => format!("  ⎿ {}", line.text),
                _ => format!("> {}", line.text),
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        pager.replace(page.title(), &text);
    }

    /// While a text is over the conversation, the keys scroll it or close it. Quitting stays
    /// available. Returns whether the pager took `action`.
    fn page(&mut self, action: &Action) -> bool {
        let Some(pager) = self.pager.as_mut() else {
            return false;
        };
        match action {
            Action::Quit | Action::EndOfInput => return false,
            Action::ScrollUp(lines) => pager.scroll_up(*lines),
            Action::ScrollDown(lines) => pager.scroll_down(*lines),
            Action::Up => pager.scroll_up(1),
            Action::Down => pager.scroll_down(1),
            Action::PageUp => pager.page_up(),
            Action::PageDown => pager.page_down(),
            Action::Interrupt | Action::Submit | Action::Insert('q') => self.pager = None,
            _ => {}
        }
        true
    }

    /// What the user does while a permission question is open: the keys go to the dialog, not to
    /// the input.
    fn answer(&mut self, action: Action) -> Option<Command> {
        // A key meant for the input the question just took the place of answers nothing.
        if !self.dialog.settled(Instant::now()) {
            return None;
        }
        if matches!(action, Action::Insert('e')) && !self.dialog.typing() && self.rewrite() {
            return None;
        }
        let decision = match action {
            Action::Insert(ch) => match ch.to_digit(10).and_then(|n| usize::try_from(n).ok()) {
                Some(number) if !self.dialog.typing() => self.dialog.pick(number),
                _ => {
                    self.dialog.insert(ch.encode_utf8(&mut [0; 4]));
                    None
                }
            },
            Action::Paste(text) => {
                self.dialog.insert(&text);
                None
            }
            Action::Backspace => {
                self.dialog.backspace();
                None
            }
            Action::Up => {
                self.dialog.up();
                None
            }
            Action::Down => {
                self.dialog.down();
                None
            }
            Action::Complete => {
                self.dialog.amend();
                None
            }
            Action::Left | Action::Right => {
                self.dialog.turn(matches!(action, Action::Right));
                None
            }
            Action::Submit => self.dialog.confirm(),
            Action::Interrupt => self.dialog.refuse(),
            _ => None,
        };
        decision.and_then(|decision| self.resolve(decision))
    }

    /// What the user does in the form of the agents' questions. One send answers every agent
    /// that asked.
    fn fill(&mut self, action: Action) -> Vec<Command> {
        // A key meant for the input the question just took the place of answers nothing.
        if !self.dialog.settled(Instant::now()) {
            return Vec::new();
        }
        let input = match action {
            Action::Insert(ch) => Input::Key(ch),
            Action::Paste(text) => Input::Paste(text),
            Action::Backspace => Input::Backspace,
            Action::Up => Input::Up,
            Action::Down => Input::Down,
            Action::Left => Input::Previous,
            Action::Right => Input::Next,
            Action::Complete => Input::Note,
            Action::Submit | Action::OpenQuestions => Input::Confirm,
            Action::Interrupt => Input::Refuse,
            _ => return Vec::new(),
        };
        self.dialog
            .answer_form(input)
            .into_iter()
            .map(|Sent { id, answer }| Self::answer_command(id, answer))
            .collect()
    }

    /// The command that carries `answer` to the question `id`: a question parked in the inbox is
    /// settled there, any other goes to the call that waits.
    fn answer_command(id: String, answer: Answer) -> Command {
        match id.strip_prefix(DECISION) {
            Some(decision) => Command::Decide {
                id: decision.to_owned(),
                answer: serde_json::to_value(&answer).unwrap_or_default(),
            },
            None => Command::Permission { id, answer },
        }
    }

    /// The questions parked in the inbox that wait for the user, with the time their
    /// recommendation applies by itself (milliseconds since the epoch), for the gray note of the
    /// dialog and the count of the title.
    pub fn parked(&self) -> impl Iterator<Item = (&str, Option<i64>)> {
        self.parked.iter().map(|(id, due)| (id.as_str(), *due))
    }

    /// Turns what the user decided into the answer for the core.
    fn resolve(&mut self, decision: Decision) -> Option<Command> {
        let Decision {
            id,
            choice,
            rule,
            scope,
            instruction,
        } = decision;
        if let Some(held) = id.strip_prefix(INBOUND) {
            let answer = match choice {
                Choice::Call(CallChoice::Yes) => tmrw_core::InboundAnswer::Approve,
                Choice::Call(CallChoice::Always) => tmrw_core::InboundAnswer::Always,
                _ => tmrw_core::InboundAnswer::Refuse,
            };
            if let Some(desk) = &self.inbound {
                desk.answer(held, answer);
            }
            return None;
        }
        let answer = match choice {
            Choice::Call(CallChoice::Yes) | Choice::EnterPlan(EnterChoice::Enter) => Answer::Allow,
            Choice::Call(CallChoice::Always) => {
                self.remember(rule, scope);
                Answer::Allow
            }
            Choice::Call(CallChoice::No) | Choice::ExitPlan(PlanChoice::KeepPlanning) => {
                Answer::Deny { instruction }
            }
            Choice::EnterPlan(EnterChoice::Decline) => Answer::Deny { instruction: None },
            Choice::ExitPlan(PlanChoice::AcceptEdits) => Answer::AllowIn {
                mode: ApprovedMode::AcceptEdits,
            },
            Choice::ExitPlan(PlanChoice::Manual) => Answer::AllowIn {
                mode: ApprovedMode::Default,
            },
        };
        Some(Self::answer_command(id, answer))
    }

    /// A plan to approve is in front.
    fn reads_plan(&self) -> bool {
        matches!(
            self.dialog.question().map(|question| &question.topic),
            Some(Topic::ExitPlan { .. })
        )
    }

    fn remember(&mut self, rule: Option<String>, scope: RuleScope) {
        let (Some(control), Some(rule)) = (&self.control, rule) else {
            return;
        };
        match control.remember(&rule, scope) {
            Ok(()) if scope == RuleScope::Session => {
                self.notice(Level::Info, format!("Allowed for this session: {rule}"));
            }
            Ok(()) => self.notice(Level::Info, format!("Allowed from now on: {rule}")),
            Err(error) => self.notice(Level::Warning, error),
        }
    }

    /// While a list is open over the conversation (`/model`, `/resume`), the keys go to it: typing
    /// narrows it, Enter chooses, Esc leaves. Quitting stays available. Returns whether the list
    /// took `action`.
    fn choose(&mut self, action: &Action) -> bool {
        let Some(picker) = self.picker.as_mut() else {
            return false;
        };
        match action {
            Action::Quit | Action::EndOfInput => return false,
            // `s` in `/effort`: the level for this session only, as in Claude Code.
            Action::Insert('s') if matches!(picker.chosen(), Some(Picked::Effort(_))) => {
                if let Some(Picked::Effort(effort)) = picker.chosen().cloned() {
                    self.picker = None;
                    self.choose_effort(effort, false);
                }
            }
            // Ctrl+T in `/theme`, as in Claude Code: the code coloured or not.
            Action::Details if matches!(picker.chosen(), Some(Picked::Theme(_))) => {
                self.toggle_syntax();
            }
            Action::Insert(ch) => picker.type_char(*ch),
            Action::Paste(text) => text.chars().for_each(|ch| picker.type_char(ch)),
            Action::Backspace => picker.backspace(),
            Action::Up | Action::ScrollUp(_) | Action::PageUp => picker.up(),
            Action::Down | Action::ScrollDown(_) | Action::PageDown => picker.down(),
            Action::Interrupt => self.picker = None,
            Action::Left => picker.shift_effort(false),
            Action::Right => picker.shift_effort(true),
            Action::Submit => {
                let choice = picker.chosen().cloned();
                let effort = picker.effort().and_then(|(_, effort)| effort);
                self.picker = None;
                match choice {
                    Some(Picked::Model(name)) if name == self.header.model => {
                        if let Some(effort) =
                            effort.filter(|effort| Some(*effort) != self.header.effort)
                        {
                            self.set_effort(effort);
                        }
                    }
                    Some(Picked::Model(name)) => {
                        self.effort_after_switch = effort;
                        self.request(Switch::Picked(name));
                    }
                    Some(Picked::Session(id)) => self.request(Switch::Resume(id)),
                    Some(Picked::ConfirmSwitch(model)) => self.request(Switch::Confirmed(model)),
                    Some(Picked::Effort(effort)) => self.choose_effort(effort, true),
                    Some(Picked::Command(name)) => return self.run_from_palette(&name),
                    Some(Picked::Unfold { palette: true }) => self.open_palette_with(true),
                    Some(Picked::Unfold { palette: false }) => {
                        slash::pick_sessions(self, "", true);
                    }
                    Some(Picked::RewindPoint(back)) => slash::rewind_choices(self, back),
                    Some(Picked::Rewind {
                        back,
                        conversation,
                        code,
                    }) => slash::rewind(self, back, conversation, code),
                    Some(Picked::Prompt(text)) => {
                        self.composer.take();
                        self.composer.paste(&text);
                    }
                    Some(Picked::Task(at)) => slash::show_task(self, at),
                    Some(Picked::StopTasks) => self.ask(Command::StopBackground),
                    Some(Picked::ExportClipboard) => slash::export_to_clipboard(self),
                    Some(Picked::ExportFile) => slash::export_to_file(self, ""),
                    Some(Picked::AddDir { path, remember }) => {
                        let line = match remember {
                            true => format!("/add-dir {REMEMBER} {path}"),
                            false => format!("/add-dir {path}"),
                        };
                        self.asked = self.rerun(line);
                    }
                    Some(Picked::Theme(name)) => match self.set_theme(&name) {
                        Ok(()) => self.notice(Level::Info, format!("Theme set to {name}")),
                        Err(error) => self.notice(Level::Error, error),
                    },
                    Some(Picked::AcceptAuto) => self.accept_auto(),
                    Some(Picked::NeverMind) | None => {}
                }
            }
            _ => {}
        }
        true
    }

    /// The keys of Ctrl+O, while it is open. Scrolling and quitting stay the screen's.
    fn read_transcript(&mut self, action: &Action) -> Read {
        let Some(transcript) = self.transcript.as_mut() else {
            return Read::Passed;
        };
        let conversation = &mut self.conversation;
        // A turn that ended may have folded over the cursor.
        transcript.settle(conversation);
        match action {
            Action::Up | Action::Insert('k') => transcript.step(conversation, false),
            Action::Down | Action::Insert('j') => transcript.step(conversation, true),
            Action::Insert('[') => {
                transcript.jump(conversation, false, |at| conversation.heads_turn(at))
            }
            Action::Insert(']') => {
                transcript.jump(conversation, true, |at| conversation.heads_turn(at))
            }
            Action::Insert('N') => {
                transcript.jump(conversation, false, |at| conversation.fails(at))
            }
            Action::Insert('n') => transcript.jump(conversation, true, |at| conversation.fails(at)),
            Action::Submit => {
                let at = transcript.cursor();
                if let (Some(ordinal), Some(host)) = (conversation.evicted(at), &self.host)
                    && let Some(messages) = host.turn_messages(&self.header.session_id, ordinal)
                {
                    conversation.restore(at, &messages);
                }
                match conversation.open_proof(at) {
                    Some(Some(ProofTarget::Url(target) | ProofTarget::Path(target))) => {
                        if let Err(error) = open_with_system(Path::new(&target)) {
                            self.notice(Level::Error, error.to_string());
                        }
                    }
                    Some(None) => {}
                    None => {
                        if !conversation.toggle_turn(at) {
                            conversation.zoom(at);
                        }
                    }
                }
            }
            Action::Insert('y') => self.clipboard = Some(self.lines.text(transcript.cursor())),
            Action::Insert('e') => self.editing = conversation.place(transcript.cursor()),
            Action::Insert('p') => {
                let text = self.lines.text(transcript.cursor());
                if !text.is_empty() {
                    return Read::Taken(Some(Command::Pin { text }));
                }
            }
            Action::Insert('o') => {
                let Some((call, title)) = conversation.call_at(transcript.cursor()) else {
                    return Read::Taken(None);
                };
                let output = self
                    .host
                    .as_ref()
                    .and_then(|host| host.tool_output(&self.header.session_id, call));
                let text = output.unwrap_or_else(|| {
                    "(The journal holds no output of this call yet.)".to_owned()
                });
                self.pager = Some(Pager::new(title, &text));
            }
            Action::Insert('d') => {
                let snapshot = match conversation.changes_of(transcript.cursor()) {
                    TurnChanges::Nothing => {
                        self.hint = Some(Hint::TurnUnchanged);
                        return Read::Taken(None);
                    }
                    TurnChanges::Outside => None,
                    TurnChanges::Since(snapshot) => Some(snapshot.to_owned()),
                };
                self.close_transcript();
                return Read::Taken(Some(self.ask_review(snapshot)));
            }
            Action::Insert('r') => {
                let prompt = conversation
                    .prompt_of(transcript.cursor())
                    .map(str::to_owned);
                if let Some(prompt) = prompt {
                    self.close_transcript();
                    return Read::Taken(self.rerun(prompt));
                }
            }
            Action::Interrupt | Action::Transcript | Action::Insert('q') => self.close_transcript(),
            Action::Quit
            | Action::EndOfInput
            | Action::CycleMode
            | Action::ScrollUp(_)
            | Action::ScrollDown(_)
            | Action::PageUp
            | Action::PageDown => return Read::Passed,
            _ => {}
        }
        Read::Taken(None)
    }

    /// Asks the core for the review of the turn of `snapshot`, or of the last turn that changed
    /// files: it opens when it comes.
    pub(crate) fn ask_review(&mut self, snapshot: Option<String>) -> Command {
        self.review_asked = true;
        Command::Review { snapshot }
    }

    pub(crate) fn review(&self) -> Option<&Review> {
        self.review.as_ref()
    }

    /// The keys of the review, while it is open. Quitting stays the screen's.
    fn read_review(&mut self, action: &Action) -> Read {
        let Some(review) = self.review.as_mut() else {
            return Read::Passed;
        };
        if matches!(action, Action::Quit | Action::EndOfInput) {
            return Read::Passed;
        }
        match review.handle(action) {
            Asked::Nothing => {}
            Asked::Close => self.review = None,
            Asked::Comment(place) => {
                self.review = None;
                self.composer.paste(&place);
            }
            Asked::Revert { path, hunk } => {
                let snapshot = review.snapshot().map(str::to_owned);
                if self.is_running() {
                    self.hint = Some(Hint::TurnRunning);
                    return Read::Taken(None);
                }
                return Read::Taken(Some(Command::Revert {
                    path,
                    hunk,
                    snapshot,
                }));
            }
        }
        Read::Taken(None)
    }

    /// The core answered with the review of the last turn that changed files: it opens if it
    /// was asked, or follows if it is open.
    fn reviewed(&mut self, review: &Result<TurnReview, SnapshotError>, snapshot: Option<&str>) {
        let asked = std::mem::take(&mut self.review_asked);
        let review = match review {
            Ok(review) => review,
            Err(error) => {
                slash::failed(self, FilesRequest::Diff(DiffScope::LastTurn), error.clone());
                return;
            }
        };
        match self.review.as_mut() {
            Some(open) if open.snapshot() == snapshot => open.update(review.clone()),
            // The review of another turn: the one open stays.
            Some(_) => {}
            None if !asked => {}
            None if review.is_empty() => {
                self.notice(Level::Info, words::review::no_review(self.lang))
            }
            None => {
                self.review = Some(Review::new(review.clone(), snapshot.map(str::to_owned)));
                self.suggestions = None;
            }
        }
    }

    /// Back from Ctrl+O to the story.
    fn close_transcript(&mut self) {
        if let Some(transcript) = self.transcript.take() {
            transcript.close(&mut self.conversation);
        }
    }

    /// `r` in Ctrl+O: the prompt of a turn goes again, as typed, once no turn runs.
    fn rerun(&mut self, prompt: String) -> Option<Command> {
        if self.is_running() || !self.queue.is_empty() || self.preparing.is_some() {
            self.hint = Some(Hint::TurnRunning);
            return None;
        }
        self.send(prompt)
    }

    /// Enter on an input that holds only the letter of what the last interruption left to
    /// choose: `r` resumes the turn, `u` undoes it, `s` stops the background tasks too. Any
    /// longer text is a new instruction, sent as such.
    fn after_interrupt(&mut self, action: &Action) -> Read {
        if !matches!(action, Action::Submit) {
            return Read::Passed;
        }
        let (Some(mut choices), Some(key)) = (self.interruption(), self.composer.single()) else {
            return Read::Passed;
        };
        let Some(choice) = choices.take(key) else {
            return Read::Passed;
        };
        self.composer.take();
        self.suggestions = None;
        match choice {
            AfterInterrupt::Resume => {
                self.interrupted = None;
                Read::Taken(self.resume_turn())
            }
            AfterInterrupt::Undo => {
                self.offer(choices);
                self.ask_files(FilesRequest::Undo);
                Read::Taken(self.asked.take())
            }
            AfterInterrupt::Stop => {
                self.offer(choices);
                Read::Taken(Some(Command::StopBackground))
            }
        }
    }

    /// Enter on an input that holds only `i` or `n` while the service is offered: the answer
    /// goes to the host, which keeps it, and the offer leaves.
    fn answer_service_offer(&mut self, action: &Action) -> bool {
        let install = match (action, self.composer.single()) {
            (Action::Submit, Some('i')) => true,
            (Action::Submit, Some('n')) => false,
            _ => return false,
        };
        let Some(offer) = self.service_offer.take() else {
            return false;
        };
        self.composer.take();
        self.suggestions = None;
        match offer.answer(install) {
            Ok(()) => self.notice(
                Level::Info,
                words::footer::service_answered(self.lang(), install),
            ),
            Err(error) => self.notice(Level::Error, error),
        }
        true
    }

    /// Goes on with the turn the user interrupted: a turn opens on the core's own prompt.
    fn resume_turn(&mut self) -> Option<Command> {
        if self.stopped {
            return None;
        }
        if self.busy.is_some() {
            self.hint = Some(Hint::FilesBusy);
            return None;
        }
        if self.shell_run.is_busy() {
            self.hint = Some(Hint::ShellRunning);
            return None;
        }
        self.conversation
            .say(words::interruption::resumed(self.lang()).to_owned());
        self.turn_started = Some(Instant::now());
        self.viewport.follow();
        Some(Command::Resume)
    }

    /// The keys of the point of resumption, on an empty input: the arrows choose a session and
    /// Enter resumes it. Once the user types, the keys are the input's.
    fn resume(&mut self, action: &Action) -> bool {
        if !self.resume_armed() {
            return false;
        }
        let Some(point) = self.resume_point.as_mut() else {
            return false;
        };
        match action {
            Action::Up => point.up(),
            Action::Down => point.down(),
            Action::Submit => {
                let id = point.chosen().to_owned();
                self.request(Switch::Resume(id));
            }
            _ => return false,
        }
        true
    }

    /// While a list of suggestions is under the input, the arrows move in it, Tab takes the
    /// suggestion, and so does Enter unless the word is already the suggestion, which Enter then
    /// sends. Esc sends the list away until the text changes. Returns whether the list took
    /// `action`.
    fn navigate(&mut self, action: &Action) -> bool {
        let Some(suggestions) = self.suggestions.as_mut() else {
            return false;
        };
        match action {
            Action::Up => suggestions.up(),
            Action::Down => suggestions.down(),
            Action::Complete => suggestions.accept(&mut self.composer),
            Action::Submit if !suggestions.is_typed_in_full() => {
                suggestions.accept(&mut self.composer);
            }
            Action::Interrupt => {
                self.dismissed = Some(self.composer.text());
                self.suggestions = None;
                return true;
            }
            _ => return false,
        }
        // The input changed with the choice: the list is worked out again, but not when the
        // cursor only moved in it.
        if !matches!(action, Action::Up | Action::Down) {
            self.refresh_suggestions();
        }
        true
    }

    /// The images under the input: ↓ from the last line selects them (Claude Code's `Attachments`
    /// context), ←→ move, Tab previews, Delete or Backspace removes the image and its chip, ↓ or
    /// Esc goes back. Any other key goes back and acts in the input.
    fn select_image(&mut self, action: &Action) -> bool {
        if !self.attachments.is_selecting() {
            let last_line = self.composer.cursor().0 + 1 == self.composer.lines().len();
            return matches!(action, Action::Down)
                && last_line
                && self.browsing.is_none()
                && self.attachments.select(&self.composer.text());
        }
        match action {
            Action::Left => self.attachments.step(false),
            Action::Right => self.attachments.step(true),
            Action::Complete => {
                if let Some(image) = self.attachments.selected() {
                    let description = image.describe();
                    self.notice(Level::Info, description);
                }
            }
            Action::Delete | Action::Backspace => {
                if let Some(chip) = self.attachments.remove_selected() {
                    self.composer.remove(&chip);
                    self.notice(Level::Info, format!("Removed {chip}"));
                }
            }
            Action::Down | Action::Interrupt => self.attachments.leave(),
            _ => {
                self.attachments.leave();
                return false;
            }
        }
        true
    }

    pub(crate) fn attachments(&self) -> &Attachments {
        &self.attachments
    }

    /// Works out the suggestions for the word before the cursor.
    fn refresh_suggestions(&mut self) {
        let text = self.composer.text();
        if self.dismissed.as_deref() == Some(text.as_str()) {
            self.suggestions = None;
            return;
        }
        self.dismissed = None;
        let hosted = self
            .commands
            .as_ref()
            .map(|commands| commands.menu())
            .unwrap_or_default();
        let resources = self
            .mcp
            .as_ref()
            .map(|mcp| mcp.resources())
            .unwrap_or_default();
        self.suggestions = Suggestions::compute_with(
            &self.composer,
            &slash::catalog(hosted, self.lang),
            self.files.as_ref(),
            &resources,
        );
    }

    /// Enter, or Ctrl+Q (`after_turn`): during a turn, the input waits for its end instead of
    /// steering it.
    fn submit(&mut self, queuing: Queuing) -> Option<Command> {
        if self.composer.continue_line() || self.composer.is_empty() {
            return None;
        }
        let line = self.composer.text();
        // The code `/login` waits for goes to the host, not to the conversation; a command
        // instead gives the login up.
        if std::mem::take(&mut self.awaiting_code) && !line.trim_start().starts_with('/') {
            self.composer.take();
            if let Some(login) = &self.login {
                login.finish(line.trim().to_owned());
                self.notice(Level::Info, "Checking the code…");
            }
            return None;
        }
        if let Some(command) = line.strip_prefix('!') {
            self.submit_shell(command.trim());
            return None;
        }
        if line.trim() == "/skills" && self.open_skills() {
            return None;
        }
        if line.trim() == "/memory" && self.open_memory() {
            return None;
        }
        if line.trim() == "/permissions" && self.open_permissions() {
            return None;
        }
        if self.ask_add_dir(&line) {
            return None;
        }
        match slash::dispatch(self, &line) {
            Dispatch::Prompt => {
                if let Some(host) = &self.host {
                    host.remember_prompt(&self.header.session_id, line.trim_end());
                }
            }
            Dispatch::Ran => {
                self.composer.take();
                return self.asked.take();
            }
            Dispatch::Unknown => return None,
        }
        if self.stopped {
            return None;
        }
        if self.is_running() || !self.queue.is_empty() || self.preparing.is_some() {
            return self.enqueue(queuing);
        }
        if self.busy.is_some() {
            self.hint = Some(Hint::FilesBusy);
            return None;
        }
        if self.shell_run.is_busy() {
            self.hint = Some(Hint::ShellRunning);
            return None;
        }
        let text = self.composer.take();
        let attached = self.attachments.take_in(&text);
        self.send_with(text, attached.iter().map(images::Image::source).collect())
    }

    /// `/add-dir <path>` of the host: as in Claude Code, the directory is added once the person
    /// says whether for this session only or remembered in the local settings too.
    fn ask_add_dir(&mut self, line: &str) -> bool {
        let Some(path) = line
            .trim()
            .strip_prefix("/add-dir")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .map(str::trim)
            .filter(|path| !path.is_empty() && !path.starts_with(REMEMBER))
        else {
            return false;
        };
        if !self.knows_command("add-dir") {
            return false;
        }
        let path = path.to_owned();
        self.composer.take();
        let items = vec![
            Item::new(
                Picked::AddDir {
                    path: path.clone(),
                    remember: false,
                },
                "Yes, for this session",
                "",
            ),
            Item::new(
                Picked::AddDir {
                    path: path.clone(),
                    remember: true,
                },
                "Yes, and remember this directory",
                "",
            ),
            Item::new(Picked::NeverMind, "No", ""),
        ];
        self.pick(Picker::new(
            format!("Add directory to workspace: {path}"),
            items,
        ));
        true
    }

    /// A `!` line: `command` runs in the shell of the project. It waits for a turn to end, as the
    /// input does, and stays in the input with a hint while another command runs.
    fn submit_shell(&mut self, command: &str) {
        if command.is_empty() {
            return;
        }
        if self.is_running() {
            self.hint = Some(Hint::TurnRunning);
            return;
        }
        if self.shell_run.is_busy() {
            self.hint = Some(Hint::ShellRunning);
            return;
        }
        self.composer.take();
        if self.shell.is_none() {
            self.notice(Level::Warning, "! is not available in this session.");
            return;
        }
        self.conversation.run_command(command);
        self.viewport.follow();
        self.shell_run.begin(command);
    }
}

/// What the model is told of a big intention framed in the session (the built-in method).
const FRAMING: &str = "This is a big intention: frame it before any change. Ask every open \
     question the code and the request do not settle in one AskUserQuestion call (up to four, \
     the recommended option first), then present a short plan with ExitPlanMode and wait for its \
     approval.";

/// The word of `/add-dir` that also saves the directory in the local settings.
const REMEMBER: &str = "--remember";

/// What the model is asked for an agent that "Generate with Claude" describes: the file of the
/// agent, in Claude Code's format, in `dir`.
fn generation_prompt(dir: &Path, description: &str) -> String {
    format!(
        "Create a Claude Code subagent from this description of what it should do and when it \
         should be used:\n\n{description}\n\nChoose a short identifier (3-50 characters: \
         lowercase letters, numbers and hyphens) that no other agent uses, and write the agent to \
         {dir}/<identifier>.md: a YAML frontmatter with `name` (the identifier), `description` \
         (when to use the agent, starting with \"Use this agent when\", with examples), and \
         `tools` only if the agent needs fewer than all of them, then the agent's system prompt in \
         the second person: an expert persona, its responsibilities, its method, how it checks \
         its work and what it returns. Then say in one line what you created.",
        dir = dir.display()
    )
}

/// What reads the `statusMessage` of the hook that runs.
#[derive(Clone)]
struct WaitingOn(Arc<dyn Fn() -> Option<String> + Send + Sync>);

impl std::fmt::Debug for WaitingOn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WaitingOn")
    }
}

/// `ultrathink` stands as a word of `text`, as Claude Code reads it: the core raises the turn to
/// xhigh.
fn asks_deeper(text: &str) -> bool {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|word| word.eq_ignore_ascii_case("ultrathink"))
}

/// Opens `path` with the opener of the system (`open` on macOS, `xdg-open` elsewhere), without
/// waiting for it.
pub(crate) fn open_with_system(path: &Path) -> std::io::Result<()> {
    let opener = match cfg!(target_os = "macos") {
        true => "open",
        false => "xdg-open",
    };
    std::process::Command::new(opener)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tmrw_core::{Question, SessionId, Topic};
    use tmrw_provider::StopReason;

    use super::*;
    use crate::conversation::Entry;

    fn app() -> App {
        App::new(Header {
            model: "claude-sonnet-4-5".into(),
            session_id: "0123456789abcdef".into(),
            permission_mode: "default".into(),
            cwd: "/work".into(),
            effort: None,
        })
        .with_depth(tmrw_core::Depth::Direct)
    }

    #[derive(Debug)]
    struct Offer(std::sync::Mutex<Vec<bool>>);

    impl crate::host::ServiceOffer for Offer {
        fn answer(&self, install: bool) -> Result<(), String> {
            self.0.lock().unwrap().push(install);
            Ok(())
        }
    }

    #[test]
    fn the_offer_of_the_service_takes_i_or_n_then_enter_and_leaves() {
        let offer = Arc::new(Offer(Default::default()));
        let mut app = app().with_service_offer(offer.clone());
        assert!(app.offers_service());
        type_text(&mut app, "is");
        app.apply(Action::Submit);
        assert!(app.offers_service(), "a longer text is a prompt");
        app.composer.take();
        type_text(&mut app, "i");
        app.apply(Action::Submit);
        assert!(!app.offers_service());
        assert!(app.composer.is_empty());
        assert_eq!(*offer.0.lock().unwrap(), vec![true]);
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.apply(Action::Insert(ch));
        }
    }

    fn turn_end() -> Event {
        Event::TurnEnd {
            session_id: SessionId("s".into()),
            stop_reason: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                ..Usage::default()
            },
        }
    }

    #[test]
    fn submitting_sends_the_prompt_and_starts_a_turn() {
        let mut app = app();
        type_text(&mut app, "hello");

        let command = app.apply(Action::Submit);

        assert_eq!(
            command,
            Some(Command::Prompt {
                text: "hello".into(),
                images: Vec::new(),
            })
        );
        assert!(app.is_running());
        assert!(app.composer().is_empty());
        assert_eq!(app.conversation().entries().len(), 1);
    }

    #[test]
    fn a_stopped_agent_leaves_the_input_untouched() {
        let mut app = app();
        app.agent_stopped();
        type_text(&mut app, "lost?");

        assert_eq!(app.apply(Action::Submit), None);

        assert_eq!(app.composer().text(), "lost?");
    }

    #[test]
    fn the_host_reports_through_updates() {
        let mut app = app();

        app.update(Update::Status(Some("MCP: connecting a".into())));
        app.update(Update::Notice(Level::Warning, "a failed".into()));
        assert_eq!(app.status(), Some("MCP: connecting a"));
        assert_eq!(app.conversation().entries().len(), 1);

        app.update(Update::Status(None));
        assert_eq!(app.status(), None);
    }

    #[test]
    fn an_empty_input_sends_nothing() {
        let mut app = app();
        assert_eq!(app.apply(Action::Submit), None);
        assert!(!app.is_running());
    }

    #[test]
    fn a_prompt_during_a_turn_goes_to_the_queue_of_the_core() {
        let mut app = app();
        type_text(&mut app, "one");
        app.apply(Action::Submit);
        type_text(&mut app, "two");

        assert_eq!(
            app.apply(Action::Submit),
            Some(Command::Enqueue {
                text: "two".into(),
                images: Vec::new(),
                after_turn: false,
                prepared: None,
                now: false,
            })
        );

        assert!(app.composer().is_empty());
        assert_eq!(app.conversation().entries().len(), 1, "the core shows it");
    }

    #[test]
    fn ctrl_q_holds_the_prompt_for_the_end_of_the_turn_and_sends_when_idle() {
        let mut app = app();
        type_text(&mut app, "one");
        assert!(matches!(
            app.apply(Action::QueueAfterTurn),
            Some(Command::Prompt { .. })
        ));
        type_text(&mut app, "two");

        assert_eq!(
            app.apply(Action::QueueAfterTurn),
            Some(Command::Enqueue {
                text: "two".into(),
                images: Vec::new(),
                after_turn: true,
                prepared: None,
                now: false,
            })
        );
    }

    /// The queue the core tells of, with the prompts `texts`.
    fn queue_of(texts: &[&str]) -> Event {
        let prompts = texts
            .iter()
            .enumerate()
            .map(|(id, text)| serde_json::json!({"id": id, "text": text}))
            .collect::<Vec<_>>();
        Event::Queue {
            session_id: SessionId("s".into()),
            prompts: serde_json::from_value(serde_json::Value::Array(prompts)).unwrap(),
        }
    }

    #[test]
    fn up_on_an_empty_input_takes_the_last_queued_prompt_back() {
        let mut app = app();
        type_text(&mut app, "one");
        app.apply(Action::Submit);
        app.on_event(&queue_of(&["two", "three"]));

        assert_eq!(
            app.apply(Action::Up),
            Some(Command::Unqueue { id: 1, to: None })
        );

        assert_eq!(app.composer().text(), "three");
        assert_eq!(app.queued().len(), 1);
        assert_eq!(app.apply(Action::Up), None, "the input is not empty");
    }

    #[test]
    fn a_prompt_that_mentions_files_is_read_then_queued_as_typed() {
        let mut app = app();
        type_text(&mut app, "one");
        app.apply(Action::Submit);
        type_text(&mut app, "read @src/main.rs");

        assert_eq!(app.apply(Action::Submit), None);
        assert!(app.take_mentions().is_some());
        type_text(&mut app, "and @b.rs");
        assert_eq!(app.apply(Action::QueueAfterTurn), None);
        assert_eq!(app.hint(), Some(Hint::Preparing), "one at a time");
        assert_eq!(app.composer().text(), "and @b.rs");

        assert_eq!(
            app.finish_mentions("read @src/main.rs\n<main.rs>".into()),
            Some(Command::Enqueue {
                text: "read @src/main.rs".into(),
                images: Vec::new(),
                after_turn: false,
                prepared: Some("read @src/main.rs\n<main.rs>".into()),
                now: false,
            })
        );
        assert!(app.is_running(), "the turn still runs");
        assert_eq!(app.conversation().entries().len(), 1, "the core shows it");
    }

    #[test]
    fn a_delivered_prompt_steers_the_turn_or_opens_its_own() {
        let mut app = app();
        type_text(&mut app, "one");
        app.apply(Action::Submit);
        let delivered = |text: &str, delivery| Event::Delivered {
            session_id: SessionId("s".into()),
            text: text.into(),
            delivery,
        };

        app.on_event(&delivered("also two", Delivery::Steered));
        app.on_event(&Event::TurnEnd {
            session_id: SessionId("s".into()),
            stop_reason: tmrw_provider::StopReason::EndTurn,
            usage: Usage::default(),
        });
        app.on_event(&delivered("three", Delivery::Turn));

        assert!(app.is_running());
        let users = app
            .conversation()
            .entries()
            .iter()
            .filter(|entry| matches!(entry, Entry::User(_)))
            .count();
        assert_eq!(users, 3);
    }

    #[test]
    fn escape_interrupts_only_a_running_turn() {
        let mut app = app();
        assert_eq!(app.apply(Action::Interrupt), None);

        type_text(&mut app, "go");
        app.apply(Action::Submit);
        assert_eq!(app.apply(Action::Interrupt), Some(Command::Interrupt));
    }

    #[test]
    fn the_turn_ends_with_the_event_and_the_usage_adds_up() {
        let mut app = app();
        type_text(&mut app, "go");
        app.apply(Action::Submit);

        app.on_event(&turn_end());
        app.on_event(&turn_end());

        assert!(!app.is_running());
        let (usage, cost) = app.totals();
        assert_eq!(usage.input_tokens, 20);
        assert!(cost.is_some());
    }

    #[test]
    fn ctrl_c_twice_quits_and_any_other_action_disarms_it() {
        let mut app = app();
        app.apply(Action::Quit);
        assert_eq!(app.hint(), Some(Hint::QuitArmed));
        app.apply(Action::Insert('x'));
        app.apply(Action::Quit);
        assert!(!app.should_quit());
        assert!(
            app.composer.is_empty(),
            "the first Ctrl+C clears what is typed"
        );

        app.apply(Action::Quit);
        assert!(!app.should_quit());
        app.apply(Action::Quit);
        assert!(app.should_quit());
    }

    #[test]
    fn ctrl_d_quits_on_an_empty_input_and_deletes_otherwise() {
        let mut app = app();
        type_text(&mut app, "ab");
        app.apply(Action::LineStart);
        app.apply(Action::EndOfInput);
        assert!(!app.should_quit());
        assert_eq!(app.composer().text(), "b");

        app.apply(Action::Delete);
        app.apply(Action::EndOfInput);
        assert!(app.should_quit());
    }

    #[derive(Default)]
    struct Fake {
        saved: Mutex<Vec<String>>,
        scopes: Mutex<Vec<RuleScope>>,
        fails: bool,
        /// What Shift+Tab gives; `acceptEdits` when unset.
        cycle: Option<crate::Cycle>,
    }

    impl PermissionControl for Fake {
        fn remember(&self, rule: &str, scope: RuleScope) -> Result<(), String> {
            self.saved.lock().unwrap().push(rule.to_owned());
            self.scopes.lock().unwrap().push(scope);
            if self.fails {
                Err("read-only".into())
            } else {
                Ok(())
            }
        }

        fn cycle_mode(&self) -> crate::Cycle {
            self.cycle
                .clone()
                .unwrap_or_else(|| crate::Cycle::To("acceptEdits".into()))
        }

        fn accept_auto(&self) -> Result<String, String> {
            Ok("auto".into())
        }

        fn mode(&self) -> String {
            "plan".into()
        }

        fn may_attach(&self, _path: &Path) -> bool {
            true
        }
    }

    fn request(id: &str, rule: Option<&str>) -> Event {
        Event::PermissionRequest {
            session_id: SessionId("s".into()),
            id: id.into(),
            question: Question {
                tool: "Bash".into(),
                agent: None,
                topic: tmrw_core::Topic::Call {
                    summary: "cargo test".into(),
                    reason: "needs approval".into(),
                    rule: rule.map(str::to_owned),
                    caution: None,
                },
            },
            call: None,
            agent: None,
        }
    }

    /// A turn whose `Edit` call `t1` asks to change `a.rs`.
    fn asking_to_edit() -> App {
        let mut app = app();
        type_text(&mut app, "go");
        app.apply(Action::Submit);
        app.on_event(&Event::ToolCall {
            session_id: SessionId("s".into()),
            id: "t1".into(),
            name: "Edit".into(),
            input: serde_json::json!({
                "file_path": "src/a.rs", "old_string": "let x = 1;", "new_string": "let x = 2;"
            }),
        });
        app.on_event(&Event::PermissionRequest {
            session_id: SessionId("s".into()),
            id: "perm-1".into(),
            question: Question {
                tool: "Edit".into(),
                agent: None,
                topic: tmrw_core::Topic::Call {
                    summary: "src/a.rs".into(),
                    reason: "needs approval".into(),
                    rule: None,
                    caution: None,
                },
            },
            call: Some("t1".into()),
            agent: None,
        });
        app.settle_dialog();
        app
    }

    #[test]
    fn e_rewrites_the_proposed_edit_in_the_editor_and_allows_it_with_the_users_text() {
        let mut app = asking_to_edit();

        assert_eq!(app.apply(Action::Insert('e')), None);
        assert!(app.take_editor().is_some(), "the editor opens");
        let path = app.rewriting.as_ref().unwrap().file().to_owned();
        assert_eq!(path.file_name().unwrap(), "a.rs");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "let x = 2;");
        std::fs::write(&path, "let x = 3;\n").unwrap();

        assert_eq!(
            app.edited(Ok(())),
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Edited {
                    updated_input: serde_json::json!({
                        "file_path": "src/a.rs", "old_string": "let x = 1;", "new_string": "let x = 3;"
                    }),
                },
            })
        );
        assert!(!app.dialog().is_open(), "the question is answered");
        assert!(!path.exists());
    }

    #[test]
    fn an_edit_left_as_it_was_keeps_the_question_open() {
        let mut app = asking_to_edit();
        app.apply(Action::Insert('e'));
        app.take_editor();

        assert_eq!(app.edited(Ok(())), None);
        assert!(app.dialog().is_open());
        assert_eq!(
            app.apply(Action::Submit),
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Allow,
            })
        );
    }

    fn asking(control: Arc<Fake>) -> App {
        let mut app = app().with_control(control);
        type_text(&mut app, "go");
        app.apply(Action::Submit);
        app.on_event(&request("perm-1", Some("Bash(cargo test:*)")));
        app.settle_dialog();
        app
    }

    #[test]
    fn a_key_that_comes_right_after_the_question_answers_nothing() {
        let mut app = app().with_control(Arc::new(Fake::default()));
        type_text(&mut app, "go");
        app.apply(Action::Submit);
        app.on_event(&request("perm-1", Some("Bash(cargo test:*)")));

        assert_eq!(app.apply(Action::Submit), None);
        assert!(app.dialog().is_open());
    }

    #[test]
    fn a_request_opens_the_dialog_and_the_keys_stop_reaching_the_input() {
        let mut app = asking(Arc::new(Fake::default()));
        assert!(app.dialog().is_open());

        app.apply(Action::Insert('x'));
        app.apply(Action::Left);

        assert!(app.composer().is_empty());
        assert!(app.dialog().is_open());
    }

    #[test]
    fn yes_allows_the_call() {
        let mut app = asking(Arc::new(Fake::default()));

        let command = app.apply(Action::Submit);

        assert_eq!(
            command,
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Allow
            })
        );
        assert!(!app.dialog().is_open());
    }

    #[test]
    fn the_questions_wait_in_line_and_say_so() {
        let mut app = asking(Arc::new(Fake::default()));
        app.on_event(&request("perm-2", None));
        assert_eq!(app.dialog().position(), (1, 2));

        app.apply(Action::Insert('1'));

        assert_eq!(app.dialog().position(), (1, 1));
        assert!(matches!(
            app.dialog().question().unwrap().topic,
            Topic::Call { rule: None, .. }
        ));
    }

    #[test]
    fn escape_answers_no_without_an_instruction() {
        let mut app = asking(Arc::new(Fake::default()));

        let command = app.apply(Action::Interrupt);

        assert_eq!(
            command,
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Deny { instruction: None }
            })
        );
    }

    #[test]
    fn no_carries_what_the_user_typed() {
        let mut app = asking(Arc::new(Fake::default()));

        assert_eq!(app.apply(Action::Insert('3')), None);
        app.apply(Action::Paste("run it with --lib".into()));
        let command = app.apply(Action::Submit);

        assert_eq!(
            command,
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Deny {
                    instruction: Some("run it with --lib".into())
                }
            })
        );
    }

    fn plan_asked(app: &mut App) {
        type_text(app, "go");
        app.apply(Action::Submit);
        app.on_event(&Event::PermissionRequest {
            session_id: SessionId("s".into()),
            id: "perm-1".into(),
            question: Question {
                tool: "ExitPlanMode".into(),
                agent: None,
                topic: Topic::ExitPlan {
                    plan: Some((1..=60).map(|n| format!("{n}\n")).collect()),
                    file: None,
                },
            },
            call: None,
            agent: None,
        });
        app.settle_dialog();
    }

    #[test]
    fn an_approved_plan_names_the_mode_the_work_goes_on_in() {
        for (key, mode) in [
            ('1', ApprovedMode::AcceptEdits),
            ('2', ApprovedMode::Default),
        ] {
            let mut app = app().with_control(Arc::new(Fake::default()));
            plan_asked(&mut app);

            assert_eq!(app.apply(Action::Insert(key)), None, "a digit only selects");
            let command = app.apply(Action::Submit);

            assert_eq!(
                command,
                Some(Command::Permission {
                    id: "perm-1".into(),
                    answer: Answer::AllowIn { mode },
                })
            );
        }
    }

    #[test]
    fn the_page_keys_scroll_a_plan_and_not_the_conversation() {
        let mut app = app().with_control(Arc::new(Fake::default()));
        plan_asked(&mut app);

        app.apply(Action::PageDown);
        app.apply(Action::PageDown);
        app.apply(Action::PageUp);

        assert_eq!(app.dialog().scroll(), PLAN_PAGE);
    }

    #[test]
    fn always_saves_the_rule_then_allows() {
        let control = Arc::new(Fake::default());
        let mut app = asking(control.clone());

        let command = app.apply(Action::Insert('2'));

        assert_eq!(
            command,
            Some(Command::Permission {
                id: "perm-1".into(),
                answer: Answer::Allow
            })
        );
        assert_eq!(*control.saved.lock().unwrap(), ["Bash(cargo test:*)"]);
        assert_eq!(*control.scopes.lock().unwrap(), [RuleScope::LocalSettings]);
        assert_eq!(
            app.conversation().entries().len(),
            2,
            "the prompt and the notice"
        );
    }

    #[test]
    fn tab_edits_the_rule_and_its_scope_and_enter_saves_what_is_shown() {
        let control = Arc::new(Fake::default());
        let mut app = asking(control.clone());

        app.apply(Action::Down);
        app.apply(Action::Complete);
        app.apply(Action::Backspace);
        app.apply(Action::Backspace);
        app.apply(Action::Backspace);
        type_text(&mut app, ")");
        app.apply(Action::Complete);
        app.apply(Action::Complete);
        let command = app.apply(Action::Submit);

        assert!(matches!(
            command,
            Some(Command::Permission {
                answer: Answer::Allow,
                ..
            })
        ));
        assert_eq!(*control.saved.lock().unwrap(), ["Bash(cargo test)"]);
        assert_eq!(*control.scopes.lock().unwrap(), [RuleScope::Session]);
    }

    #[test]
    fn a_rule_that_cannot_be_saved_still_allows_the_call_and_warns() {
        let control = Arc::new(Fake {
            fails: true,
            ..Fake::default()
        });
        let mut app = asking(control);

        let command = app.apply(Action::Insert('2'));

        assert!(matches!(
            command,
            Some(Command::Permission {
                answer: Answer::Allow,
                ..
            })
        ));
        assert!(app.conversation().entries().iter().any(|entry| matches!(
            entry,
            Entry::Notice {
                level: Level::Warning,
                ..
            }
        )));
    }

    #[test]
    fn without_a_host_control_there_is_no_always_choice() {
        let mut app = app();
        type_text(&mut app, "go");
        app.apply(Action::Submit);
        app.on_event(&request("perm-1", Some("Bash(cargo test:*)")));

        assert_eq!(
            app.dialog().choices(),
            [Choice::Call(CallChoice::Yes), Choice::Call(CallChoice::No)]
        );
    }

    #[test]
    fn the_end_of_the_turn_drops_the_questions_left() {
        let mut app = asking(Arc::new(Fake::default()));

        app.on_event(&turn_end());

        assert!(!app.dialog().is_open());
    }

    #[test]
    fn shift_tab_shows_the_next_mode_and_does_nothing_without_a_host() {
        let mut app = app();
        app.apply(Action::CycleMode);
        assert_eq!(app.header().permission_mode, "default");

        let mut app = app.with_control(Arc::new(Fake::default()));
        app.apply(Action::CycleMode);
        assert_eq!(app.header().permission_mode, "acceptEdits");
    }

    #[test]
    fn the_auto_mode_asks_its_accord_and_a_refusal_keeps_the_mode() {
        let fake = Fake {
            cycle: Some(crate::Cycle::Consent),
            ..Fake::default()
        };
        let mut app = app().with_control(Arc::new(fake));
        app.apply(Action::CycleMode);
        assert_eq!(app.header().permission_mode, "default", "nothing yet");
        assert!(app.picker().is_some_and(|p| p.note().is_some()));
        app.apply(Action::Interrupt);
        assert!(app.picker().is_none());
        assert_eq!(app.header().permission_mode, "default");

        app.apply(Action::CycleMode);
        app.apply(Action::Submit);
        assert_eq!(app.header().permission_mode, "auto");
    }

    #[test]
    fn shift_tab_says_why_it_passed_the_auto_mode_by() {
        let fake = Fake {
            cycle: Some(crate::Cycle::Skipped {
                mode: "default".into(),
                why: AutoUnavailable::FastMode,
            }),
            ..Fake::default()
        };
        let mut app = app().with_control(Arc::new(fake));
        app.apply(Action::CycleMode);
        assert_eq!(app.header().permission_mode, "default");
        assert_eq!(app.auto_skipped(), Some(AutoUnavailable::FastMode));
        assert_eq!(
            crate::mode::unavailable(AutoUnavailable::FastMode, tmrw_config::Lang::Fr),
            "auto indisponible : le mode rapide est actif"
        );
    }

    #[test]
    fn a_tool_result_shows_the_mode_a_tool_switched_to() {
        let mut app = app();
        let result = Event::ToolResult {
            session_id: SessionId("s".into()),
            id: "t".into(),
            content: "Entered plan mode.".into(),
            is_error: false,
            refusal: None,
            masked: 0,
        };
        app.on_event(&result);
        assert_eq!(
            app.header().permission_mode,
            "default",
            "no host, no change"
        );

        let mut app = app.with_control(Arc::new(Fake::default()));
        app.on_event(&result);
        assert_eq!(app.header().permission_mode, "plan");
    }

    #[test]
    fn the_mode_changes_even_while_a_question_is_open() {
        let mut app = asking(Arc::new(Fake::default()));

        app.apply(Action::CycleMode);

        assert_eq!(app.header().permission_mode, "acceptEdits");
        assert!(app.dialog().is_open());
    }

    #[test]
    fn a_stopped_agent_takes_no_more_prompts() {
        let mut app = app();
        app.agent_stopped();

        assert_eq!(app.send("hello".into()), None);
        assert_eq!(app.conversation().entries().len(), 1, "the notice only");
    }

    #[test]
    fn tab_and_enter_take_the_suggested_command_and_enter_runs_it_once_it_is_typed() {
        let mut app = app();
        type_text(&mut app, "/mo");
        assert!(app.suggestions().is_some());

        app.apply(Action::Complete);
        assert!(app.composer().text().starts_with("/model"));

        app.composer.take();
        type_text(&mut app, "/res");
        assert_eq!(app.apply(Action::Submit), None);
        assert!(
            app.composer().text().starts_with("/resume"),
            "Enter takes the suggestion first"
        );

        app.composer.take();
        type_text(&mut app, "/status");
        assert_eq!(app.apply(Action::Submit), None);
        assert!(app.composer().is_empty(), "typed in full, Enter runs it");
    }

    #[test]
    fn escape_dismisses_the_suggestions_until_the_text_changes() {
        let mut app = app();
        type_text(&mut app, "/mo");

        app.apply(Action::Interrupt);
        assert!(app.suggestions().is_none());
        assert_eq!(app.composer().text(), "/mo");

        type_text(&mut app, "d");
        assert!(app.suggestions().is_some());
    }

    #[test]
    fn an_at_offers_the_files_and_taking_one_writes_its_path() {
        let mut app = app().with_files(FileIndex::from_paths(["src/main.rs", "README.md"]));
        type_text(&mut app, "read @mai");
        assert!(app.suggestions().is_some());

        app.apply(Action::Complete);

        assert!(app.composer().text().starts_with("read @src/main.rs"));
        let mut without = self::app();
        type_text(&mut without, "read @mai");
        assert!(without.suggestions().is_none(), "no index, no list");
    }

    #[test]
    fn a_mentioned_file_is_attached_after_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha").unwrap();
        let mut app = App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: dir.path().to_string_lossy().into_owned(),
            effort: None,
        });

        // The files are read away from the screen: the prompt waits for them.
        assert_eq!(app.send("look at @a.txt".into()), None);
        assert!(app.is_running());
        let read = app.take_mentions().unwrap().run();
        assert!(app.take_mentions().is_none());
        let Some(Command::Prompt { text, .. }) = app.finish_mentions(read) else {
            panic!("a prompt goes out");
        };

        assert!(text.starts_with("look at @a.txt\n\n"));
        assert!(text.contains("The user mentioned files with @"));
        assert!(text.contains("alpha"));
    }

    #[derive(Debug)]
    struct Silent;

    impl Shell for Silent {
        fn run(&self, _command: &str) -> futures::future::BoxFuture<'static, ShellOutput> {
            Box::pin(async {
                ShellOutput {
                    ok: true,
                    text: String::new(),
                }
            })
        }
    }

    fn with_shell() -> App {
        app().with_shell(Arc::new(Silent))
    }

    /// Knows `greet`, and `inner`, which answers without the model.
    #[derive(Debug)]
    struct Greeter;

    impl SlashCommands for Greeter {
        fn knows(&self, name: &str) -> bool {
            matches!(name, "greet" | "inner")
        }

        fn expand(
            &self,
            text: &str,
            session: &str,
        ) -> futures::future::BoxFuture<'static, Expanded> {
            let expanded = match text {
                "/inner" => Expanded::Local("model only".into()),
                _ => Expanded::Prompt(format!("loaded {text} in {session}")),
            };
            Box::pin(async move { expanded })
        }
    }

    #[test]
    fn a_skill_the_session_knows_is_loaded_by_the_host_before_it_goes() {
        let mut screen = app().with_commands(Arc::new(Greeter));
        type_text(&mut screen, "/greet Bob");

        assert_eq!(
            screen.apply(Action::Submit),
            None,
            "the host loads it first"
        );
        let (text, commands, session) = screen.take_expansion().expect("the loop starts it");
        assert_eq!(text, "/greet Bob");
        assert!(screen.take_expansion().is_none(), "once");
        let expanded = futures::executor::block_on(commands.expand(&text, &session));
        let Some(Command::Prompt { text, .. }) = screen.finish_expansion(expanded) else {
            panic!("a prompt goes out");
        };
        assert_eq!(text, "loaded /greet Bob in 0123456789abcdef");

        let mut inner = app().with_commands(Arc::new(Greeter));
        type_text(&mut inner, "/inner");
        inner.apply(Action::Submit);
        assert!(inner.take_expansion().is_some());
        assert_eq!(
            inner.finish_expansion(Expanded::Local("model only".into())),
            None
        );
        assert!(!inner.is_running());
    }

    /// A session with one call auto mode blocked, which records what was approved.
    #[derive(Debug, Default)]
    struct Blocks {
        approved: std::sync::Mutex<Vec<(Vec<usize>, bool)>>,
    }

    impl SlashCommands for Blocks {
        fn knows(&self, name: &str) -> bool {
            name == "permissions"
        }

        fn permissions_dialog(&self) -> Option<crate::PermissionsDialog> {
            Some(crate::PermissionsDialog {
                blocked: vec![crate::BlockedCall {
                    call: "rm -rf build".into(),
                    reason: "deletes".into(),
                }],
                ..Default::default()
            })
        }

        fn approve_blocked(&self, rows: &[usize], now: bool) -> Option<(Vec<String>, String)> {
            self.approved.lock().unwrap().push((rows.to_vec(), now));
            Some((vec!["rm -rf build".into()], "Permission granted…".into()))
        }

        fn expand(&self, _: &str, _: &str) -> futures::future::BoxFuture<'static, Expanded> {
            Box::pin(async { Expanded::Local(String::new()) })
        }
    }

    #[test]
    fn a_blocked_call_retried_from_permissions_starts_a_turn_that_tells_the_model() {
        let blocks = Arc::new(Blocks::default());
        let mut screen = app().with_commands(blocks.clone());
        type_text(&mut screen, "/permissions");
        assert_eq!(screen.apply(Action::Submit), None);
        assert!(screen.permissions_panel().is_some());
        screen.apply(Action::Insert('r'));

        assert_eq!(
            screen.apply(Action::Interrupt),
            Some(Command::Enqueue {
                text: "/permissions".into(),
                images: Vec::new(),
                after_turn: false,
                prepared: Some("Permission granted…".into()),
                now: false,
            })
        );
        assert!(screen.permissions_panel().is_none());
        assert_eq!(*blocks.approved.lock().unwrap(), [(vec![0], true)]);
    }

    #[test]
    fn a_forked_skill_goes_to_the_core_and_its_report_ends_the_turn() {
        let mut screen = app().with_commands(Arc::new(Greeter));
        type_text(&mut screen, "/greet src");
        screen.apply(Action::Submit);
        assert!(screen.take_expansion().is_some());
        let skill = tmrw_core::ForkedSkill {
            typed: "/greet src".into(),
            agent: "Explore".into(),
            prompt: "Greet src.".into(),
            steering: Default::default(),
        };

        assert_eq!(
            screen.finish_expansion(Expanded::Fork(skill.clone())),
            Some(Command::Fork {
                skill,
                queued: false
            })
        );
        assert!(screen.is_running(), "its agent works");
        screen.on_event(&Event::SkillForked {
            session_id: SessionId("s".into()),
            report: "Hello, src.".into(),
            is_error: false,
        });
        assert!(!screen.is_running());
        assert!(matches!(
            screen.conversation().entries(),
            [Entry::User(typed), Entry::Assistant(report)]
                if typed == "/greet src" && report == "Hello, src."
        ));
    }

    fn output(ok: bool, text: &str) -> ShellOutput {
        ShellOutput {
            ok,
            text: text.into(),
        }
    }

    #[test]
    fn a_line_after_a_bang_is_a_command_for_the_host_and_not_a_prompt() {
        let mut app = with_shell();
        type_text(&mut app, "!ls -l");

        assert_eq!(app.apply(Action::Submit), None, "nothing goes to the model");

        assert!(app.composer().is_empty());
        assert!(matches!(
            app.conversation().entries(),
            [Entry::Command { command, output: None }] if command == "ls -l"
        ));
        let (command, _) = app.take_shell().expect("the loop starts it");
        assert_eq!(command, "ls -l");
        assert!(app.take_shell().is_none(), "once");
    }

    #[test]
    fn a_bang_alone_does_nothing() {
        let mut app = with_shell();
        type_text(&mut app, "!");

        app.apply(Action::Submit);

        assert!(app.conversation().entries().is_empty());
        assert!(app.take_shell().is_none());
    }

    #[test]
    fn without_a_shell_the_bang_says_it_is_not_available() {
        let mut app = app();
        type_text(&mut app, "!ls");

        app.apply(Action::Submit);

        assert!(matches!(
            app.conversation().entries(),
            [Entry::Notice { level: Level::Warning, text }] if text.contains("not available")
        ));
    }

    #[test]
    fn a_command_waits_for_the_turn_and_for_the_other_command() {
        let mut app = with_shell();
        type_text(&mut app, "hello");
        app.apply(Action::Submit);
        type_text(&mut app, "!ls");

        app.apply(Action::Submit);

        assert_eq!(app.hint(), Some(Hint::TurnRunning));
        assert_eq!(app.composer().text(), "!ls", "the input is kept");

        app.on_event(&turn_end());
        assert_eq!(app.apply(Action::Submit), None);
        assert!(app.take_shell().is_some(), "it runs once the turn is over");

        type_text(&mut app, "!pwd");
        app.apply(Action::Submit);
        assert_eq!(app.hint(), Some(Hint::ShellRunning));
        assert_eq!(app.composer().text(), "!pwd");
        app.composer.take();
        type_text(&mut app, "a prompt");
        assert_eq!(app.apply(Action::Submit), None);
        assert_eq!(app.hint(), Some(Hint::ShellRunning));
    }

    #[test]
    fn the_output_shows_and_the_model_hears_of_it_with_the_next_prompt() {
        let mut app = with_shell();
        type_text(&mut app, "!echo hi");
        app.apply(Action::Submit);
        app.take_shell();

        app.finish_shell(output(true, "hi\n"));

        assert!(matches!(
            app.conversation().entries(),
            [Entry::Command { output: Some(done), .. }] if done.text == "hi\n"
        ));
        let Some(Command::Prompt { text, .. }) = app.send("and now?".into()) else {
            panic!("a prompt goes out");
        };
        assert!(text.starts_with("[tmrw] The user ran `echo hi` in the shell: it succeeded."));
        assert!(text.contains("hi"));
        assert!(text.ends_with("and now?"));
    }

    #[test]
    fn a_big_intention_without_a_daemon_is_framed_in_plan_mode_before_any_change() {
        let mut app = App::new(Header {
            model: "m".into(),
            session_id: "0123456789abcdef".into(),
            permission_mode: "default".into(),
            cwd: "/work".into(),
            effort: None,
        })
        .with_control(Arc::new(Fake::default()));
        let intention = "Refactor the parser:\n- split the lexer\n- add errors\n- port the tests";
        let Some(Command::Prompt { text, .. }) = app.send(intention.into()) else {
            panic!("the intention goes to the session");
        };
        assert_eq!(app.header.permission_mode, "plan");
        assert!(text.starts_with(&format!("[tmrw] {FRAMING}")), "{text}");
        assert!(text.ends_with(intention));
        app.on_event(&turn_end());
        let Some(Command::Prompt { text, .. }) = app.send("a small fix".into()) else {
            panic!("a prompt goes out");
        };
        assert_eq!(text, "a small fix", "framed once, at the first prompt");
    }

    #[test]
    fn escape_cuts_the_command_and_its_late_output_is_dropped() {
        let mut app = with_shell();
        type_text(&mut app, "!sleep 9");
        app.apply(Action::Submit);
        app.take_shell();

        app.apply(Action::Interrupt);

        assert!(app.take_shell_abort());
        assert!(matches!(
            app.conversation().entries(),
            [Entry::Command { output: Some(done), .. }] if !done.ok && done.text == "Interrupted"
        ));
        app.finish_shell(output(true, "late"));
        let Some(Command::Prompt { text, .. }) = app.send("next".into()) else {
            panic!("a prompt goes out");
        };
        assert_eq!(text, "next", "the cut command is not told to the model");
    }

    /// The smallest bytes the app takes for a PNG: it reads the file, it does not decode it.
    fn png_in(dir: &std::path::Path, name: &str) {
        std::fs::write(dir.join(name), b"\x89PNG\r\n\x1a\nrest").unwrap();
    }

    #[test]
    fn a_pasted_image_path_becomes_a_chip_and_the_image_goes_with_the_prompt() {
        let dir = tempfile::tempdir().unwrap();
        png_in(dir.path(), "shot.png");
        let mut app = App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: dir.path().to_string_lossy().into_owned(),
            effort: None,
        });
        type_text(&mut app, "see ");

        app.apply(Action::Paste("shot.png".into()));

        assert_eq!(app.composer().text(), "see [Image #1]");
        let command = app.apply(Action::Submit);
        assert_eq!(
            command,
            Some(Command::Prompt {
                text: "see [Image #1]".into(),
                images: vec![ImageSource::base64("image/png", b"\x89PNG\r\n\x1a\nrest")],
            })
        );
        let notices: Vec<&str> = app
            .conversation()
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::Notice { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            notices[0].starts_with("Attached [Image #1] image/png"),
            "{notices:?}"
        );
        assert!(
            !notices.iter().any(|text| text.contains("not sent")),
            "{notices:?}"
        );
    }

    #[test]
    fn the_image_of_a_prompt_that_mentions_files_waits_with_it_and_goes_out_with_it() {
        let dir = tempfile::tempdir().unwrap();
        png_in(dir.path(), "shot.png");
        std::fs::write(dir.path().join("a.txt"), "alpha").unwrap();
        let mut app = App::new(Header {
            model: "m".into(),
            session_id: "s".into(),
            permission_mode: "default".into(),
            cwd: dir.path().to_string_lossy().into_owned(),
            effort: None,
        });
        type_text(&mut app, "@a.txt ");
        app.apply(Action::Paste("shot.png".into()));

        assert_eq!(app.apply(Action::Submit), None);
        let read = app.take_mentions().unwrap().run();
        let Some(Command::Prompt { images, .. }) = app.finish_mentions(read) else {
            panic!("a prompt goes out");
        };

        assert_eq!(
            images,
            [ImageSource::base64("image/png", b"\x89PNG\r\n\x1a\nrest")]
        );
    }

    #[test]
    fn a_pasted_text_that_is_not_an_image_is_pasted_as_it_is() {
        let mut app = app();

        app.apply(Action::Paste("shot.png is nice".into()));

        assert_eq!(app.composer().text(), "shot.png is nice");
    }
}

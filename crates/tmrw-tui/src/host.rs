//! What the screen asks of the host that started the session: which models it can use, which past
//! sessions the project has, and to carry on in another session or with another model. The core
//! has one session per pair of channels, so each of these hands the screen a new pair.

use std::fmt;

use futures::future::BoxFuture;
use tmrw_core::{Command, Event};
use tmrw_provider::{Effort, Message};
use tokio::sync::mpsc::{Receiver, Sender};

use crate::app::Header;

/// Where the user goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Switch {
    /// A new, empty session (`/clear`).
    New,
    /// A session of the journal, with its past (`/resume`).
    Resume(String),
    /// The same conversation, answered by another model from the next turn on (`/model`).
    Model(String),
    /// The same, chosen in the model picker: `PreModelSwitch` hooks read `source: "picker"`.
    Picked(String),
    /// The same, asked for by a client of the SDK (`set_model`): `source: "sdk"`.
    Sdk(String),
    /// The same as `Model`, once the person confirmed what a `PreModelSwitch` hook asked: the
    /// hooks are not asked again.
    Confirmed(String),
    /// The same conversation on the model the Router chose at a frontier (cache cold, new
    /// session): `PreModelSwitch` hooks read `source: "auto"`.
    Routed(String),
    /// A branch of the conversation at this point, named when the name is not empty (`/branch`):
    /// the original stays in the journal for `/resume`.
    Branch(String),
}

/// What becomes of the session when the screen closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// It ends; the journal keeps it.
    Closed,
    /// A worker of the daemon goes on with it under the same id (`/background`).
    Background,
    /// The worker that runs it is stopped (`/stop`, in a background session).
    Stop,
    /// The session goes to the daemon of another host (`/teleport`, `/tp`).
    Teleport,
}

/// What `run` hands back when the screen closes.
#[derive(Debug, Clone)]
pub struct Leaving {
    pub exit: Exit,
    /// Something was still at work: leaving passes to the background when the daemon runs.
    pub working: bool,
    /// A turn was running: the worker that takes the session over goes on with it.
    pub turn: bool,
    pub session: String,
    /// The host `/teleport` named, when the exit is `Exit::Teleport`.
    pub teleport: Option<String>,
    lang: tmrw_config::Lang,
    recapped: bool,
}

impl Leaving {
    pub(crate) fn new(
        exit: Exit,
        (working, turn): (bool, bool),
        session: String,
        teleport: Option<String>,
        lang: tmrw_config::Lang,
        recapped: bool,
    ) -> Self {
        Self {
            exit,
            working,
            turn,
            session,
            teleport,
            lang,
            recapped,
        }
    }

    /// The last line on the terminal: how to come back, `attached` when a worker has the session.
    pub fn closing(&self, attached: bool) -> Option<String> {
        match (self.exit, attached) {
            (Exit::Stop | Exit::Teleport, _) => None,
            (_, true) => Some(crate::narration::attach_with(self.lang, &self.session)),
            (Exit::Background, false) => {
                Some(crate::narration::resume_with(self.lang, &self.session))
            }
            (Exit::Closed, false) => self
                .recapped
                .then(|| crate::narration::resume_with(self.lang, &self.session)),
        }
    }
}

/// A past session of the project, as the selector lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    pub id: String,
    /// What the user first asked.
    pub title: String,
    /// When it last moved, in milliseconds since the epoch.
    pub last_active_ms: i64,
    /// The pull request the session is linked to.
    pub pr: Option<i64>,
}

/// A prompt typed earlier, as ↑ and Ctrl+R go back to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastPrompt {
    pub text: String,
    /// The directory it was typed in.
    pub project: String,
    /// It comes from Claude Code's history, which tmrw reads and never writes.
    pub from_claude_code: bool,
}

/// The session the host opened.
pub struct Opened {
    pub header: Header,
    /// The messages to show, for a session that has a past.
    pub past: Vec<Message>,
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
}

/// When the session wakes by itself: the `ScheduleWakeup` that waits.
pub trait Wakeups: Send + Sync + fmt::Debug {
    /// The instant of the next wakeup, in Unix seconds.
    fn next(&self) -> Option<u64>;
}

/// The offer to install the service while a transient daemon runs without one: answered once,
/// and the host remembers the answer.
pub trait ServiceOffer: Send + Sync + fmt::Debug {
    /// Keeps the answer; `install` installs the service in the background.
    fn answer(&self, install: bool) -> Result<(), String>;
}

/// The account a session runs on and what its usage windows leave (Quota géré).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Standing {
    pub account: String,
    /// What is left of the 5 h window, in percent.
    pub five_hour_left: u8,
    /// What is left of the 7 d window, in percent.
    pub seven_day_left: u8,
    /// When the queue « after the reopening » takes the work back, in Unix seconds.
    pub resumes_at: Option<u64>,
}

/// Where the account of the session stands; read at each frame, so kept cheap by the host.
pub trait Accounting: Send + Sync + fmt::Debug {
    fn standing(&self) -> Option<Standing>;
}

pub trait SessionHost: Send + Sync + fmt::Debug {
    /// The models the session's provider serves, to choose from.
    fn models(&self) -> Vec<String>;

    /// The signed-in accounts as `(provider, name)`, the default of each provider first; empty when
    /// the host keeps none.
    fn accounts(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// The sessions of the project that hold messages, the most recent first.
    ///
    /// # Errors
    /// A message for the user.
    fn sessions(&self) -> Result<Vec<SessionEntry>, String>;

    /// Writes the report of the sessions of the last `days` days, read from the journal, and
    /// returns where. `None` when no session qualified.
    ///
    /// # Errors
    /// A message for the user.
    fn insights(&self, _days: u32) -> Result<Option<std::path::PathBuf>, String> {
        Err("the journal is not available".to_owned())
    }

    /// The totals of the sessions of the last `days` days, read from the journal, as lines of
    /// text for `/stats`.
    ///
    /// # Errors
    /// A message for the user.
    fn stats(&self, _days: u32) -> Result<String, String> {
        Err("the journal is not available".to_owned())
    }

    /// The cockpit (`/cockpit`): to decide, in progress, delivered, cost, progress by objective,
    /// cache hit rate and the digest since the last visit, as lines of text.
    ///
    /// # Errors
    /// A message for the user.
    fn cockpit(&self) -> Result<String, String> {
        Err("the journal is not available".to_owned())
    }

    /// A new read-only link to the session, or, with `revoke`, the revocation of its links.
    ///
    /// # Errors
    /// A message for the user.
    fn share(&self, _session_id: &str, _revoke: bool) -> Result<String, String> {
        Err("the journal is not available".to_owned())
    }

    /// `/project new|add|clone|list|remove`: what was done, in a line or a few.
    ///
    /// # Errors
    /// A message for the user.
    fn project(&self, _args: &str) -> Result<String, String> {
        Err("the projects are not available".to_owned())
    }

    /// `/project` in the background (a clone takes a while): its answer comes on the channel.
    fn project_in_background(
        &self,
        args: &str,
    ) -> std::sync::mpsc::Receiver<Result<String, String>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let _ = sender.send(self.project(args));
        receiver
    }

    /// The sessions of the project that moved since `since_ms` and what their calls cost in
    /// millionths of a dollar: the intent line of the welcome. `None` when the host does not
    /// know.
    fn activity_since(&self, _since_ms: i64) -> Option<(u64, u64)> {
        None
    }

    /// The efforts the user can choose for `model`, lowest first; none when the model takes no
    /// effort or the host does not know.
    fn efforts(&self, _model: &str) -> Vec<Effort> {
        Vec::new()
    }

    /// `/effort <level>` remembers the level of `model` in the user's settings; `None` is
    /// `auto`, which hands the effort back to the table of the core.
    ///
    /// # Errors
    /// A message for the user.
    fn remember_effort(&self, _model: &str, _effort: Option<Effort>) -> Result<(), String> {
        Err("the effort cannot be remembered in this session".to_owned())
    }

    /// The model a `PreModelSwitch` hook asked the person to confirm a switch to, when the last
    /// switch stopped on that question.
    fn take_confirmation(&self) -> Option<String> {
        None
    }

    /// The model the Router switches to before the next prompt, when the cache is cold and the
    /// model was not chosen; `None` to stay.
    fn routed(&self) -> Option<String> {
        None
    }

    /// Whether `model` has a fast tier (`/fast`).
    fn fast_mode(&self, _model: &str) -> bool {
        false
    }

    /// The session started in the fast tier (`fastMode`).
    fn fast_at_start(&self) -> bool {
        false
    }

    /// `/fast on|off` remembered in the user's settings; `false` when the fast mode lasts one
    /// session (`fastModePerSessionOptIn`).
    ///
    /// # Errors
    /// A message for the user.
    fn remember_fast(&self, _on: bool) -> Result<bool, String> {
        Ok(false)
    }

    /// The model `/advisor` shows: the `advisorModel` of the settings.
    fn advisor_model(&self) -> Option<String> {
        None
    }

    /// `/advisor <model>|off` remembered in the user's settings; the tool follows from the next
    /// session.
    ///
    /// # Errors
    /// A message for the user.
    fn remember_advisor(&self, _model: Option<&str>) -> Result<(), String> {
        Err("not available in this session".to_owned())
    }

    /// The tokens `model` can hold in a request, when the host knows it: the status line shows
    /// how much of it the conversation uses.
    fn context_window(&self, _model: &str) -> Option<u64> {
        None
    }

    /// Names the session `id` (`/rename`).
    ///
    /// # Errors
    /// A message for the user.
    fn rename(&self, _id: &str, _name: &str) -> Result<(), String> {
        Err("/rename is not available in this session.".to_owned())
    }

    /// Hides the session `id` from the listings (`/archive`).
    ///
    /// # Errors
    /// A message for the user.
    fn archive(&self, _id: &str) -> Result<(), String> {
        Err("/archive is not available in this session.".to_owned())
    }

    /// Erases the session `id` from the journal (`/delete`).
    ///
    /// # Errors
    /// A message for the user.
    fn delete(&self, _id: &str) -> Result<(), String> {
        Err("/delete is not available in this session.".to_owned())
    }

    /// Copies the session `id` into a new background session that starts with `prompt`, and
    /// returns its id (`/fork`).
    ///
    /// # Errors
    /// A message for the user.
    fn fork(&self, _id: &str, _prompt: &str) -> Result<String, String> {
        Err("/fork is not available in this session.".to_owned())
    }

    /// The title the session `id` was given, by the person or else by the small model.
    fn title(&self, _id: &str) -> Option<String> {
        None
    }

    /// When each prompt of the session `id` was sent, in milliseconds since the epoch, oldest
    /// first: `/rewind` puts the files back as they were then.
    fn prompt_times(&self, _id: &str) -> Vec<i64> {
        Vec::new()
    }

    /// The permission mode the session `id` was in at `at_ms` (milliseconds since the epoch):
    /// `/rewind` takes it back with the conversation.
    fn permission_mode_at(&self, _id: &str, _at_ms: i64) -> Option<String> {
        None
    }

    /// The prompts typed earlier, newest first: those of this project, or of all of them when
    /// `everywhere`.
    fn prompt_history(&self, _everywhere: bool) -> Vec<PastPrompt> {
        Vec::new()
    }

    /// The person sent `text` in the session `id`: it goes to the history of the prompts.
    fn remember_prompt(&self, _id: &str, _text: &str) {}

    /// The input the person left unsent in this project, kept across a crash or a switch.
    fn draft(&self) -> Option<String> {
        None
    }

    /// Keeps `text` as the unsent input of this project; an empty one forgets it.
    fn save_draft(&self, _text: &str) {}

    /// The result of the call `call` of the session `id` as the journal keeps it, whole: what
    /// `o` shows in Ctrl+O.
    fn tool_output(&self, _id: &str, _call: &str) -> Option<String> {
        None
    }

    /// The messages of the `ordinal`-th prompt of the session `id` and of what answered it, the
    /// prompt first, read from the journal by pages: what an evicted turn gets back on unfolding.
    fn turn_messages(&self, _id: &str, _ordinal: usize) -> Option<Vec<Message>> {
        None
    }

    /// The file of the journal that holds the sessions (`/rollout`).
    fn journal_path(&self) -> Option<String> {
        None
    }

    /// Cuts or restarts the backlog pilot of the project of this session (Meta+A).
    ///
    /// # Errors
    /// A message for the user.
    fn pilot_switch(&self) -> Result<Pilot, String> {
        Err("the pilot is not available in this session".to_owned())
    }

    /// « go »: the next item of the backlog of the project of this session starts now (Enter on
    /// an empty input).
    ///
    /// # Errors
    /// A message for the user.
    fn pilot_next(&self) -> Result<Pilot, String> {
        Err("the pilot is not available in this session".to_owned())
    }

    /// Chooses the repositories of the group that the ticket `ticket` touches (`/ticket repos`);
    /// none forgets the choice. Returns the repositories kept.
    ///
    /// # Errors
    /// A message for the user.
    fn ticket_repos(&self, _ticket: &str, _repos: &[String]) -> Result<Vec<String>, String> {
        Err("/ticket is not available in this session.".to_owned())
    }

    /// Files `intention` as autonomous work: the planner frames it, then the PRs run on their own.
    ///
    /// # Errors
    /// A message for the user.
    fn launch_autonomous(&self, _intention: &str) -> Result<(), String> {
        Err("autonomous work is not available in this session.".to_owned())
    }

    /// The first prompt of the session `id` went: the host may title the session from it.
    fn first_prompt(&self, _id: &str, _text: &str) {}

    /// Opens the session `switch` leads to. The session that runs now is over once the new one
    /// is open: nothing runs when this is called.
    ///
    /// # Errors
    /// A message for the user: the session is unknown, the model is not the provider's.
    fn open(&self, switch: Switch) -> BoxFuture<'static, Result<Opened, String>>;
}

/// The backlog pilot of a project, as the daemon tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pilot {
    pub project: String,
    /// Whether it goes on by itself.
    pub on: bool,
    /// Why it stopped, when it did.
    pub stop: Option<String>,
}

impl Pilot {
    /// The line the input shows after Meta+A.
    pub fn line(&self) -> String {
        match (self.on, &self.stop) {
            (false, _) => format!("Pilot of {} cut: Meta+A restarts it", self.project),
            (true, Some(stop)) => format!("Pilot of {} on, {stop}", self.project),
            (true, None) => format!("Pilot of {} on", self.project),
        }
    }
}

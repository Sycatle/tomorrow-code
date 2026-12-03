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
    /// A branch of the conversation at this point, named when the name is not empty (`/branch`):
    /// the original stays in the journal for `/resume`.
    Branch(String),
}

/// A past session of the project, as the selector lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    pub id: String,
    /// What the user first asked.
    pub title: String,
    /// When it last moved, in milliseconds since the epoch.
    pub last_active_ms: i64,
}

/// The session the host opened.
pub struct Opened {
    pub header: Header,
    /// The messages to show, for a session that has a past.
    pub past: Vec<Message>,
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
}

pub trait SessionHost: Send + Sync + fmt::Debug {
    /// The models the session's provider serves, to choose from.
    fn models(&self) -> Vec<String>;

    /// The sessions of the project that hold messages, the most recent first.
    ///
    /// # Errors
    /// A message for the user.
    fn sessions(&self) -> Result<Vec<SessionEntry>, String>;

    /// The efforts the user can choose for `model`, lowest first; none when the model takes no
    /// effort or the host does not know.
    fn efforts(&self, _model: &str) -> Vec<Effort> {
        Vec::new()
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

    /// The title the session `id` was given, by the person or else by the small model.
    fn title(&self, _id: &str) -> Option<String> {
        None
    }

    /// When each prompt of the session `id` was sent, in milliseconds since the epoch, oldest
    /// first: `/rewind` puts the files back as they were then.
    fn prompt_times(&self, _id: &str) -> Vec<i64> {
        Vec::new()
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

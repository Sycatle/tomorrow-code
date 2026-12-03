//! The live sessions of the machine and the messages they send each other (decision
//! « transport »). Each process that hosts sessions publishes one card per session in a local
//! directory, beside the socket it listens on; the host carries the messages. A message reaches
//! the session through its queue, at the next safe point, wrapped as Claude Code wraps it.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Command, SessionId};

/// Characters of a peer name.
const NAME: usize = 40;

/// Whether a session runs a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerState {
    Busy,
    Idle,
}

/// What the directory says of one live session: who it is, where it runs and how to reach it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCard {
    session_id: SessionId,
    name: String,
    cwd: PathBuf,
    pid: u32,
    state: PeerState,
    permission_mode: String,
    /// The socket of the process that hosts it.
    socket: PathBuf,
}

impl PeerCard {
    /// The card of a session of this process, idle, named after `title` when it has one.
    pub fn new(
        session_id: SessionId,
        title: Option<&str>,
        cwd: PathBuf,
        permission_mode: &str,
        socket: PathBuf,
    ) -> Self {
        let name = peer_name(title, &session_id);
        Self {
            session_id,
            name,
            cwd,
            pid: std::process::id(),
            state: PeerState::Idle,
            permission_mode: permission_mode.to_owned(),
            socket,
        }
    }

    pub fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// The name other sessions address it by.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn state(&self) -> PeerState {
        self.state
    }

    pub fn permission_mode(&self) -> &str {
        &self.permission_mode
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Whether `state` changes the card.
    pub fn set_state(&mut self, state: PeerState) -> bool {
        let changed = self.state != state;
        self.state = state;
        changed
    }

    /// Renames it after a new title. Whether the name changed.
    pub fn retitle(&mut self, title: &str) -> bool {
        let name = peer_name(Some(title), &self.session_id);
        let changed = self.name != name;
        self.name = name;
        changed
    }
}

/// The peer name of a session: its title in lower-case words joined by `-`, as Claude Code
/// derives it; without a title, `session-` and the start of its id.
pub fn peer_name(title: Option<&str>, session: &SessionId) -> String {
    let words = title
        .unwrap_or_default()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("-");
    let name: String = words.chars().take(NAME).collect();
    let name = name.trim_end_matches('-');
    if name.is_empty() {
        let short: String = session.0.chars().filter(|c| *c != '-').take(8).collect();
        return format!("session-{short}");
    }
    name.to_owned()
}

/// A message another session sent: what the receiving model reads, and the queue it waits in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossSessionMessage {
    from: String,
    text: String,
    /// The session that sent it, to tell it what became of the message.
    #[serde(default)]
    sender: String,
    /// The permission mode of the sender.
    #[serde(default)]
    mode: String,
    /// A word of the receiving host about an earlier message: never held for approval.
    #[serde(default)]
    notice: bool,
}

impl CrossSessionMessage {
    pub fn new(from: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            text: text.into(),
            sender: String::new(),
            mode: String::new(),
            notice: false,
        }
    }

    /// Sent by the session `sender`, in permission mode `mode`.
    #[must_use]
    pub fn sent_by(mut self, sender: &SessionId, mode: &str) -> Self {
        self.sender = sender.0.clone();
        self.mode = mode.to_owned();
        self
    }

    /// What the receiving host tells the sender of a message: delivered whatever its policy.
    #[must_use]
    pub fn as_notice(mut self) -> Self {
        self.notice = true;
        self
    }

    pub fn sender(&self) -> &str {
        &self.sender
    }

    pub fn mode(&self) -> &str {
        &self.mode
    }

    pub fn is_notice(&self) -> bool {
        self.notice
    }

    pub fn from(&self) -> &str {
        &self.from
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// As the model reads it: `<cross-session-message from="…">`, as Claude Code wraps it.
    pub fn wrapped(&self) -> String {
        let from = self
            .from
            .replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;");
        format!(
            "<cross-session-message from=\"{from}\">\n{}\n</cross-session-message>",
            self.text
        )
    }

    /// The prompt it becomes: queued, it reaches the model at the next safe point of the turn
    /// that runs, or opens a turn of its own.
    pub fn into_command(self) -> Command {
        Command::Enqueue {
            text: self.wrapped(),
            images: Vec::new(),
            after_turn: false,
            prepared: None,
            now: false,
        }
    }
}

/// The directory of the live sessions: one card per session, `<session id>.json`, in a 0700
/// folder of the user's runtime directory. Cards of processes that died are swept as it is read.
#[derive(Debug, Clone)]
pub struct Directory {
    root: PathBuf,
}

impl Directory {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Creates the folder, 0700. A folder of another uid is refused.
    pub fn prepare(&self) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        fs::create_dir_all(&self.root)?;
        let owner = fs::metadata(&self.root)?.uid();
        let uid = fs::metadata("/proc/self")?.uid();
        if owner != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to use {}: it belongs to uid {owner}, not {uid}",
                    self.root.display()
                ),
            ));
        }
        fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))
    }

    /// The socket of the process `pid`.
    pub fn socket_of(&self, pid: u32) -> PathBuf {
        self.root.join(format!("{pid}.sock"))
    }

    /// Writes the card (0600), in one rename: a reader never sees half of it.
    pub fn publish(&self, card: &PeerCard) -> io::Result<()> {
        let path = self.card_path(&card.session_id)?;
        let partial = path.with_extension(format!("json.{}", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&partial)?;
        file.write_all(&serde_json::to_vec(card).map_err(io::Error::other)?)?;
        fs::rename(partial, path)
    }

    /// Takes the card of `session` out.
    pub fn withdraw(&self, session: &SessionId) {
        if let Ok(path) = self.card_path(session) {
            let _ = fs::remove_file(path);
        }
    }

    /// The cards of the live sessions, by name. The cards and sockets of dead processes go.
    pub fn list(&self) -> Vec<PeerCard> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut cards = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            match path.extension().and_then(|ext| ext.to_str()) {
                Some("json") => {
                    let card = fs::read(&path)
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<PeerCard>(&bytes).ok());
                    match card {
                        Some(card) if alive(card.pid) => cards.push(card),
                        // A card being written is renamed, never left unreadable.
                        _ => {
                            let _ = fs::remove_file(&path);
                        }
                    }
                }
                Some("sock") => {
                    let pid = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .and_then(|stem| stem.parse().ok());
                    if pid.is_some_and(|pid| !alive(pid)) {
                        let _ = fs::remove_file(&path);
                    }
                }
                _ => {}
            }
        }
        cards.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then(a.session_id.0.cmp(&b.session_id.0))
        });
        cards
    }

    /// The live session `session`, if it is.
    pub fn find(&self, session: &SessionId) -> Option<PeerCard> {
        let path = self.card_path(session).ok()?;
        let card: PeerCard = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        alive(card.pid).then_some(card)
    }

    fn card_path(&self, session: &SessionId) -> io::Result<PathBuf> {
        let id = &session.0;
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("not a session id: {id}"),
            ));
        }
        Ok(self.root.join(format!("{id}.json")))
    }
}

/// Whether the process `pid` still runs.
fn alive(pid: u32) -> bool {
    pid == std::process::id() || Path::new("/proc").join(pid.to_string()).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_comes_from_the_title_or_the_id() {
        let id = SessionId("1b2c3d4e-5f60-4a1b-8c2d-3e4f5a6b7c8d".into());
        assert_eq!(
            peer_name(Some("Fix the login bug!"), &id),
            "fix-the-login-bug"
        );
        assert_eq!(peer_name(None, &id), "session-1b2c3d4e");
    }

    #[test]
    fn a_message_is_wrapped_as_claude_code_wraps_it() {
        let message = CrossSessionMessage::new("api \"v2\"", "tests pass");
        assert_eq!(
            message.wrapped(),
            "<cross-session-message from=\"api &quot;v2&quot;\">\ntests pass\n</cross-session-message>"
        );
    }

    #[test]
    fn the_directory_lists_live_cards_and_sweeps_dead_ones() {
        let dir = tempfile::tempdir().unwrap();
        let directory = Directory::new(dir.path().join("peers"));
        directory.prepare().unwrap();
        let card = PeerCard::new(
            SessionId("abc".into()),
            Some("Live one"),
            "/w".into(),
            "default",
            directory.socket_of(std::process::id()),
        );
        directory.publish(&card).unwrap();
        let mut dead = card.clone();
        dead.session_id = SessionId("dead".into());
        dead.pid = u32::MAX;
        directory.publish(&dead).unwrap();
        assert_eq!(directory.list(), std::slice::from_ref(&card));
        assert!(!directory.root().join("dead.json").exists());
        directory.withdraw(card.session_id());
        assert!(directory.list().is_empty());
    }
}

//! The host side of the messages between live sessions (decision « transport »): each process
//! that hosts sessions (the terminal, `-p`, the daemon) listens on its own 0600 socket,
//! `$XDG_RUNTIME_DIR/tmrw/peers/<pid>.sock`, that only its uid may use (SO_PEERCRED, as the
//! daemon's socket, ADR 0002), and publishes one card per session in the directory beside it. A
//! message is one JSON-RPC call, `deliver`, answered once the session has queued it.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tmrw_core::{Command, CrossSessionMessage, Directory, Event, PeerCard, PeerState, SessionId};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::daemon::RpcError;
use crate::daemon::protocol::{INVALID_REQUEST, METHOD_NOT_FOUND, Request, Response};

/// The method that hands a message to a session of the process.
const DELIVER: &str = "deliver";
/// How long a sender waits for the other process to answer.
const ANSWER: Duration = Duration::from_secs(5);

/// The sessions of the process that messages can reach, by id.
#[derive(Default)]
struct Routes(Mutex<HashMap<SessionId, mpsc::Sender<Command>>>);

impl Routes {
    fn add(&self, session: SessionId, commands: mpsc::Sender<Command>) {
        self.lock().insert(session, commands);
    }

    fn remove(&self, session: &SessionId) {
        self.lock().remove(session);
    }

    fn get(&self, session: &SessionId) -> Option<mpsc::Sender<Command>> {
        self.lock().get(session).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, mpsc::Sender<Command>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The contact point of this process: its socket, and the cards of the sessions it hosts. The
/// socket goes when the last [`Published`] session does.
pub struct PeerHost {
    directory: Directory,
    socket: PathBuf,
    routes: Arc<Routes>,
    accept: JoinHandle<()>,
}

impl PeerHost {
    /// The directory of the user's live sessions: `peers` in the runtime folder.
    pub fn directory(dirs: &tmrw_config::Dirs) -> Directory {
        Directory::new(dirs.runtime().join("peers"))
    }

    /// Listens on this process's socket of the directory. Needs a Tokio runtime.
    ///
    /// # Errors
    /// The folder belongs to another uid, or the socket cannot be bound.
    pub fn start(directory: Directory) -> io::Result<Arc<Self>> {
        let socket = directory.socket_of(std::process::id());
        Self::bind(directory, socket)
    }

    fn bind(directory: Directory, socket: PathBuf) -> io::Result<Arc<Self>> {
        use std::os::unix::fs::PermissionsExt;
        directory.prepare()?;
        // A socket of this pid is a dead process's, whose pid came back.
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket)?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        let routes = Arc::new(Routes::default());
        let uid = nix::unistd::getuid().as_raw();
        let accept = tokio::spawn(Self::accept(listener, routes.clone(), uid));
        Ok(Arc::new(Self {
            directory,
            socket,
            routes,
            accept,
        }))
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Publishes the session `card` names; the messages sent to it go to `commands`. Its card
    /// stays until the [`Published`] is dropped.
    ///
    /// # Errors
    /// The card cannot be written.
    pub fn publish(
        self: &Arc<Self>,
        card: PeerCard,
        commands: mpsc::Sender<Command>,
    ) -> io::Result<Published> {
        self.directory.publish(&card)?;
        self.routes.add(card.session_id().clone(), commands);
        Ok(Published {
            host: self.clone(),
            card,
        })
    }

    async fn accept(listener: UnixListener, routes: Arc<Routes>, uid: u32) {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(Self::serve(stream, routes.clone(), uid));
        }
    }

    async fn serve(stream: UnixStream, routes: Arc<Routes>, uid: u32) {
        let peer = stream.peer_cred().map(|cred| cred.uid());
        let (read, mut write) = stream.into_split();
        if peer.as_ref().ok() != Some(&uid) {
            let refusal = RpcError::refused(
                "EPEERUID",
                format!("permission denied: connecting uid {peer:?} != session uid {uid}"),
            );
            let _ = send(&mut write, &Response::error(Value::Null, refusal)).await;
            return;
        }
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            let response = match serde_json::from_str::<Request>(&line) {
                Ok(request) => Self::answer(&routes, request).await,
                Err(error) => Response::error(
                    Value::Null,
                    RpcError::new(INVALID_REQUEST, error.to_string()),
                ),
            };
            if send(&mut write, &response).await.is_err() {
                return;
            }
        }
    }

    async fn answer(routes: &Routes, request: Request) -> Response {
        if request.method != DELIVER {
            return Response::error(
                request.id,
                RpcError::new(
                    METHOD_NOT_FOUND,
                    format!("unknown method: {}", request.method),
                ),
            );
        }
        let to = request.params["to"]
            .as_str()
            .map(|id| SessionId(id.to_owned()));
        let message = serde_json::from_value::<CrossSessionMessage>(request.params.clone());
        let (Some(to), Ok(message)) = (to, message) else {
            return Response::error(
                request.id,
                RpcError::new(INVALID_REQUEST, "deliver takes `to`, `from` and `text`"),
            );
        };
        let delivered = match routes.get(&to) {
            Some(commands) => commands.send(message.into_command()).await.is_ok(),
            None => false,
        };
        if delivered {
            Response::ok(request.id, json!({ "delivered": true }))
        } else {
            Response::error(
                request.id,
                RpcError::refused("ENOSESSION", format!("no live session {}", to.0)),
            )
        }
    }
}

impl Drop for PeerHost {
    fn drop(&mut self) {
        self.accept.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// The live sessions of the machine for the tools `ListAgents` and `SendMessage`.
pub struct PeerRoster {
    directory: Directory,
}

impl PeerRoster {
    /// The roster of the user's directory; `None` without a runtime folder.
    pub fn open() -> Option<Arc<Self>> {
        let dirs = tmrw_config::Dirs::from_env().ok()?;
        Some(Arc::new(Self {
            directory: PeerHost::directory(&dirs),
        }))
    }
}

impl tmrw_tools::Peers for PeerRoster {
    fn list(&self, own: &str) -> Vec<tmrw_tools::PeerRow> {
        self.directory
            .list()
            .into_iter()
            .filter(|card| card.session_id().0 != own)
            .map(|card| tmrw_tools::PeerRow {
                id: card.session_id().0.clone(),
                name: card.name().to_owned(),
                cwd: card.cwd().display().to_string(),
                busy: card.state() == PeerState::Busy,
            })
            .collect()
    }

    fn deliver<'a>(
        &'a self,
        to: &'a tmrw_tools::PeerRow,
        own: &'a str,
        text: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let card = self
                .directory
                .find(&SessionId(to.id.clone()))
                .ok_or_else(|| format!("{} is no longer live.", to.name))?;
            let own = SessionId(own.to_owned());
            let from = self.directory.find(&own).map_or_else(
                || tmrw_core::peer_name(None, &own),
                |card| card.name().to_owned(),
            );
            deliver(&card, &CrossSessionMessage::new(from, text)).await
        })
    }
}

/// A session in the directory. Dropped, its card and its route go.
pub struct Published {
    host: Arc<PeerHost>,
    card: PeerCard,
}

impl Published {
    pub fn card(&self) -> &PeerCard {
        &self.card
    }

    /// Passes the session's events on, keeping its card busy while a turn runs and idle between
    /// turns; the card goes when the session's events end.
    pub fn relay(mut self, mut events: mpsc::Receiver<Event>) -> mpsc::Receiver<Event> {
        let (sender, relayed) = mpsc::channel(events.max_capacity());
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if let Some(state) = Self::state_after(&event) {
                    self.set_state(state);
                }
                if sender.send(event).await.is_err() {
                    break;
                }
            }
        });
        relayed
    }

    fn state_after(event: &Event) -> Option<PeerState> {
        match event {
            Event::TurnStarted { .. } => Some(PeerState::Busy),
            Event::TurnEnd { .. } | Event::Interrupted { .. } | Event::Error { .. } => {
                Some(PeerState::Idle)
            }
            _ => None,
        }
    }

    fn set_state(&mut self, state: PeerState) {
        if self.card.set_state(state) {
            let _ = self.host.directory.publish(&self.card);
        }
    }
}

impl Drop for Published {
    fn drop(&mut self) {
        self.host.directory.withdraw(self.card.session_id());
        self.host.routes.remove(self.card.session_id());
    }
}

/// Publishes the session a client of this process starts, and passes its events on through
/// [`Published::relay`]. Without a runtime folder or a socket, the session runs unpublished and
/// the events come as they are.
pub fn publish_session(
    session: SessionId,
    cwd: PathBuf,
    permission_mode: &str,
    commands: &mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
) -> mpsc::Receiver<Event> {
    let Ok(dirs) = tmrw_config::Dirs::from_env() else {
        return events;
    };
    let published = PeerHost::start(PeerHost::directory(&dirs)).and_then(|host| {
        let card = PeerCard::new(
            session,
            None,
            cwd,
            permission_mode,
            host.socket().to_owned(),
        );
        host.publish(card, commands.clone())
    });
    match published {
        Ok(published) => published.relay(events),
        Err(error) => {
            tracing::debug!("the session is not in the directory of live sessions: {error}");
            events
        }
    }
}

/// Sends `message` to the live session `to`, through the socket of the process that hosts it.
///
/// # Errors
/// The process is gone, refused the call, or the session is no longer there.
pub async fn deliver(to: &PeerCard, message: &CrossSessionMessage) -> Result<(), String> {
    let call = async {
        let stream = UnixStream::connect(to.socket())
            .await
            .map_err(|error| format!("{} is not reachable: {error}", to.name()))?;
        let (read, mut write) = stream.into_split();
        let mut params = serde_json::to_value(message).map_err(|error| error.to_string())?;
        params["to"] = Value::from(to.session_id().0.clone());
        let mut line = serde_json::to_vec(&Request::new(1, DELIVER, params))
            .map_err(|error| error.to_string())?;
        line.push(b'\n');
        write
            .write_all(&line)
            .await
            .map_err(|error| error.to_string())?;
        let answer = BufReader::new(read)
            .lines()
            .next_line()
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("{} closed the connection", to.name()))?;
        let response: Response =
            serde_json::from_str(&answer).map_err(|error| error.to_string())?;
        response
            .into_result()
            .map(drop)
            .map_err(|error| error.message().to_owned())
    };
    tokio::time::timeout(ANSWER, call)
        .await
        .map_err(|_| format!("{} did not answer", to.name()))?
}

async fn send(write: &mut tokio::net::unix::OwnedWriteHalf, response: &Response) -> io::Result<()> {
    let mut line = serde_json::to_vec(response).map_err(io::Error::other)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    write.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn two_hosts_see_each_other_and_exchange_a_message() {
        let dir = tempfile::tempdir().unwrap();
        let directory = Directory::new(dir.path().join("peers"));
        let first = PeerHost::bind(directory.clone(), dir.path().join("peers/a.sock")).unwrap();
        let second = PeerHost::bind(directory.clone(), dir.path().join("peers/b.sock")).unwrap();
        let (to_a, mut commands_a) = mpsc::channel(4);
        let (to_b, _commands_b) = mpsc::channel(4);
        let card = |id: &str, title: &str, host: &PeerHost| {
            PeerCard::new(
                SessionId(id.to_owned()),
                Some(title),
                "/w".into(),
                "default",
                host.socket().to_owned(),
            )
        };
        let _a = first.publish(card("a", "Api work", &first), to_a).unwrap();
        let b = second
            .publish(card("b", "Web work", &second), to_b)
            .unwrap();
        let listed = directory.list();
        assert_eq!(
            listed.iter().map(PeerCard::name).collect::<Vec<_>>(),
            ["api-work", "web-work"]
        );
        let message = CrossSessionMessage::new(b.card().name(), "the API is up");
        deliver(&listed[0], &message).await.unwrap();
        let Some(Command::Enqueue { text, .. }) = commands_a.recv().await else {
            panic!("the message is queued");
        };
        assert_eq!(text, message.wrapped());
        drop(b);
        assert_eq!(directory.list().len(), 1);
    }
}

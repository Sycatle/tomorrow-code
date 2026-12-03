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
use tmrw_core::{
    Command, CrossSessionMessage, Directory, Event, InboundDesk, InboundOutcome, PeerCard,
    PeerState, SessionId,
};
use tmrw_policy::{InboundPolicy, Verdict};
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

/// How a message reaches a session of the process, and where the client of the session hears of
/// the ones that wait for its user.
#[derive(Clone)]
struct Route {
    commands: mpsc::Sender<Command>,
    events: Option<mpsc::Sender<Event>>,
}

/// The sessions of the process that messages can reach, by id.
#[derive(Default)]
struct Routes(Mutex<HashMap<SessionId, Route>>);

impl Routes {
    fn add(&self, session: SessionId, commands: mpsc::Sender<Command>) {
        self.lock().insert(
            session,
            Route {
                commands,
                events: None,
            },
        );
    }

    fn listen(&self, session: &SessionId, events: mpsc::Sender<Event>) {
        if let Some(route) = self.lock().get_mut(session) {
            route.events = Some(events);
        }
    }

    fn remove(&self, session: &SessionId) {
        self.lock().remove(session);
    }

    fn get(&self, session: &SessionId) -> Option<Route> {
        self.lock().get(session).cloned()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SessionId, Route>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the socket of a process serves: its sessions, the directory that names them, and the
/// messages that wait for a user.
struct Hosted {
    routes: Routes,
    directory: Directory,
    desk: Arc<InboundDesk>,
}

impl Hosted {
    /// The policy of the session `to`, from the settings of its project, the user's and the
    /// managed ones, read as the message comes.
    fn policy(to: &PeerCard) -> InboundPolicy {
        let files = tmrw_config::Dirs::from_env()
            .ok()
            .map(|dirs| tmrw_policy::SettingsFiles::read(to.cwd(), dirs.config()))
            .map(|files| {
                files
                    .files()
                    .iter()
                    .filter_map(|file| {
                        Some((file.source(), serde_json::from_str(file.json()).ok()?))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let managed =
            std::fs::read_to_string(tmrw_context::managed_dir().join("managed-settings.json"))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        InboundPolicy::read(&files, managed.as_ref())
    }

    /// Tells the sender of `message` what became of it, as a word of the receiving session.
    async fn tell(&self, to: &PeerCard, message: &CrossSessionMessage, outcome: &str) {
        let Some(sender) = self.directory.find(&SessionId(message.sender().to_owned())) else {
            return;
        };
        let word = format!("Your message to {} was not delivered: {outcome}", to.name());
        let notice = CrossSessionMessage::new(to.name(), word).as_notice();
        let _ = deliver(&sender, &notice).await;
    }

    /// Holds `message` for the user of the session `to`; delivers it when approved, tells the
    /// sender when not.
    async fn hold(
        self: Arc<Self>,
        to: PeerCard,
        route: Route,
        message: CrossSessionMessage,
        expiry: Duration,
    ) {
        let session = to.session_id();
        let (id, wait) = self.desk.hold(&session.0, message.sender(), expiry);
        let preview = message.text().lines().next().unwrap_or_default().to_owned();
        let shown = match &route.events {
            Some(events) => events
                .send(Event::InboundHeld {
                    session_id: session.clone(),
                    id: id.clone(),
                    from: message.from().to_owned(),
                    preview,
                })
                .await
                .is_ok(),
            None => false,
        };
        let outcome = if shown {
            wait.await
        } else {
            InboundOutcome::Refused
        };
        self.desk.drop_held(&id);
        match outcome {
            InboundOutcome::Approved => {
                let _ = route.commands.send(message.into_command()).await;
            }
            InboundOutcome::Refused => self.tell(&to, &message, "its user declined it.").await,
            InboundOutcome::Expired => {
                self.tell(&to, &message, "its user did not answer in time.")
                    .await;
            }
        }
    }
}

/// The contact point of this process: its socket, and the cards of the sessions it hosts. The
/// socket goes when the last [`Published`] session does.
pub struct PeerHost {
    directory: Directory,
    socket: PathBuf,
    hosted: Arc<Hosted>,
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
        let hosted = Arc::new(Hosted {
            routes: Routes::default(),
            directory: directory.clone(),
            desk: Arc::new(InboundDesk::default()),
        });
        let uid = nix::unistd::getuid().as_raw();
        let accept = tokio::spawn(Self::accept(listener, hosted.clone(), uid));
        Ok(Arc::new(Self {
            directory,
            socket,
            hosted,
            accept,
        }))
    }

    /// Where the messages held for the user of a session of this process wait.
    pub fn desk(&self) -> Arc<InboundDesk> {
        self.hosted.desk.clone()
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
        self.hosted.routes.add(card.session_id().clone(), commands);
        Ok(Published {
            host: self.clone(),
            card,
            journal: None,
        })
    }

    async fn accept(listener: UnixListener, hosted: Arc<Hosted>, uid: u32) {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(Self::serve(stream, hosted.clone(), uid));
        }
    }

    async fn serve(stream: UnixStream, hosted: Arc<Hosted>, uid: u32) {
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
                Ok(request) => Self::answer(&hosted, request).await,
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

    async fn answer(hosted: &Arc<Hosted>, request: Request) -> Response {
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
        let (Some(route), Some(card)) = (hosted.routes.get(&to), hosted.directory.find(&to)) else {
            return Response::error(
                request.id,
                RpcError::refused("ENOSESSION", format!("no live session {}", to.0)),
            );
        };
        // A word of a host, or a message the user wrote (`tmrw queue`), is not a session's.
        let verdict = if message.is_notice()
            || message.sender().is_empty()
            || hosted.desk.trusts(&to.0, message.sender())
        {
            Verdict::Deliver
        } else {
            Hosted::policy(&card).judge(message.mode(), card.permission_mode())
        };
        match verdict {
            Verdict::Deliver => {
                if route.commands.send(message.into_command()).await.is_ok() {
                    Response::ok(request.id, json!({ "delivered": true }))
                } else {
                    Response::error(
                        request.id,
                        RpcError::refused("ENOSESSION", format!("no live session {}", to.0)),
                    )
                }
            }
            Verdict::Hold => {
                let expiry = Hosted::policy(&card).expiry();
                tokio::spawn(hosted.clone().hold(card, route, message, expiry));
                Response::ok(request.id, json!({ "delivered": false, "held": true }))
            }
            Verdict::Refuse(why) => Response::error(
                request.id,
                RpcError::refused(
                    "EREFUSED",
                    format!("{} refused the message: {why}", card.name()),
                ),
            ),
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
    ) -> futures::future::BoxFuture<'a, Result<tmrw_tools::Delivery, String>> {
        Box::pin(async move {
            let card = self
                .directory
                .find(&SessionId(to.id.clone()))
                .ok_or_else(|| format!("{} is no longer live.", to.name))?;
            let own = SessionId(own.to_owned());
            let sender = self.directory.find(&own);
            let from = sender.as_ref().map_or_else(
                || tmrw_core::peer_name(None, &own),
                |card| card.name().to_owned(),
            );
            let mode = sender.as_ref().map_or("", |card| card.permission_mode());
            deliver(
                &card,
                &CrossSessionMessage::new(from, text).sent_by(&own, mode),
            )
            .await
        })
    }
}

/// A session in the directory. Dropped, its card and its route go.
pub struct Published {
    host: Arc<PeerHost>,
    card: PeerCard,
    /// The journal whose title of the session the card follows.
    journal: Option<PathBuf>,
}

impl Published {
    pub fn card(&self) -> &PeerCard {
        &self.card
    }

    /// Passes the session's events on, keeping its card busy while a turn runs and idle between
    /// turns; the card goes when the session's events end.
    pub fn relay(mut self, mut events: mpsc::Receiver<Event>) -> mpsc::Receiver<Event> {
        let (sender, relayed) = mpsc::channel(events.max_capacity());
        self.host
            .hosted
            .routes
            .listen(self.card.session_id(), sender.clone());
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                if let Some(state) = Self::state_after(&event) {
                    self.set_state(state);
                }
                if matches!(event, Event::TurnEnd { .. }) {
                    self.follow_title();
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

    /// Names the card after the title the journal now holds: the person's, else the generated one.
    #[must_use]
    pub fn following(mut self, journal: PathBuf) -> Self {
        self.journal = Some(journal);
        self
    }

    fn follow_title(&mut self) {
        let Some(journal) = &self.journal else {
            return;
        };
        let id = &self.card.session_id().0;
        let title = tmrw_store::Journal::open(journal).ok().and_then(|journal| {
            [tmrw_store::TitleKind::Custom, tmrw_store::TitleKind::Ai]
                .into_iter()
                .find_map(|kind| journal.title(id, kind).ok().flatten())
        });
        if title.is_some_and(|title| self.card.retitle(&title)) {
            let _ = self.host.directory.publish(&self.card);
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
        self.host.hosted.routes.remove(self.card.session_id());
    }
}

/// The host of this process: its socket is bound once, and the sessions a `/clear` or a `/resume`
/// opens join it.
fn process_host(dirs: &tmrw_config::Dirs) -> io::Result<Arc<PeerHost>> {
    static HOST: std::sync::Mutex<Option<Arc<PeerHost>>> = std::sync::Mutex::new(None);
    let mut held = HOST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(host) = held.as_ref().filter(|host| !host.accept.is_finished()) {
        return Ok(host.clone());
    }
    let host = PeerHost::start(PeerHost::directory(dirs))?;
    *held = Some(host.clone());
    Ok(host)
}

/// Publishes the session a client of this process starts, and passes its events on through
/// [`Published::relay`], with the desk of the messages held for its user. Without a runtime
/// folder or a socket, the session runs unpublished and the events come as they are.
pub fn publish_session(
    session: SessionId,
    cwd: PathBuf,
    permission_mode: &str,
    commands: &mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
) -> (mpsc::Receiver<Event>, Option<Arc<InboundDesk>>) {
    let Ok(dirs) = tmrw_config::Dirs::from_env() else {
        return (events, None);
    };
    let published = process_host(&dirs).and_then(|host| {
        let card = PeerCard::new(
            session,
            None,
            cwd,
            permission_mode,
            host.socket().to_owned(),
        );
        let published = host
            .publish(card, commands.clone())?
            .following(dirs.journal());
        Ok((host.desk(), published))
    });
    match published {
        Ok((desk, published)) => (published.relay(events), Some(desk)),
        Err(error) => {
            tracing::debug!("the session is not in the directory of live sessions: {error}");
            (events, None)
        }
    }
}

/// Sends `message` to the live session `to`, through the socket of the process that hosts it.
///
/// # Errors
/// The process is gone, refused the call, or the session is no longer there.
pub async fn deliver(
    to: &PeerCard,
    message: &CrossSessionMessage,
) -> Result<tmrw_tools::Delivery, String> {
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
            .map(|result| match result["held"].as_bool() {
                Some(true) => tmrw_tools::Delivery::Held,
                _ => tmrw_tools::Delivery::Delivered,
            })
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

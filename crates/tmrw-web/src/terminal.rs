//! Persistent terminals (spec 2-web): a WebSocket to a terminal that the daemon owns. The page
//! closing detaches without killing; the next one gets the history replayed, then the live output.
//! A text or binary frame is typed into the program, except `\0resize:cols,rows`.

use std::io;
use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::ws::{Message, WebSocket};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::backend::Rejected;

/// The programs a terminal runs, in the folder of the project.
pub const PROGRAMS: [&str; 4] = ["claude", "codex", "tmrw", "shell"];

/// A live terminal of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TerminalInfo {
    pub id: String,
    pub program: String,
    pub project: String,
    /// The session it is attached to, if any.
    pub session: Option<String>,
}

/// What a client of a terminal sees: the history, then the output that follows it.
pub struct Attachment {
    pub history: Vec<u8>,
    pub live: broadcast::Receiver<Bytes>,
}

/// One terminal, which stays alive when nobody is attached.
#[async_trait]
pub trait Terminal: Send + Sync {
    /// The history and the live output, taken at the same instant: nothing is lost or doubled.
    fn attach(&self) -> Attachment;

    /// Types into the program.
    async fn write(&self, data: &[u8]) -> io::Result<()>;

    /// Gives the terminal a new size.
    fn resize(&self, cols: u16, rows: u16) -> io::Result<()>;
}

/// The terminals of the daemon.
#[async_trait]
pub trait Terminals: Send + Sync + 'static {
    /// The terminal `id`, started with `program` in the folder `project` if it does not exist yet.
    async fn open(
        &self,
        id: &str,
        program: &str,
        project: &str,
    ) -> Result<Arc<dyn Terminal>, Rejected>;

    /// The live terminals of `project`.
    fn list(&self, project: &str) -> Vec<TerminalInfo>;

    /// Attaches the terminal to a session, or detaches it with `None`.
    fn bind(&self, id: &str, session: Option<String>) -> Result<(), Rejected>;
}

#[derive(Deserialize)]
pub struct TerminalQuery {
    pub id: String,
    pub program: String,
    pub p: String,
}

#[derive(Deserialize)]
pub struct ProjectQuery {
    pub p: String,
}

#[derive(Deserialize)]
pub struct Binding {
    pub id: String,
    pub session: Option<String>,
}

fn resize_of(text: &str) -> Option<(u16, u16)> {
    let (cols, rows) = text.strip_prefix("\0resize:")?.split_once(',')?;
    Some((cols.trim().parse().ok()?, rows.trim().parse().ok()?))
}

/// Bridges the socket and the terminal until either ends; the terminal outlives the socket.
pub async fn bridge(mut socket: WebSocket, terminal: Arc<dyn Terminal>) {
    let Attachment { history, mut live } = terminal.attach();
    if !history.is_empty() && socket.send(Message::Binary(history.into())).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            output = live.recv() => match output {
                Ok(bytes) => {
                    if socket.send(Message::Binary(bytes)).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    let _ = socket.send(Message::Close(None)).await;
                    return;
                }
            },
            frame = socket.recv() => {
                let sent = match frame {
                    Some(Ok(Message::Text(text))) => match resize_of(&text) {
                        Some((cols, rows)) => terminal.resize(cols, rows),
                        None => terminal.write(text.as_bytes()).await,
                    },
                    Some(Ok(Message::Binary(data))) => terminal.write(&data).await,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => Ok(()),
                    _ => return,
                };
                if sent.is_err() {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resize_of;

    #[test]
    fn resize_frames_are_told_from_typing() {
        assert_eq!(resize_of("\0resize:120,40"), Some((120, 40)));
        assert_eq!(resize_of("ls\n"), None);
        assert_eq!(resize_of("\0resize:x,1"), None);
    }
}

//! A client of the daemon's socket: one call at a time, in order.

use std::io;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use super::protocol::{self, DaemonStatus, Request, Response, RpcError};

/// Why a call did not get an answer.
#[derive(Debug)]
pub enum CallError {
    /// No daemon listens on the socket.
    NotRunning,
    /// The daemon refused the call.
    Refused(RpcError),
    Io(io::Error),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => f.write_str("no daemon running"),
            Self::Refused(error) => f.write_str(error.message()),
            Self::Io(error) => write!(f, "the daemon did not answer: {error}"),
        }
    }
}

impl From<io::Error> for CallError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A connection to the daemon.
pub struct Client {
    lines: Lines<BufReader<OwnedReadHalf>>,
    write: OwnedWriteHalf,
    next_id: u64,
}

impl Client {
    /// Connects to the socket; a missing socket or a refused connection is `NotRunning`.
    pub async fn connect(socket: &Path) -> Result<Self, CallError> {
        let stream = UnixStream::connect(socket)
            .await
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => CallError::NotRunning,
                _ => CallError::Io(error),
            })?;
        let (read, write) = stream.into_split();
        Ok(Self {
            lines: BufReader::new(read).lines(),
            write,
            next_id: 1,
        })
    }

    /// The handshake: the daemon's pid, version and uptime.
    pub async fn hello(&mut self) -> Result<DaemonStatus, CallError> {
        let result = self
            .call(protocol::HELLO, json!({ "version": protocol::VERSION }))
            .await?;
        serde_json::from_value(result).map_err(|error| CallError::Io(io::Error::other(error)))
    }

    pub async fn status(&mut self) -> Result<DaemonStatus, CallError> {
        let result = self.call(protocol::STATUS, Value::Null).await?;
        serde_json::from_value(result).map_err(|error| CallError::Io(io::Error::other(error)))
    }

    /// Asks the daemon to stop, then waits up to `wait` for it to close the connection.
    pub async fn stop(mut self, keep_workers: bool, wait: Duration) -> Result<(), CallError> {
        self.call(protocol::STOP, json!({ "keep_workers": keep_workers }))
            .await?;
        let _ = tokio::time::timeout(wait, async {
            while let Ok(Some(_)) = self.lines.next_line().await {}
        })
        .await;
        Ok(())
    }

    /// The two halves of the connection, for a call that turns it into a raw stream.
    pub fn into_stream(self) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf) {
        (self.lines.into_inner(), self.write)
    }

    /// One call and its answer.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, CallError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line =
            serde_json::to_vec(&Request::new(id, method, params)).map_err(io::Error::other)?;
        line.push(b'\n');
        self.write.write_all(&line).await?;
        self.write.flush().await?;
        let Some(line) = self.lines.next_line().await? else {
            return Err(CallError::Io(io::ErrorKind::UnexpectedEof.into()));
        };
        let response: Response = serde_json::from_str(&line).map_err(io::Error::other)?;
        response.into_result().map_err(CallError::Refused)
    }
}

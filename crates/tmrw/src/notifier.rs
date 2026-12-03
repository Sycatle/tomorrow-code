//! Where `PushNotification` and `SendUserFile` go (decision « notifications »): a terminal that
//! is attached gets the escape sequence of its notification channel; a session without one
//! parks a notice in the inbox, which the web tab and the channels show, and the local desktop
//! gets `notify-send` when a graphical session exists.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use futures::future::BoxFuture;
use serde_json::json;
use tmrw_core::{Inbox, InboxKind, Parked, SessionId};
use tmrw_tools::Notifier;

pub struct SessionNotifier {
    inbox: Inbox,
    session: SessionId,
    cwd: PathBuf,
    terminal: bool,
}

impl SessionNotifier {
    pub fn new(inbox: Inbox, session: SessionId, cwd: PathBuf, terminal: bool) -> Self {
        Self {
            inbox,
            session,
            cwd,
            terminal,
        }
    }

    async fn park(&self, question: serde_json::Value) -> Result<(), String> {
        self.inbox
            .park(Parked {
                session: self.session.clone(),
                project: self.cwd.to_string_lossy().into_owned(),
                kind: InboxKind::Notice,
                question,
                recommendation: None,
                reversible: false,
            })
            .await
            .map(|_| ())
    }

    fn desktop(message: &str) {
        let graphical = ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some());
        if graphical {
            let _ = Command::new("notify-send")
                .args(["tmrw", message])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }
}

impl Notifier for SessionNotifier {
    fn push(&self, message: &str) -> BoxFuture<'_, Result<String, String>> {
        let message = message.to_owned();
        Box::pin(async move {
            if self.terminal {
                let mut err = std::io::stderr();
                let _ = write!(err, "\x1b]9;{message}\x07");
                let _ = err.flush();
                return Ok("Notification sent to the terminal.".into());
            }
            self.park(json!({"notice": message})).await?;
            Self::desktop(&message);
            Ok("Notification sent to the inbox.".into())
        })
    }

    fn send_file(
        &self,
        path: &str,
        message: Option<&str>,
    ) -> BoxFuture<'_, Result<String, String>> {
        let path = path.to_owned();
        let message = message.map(str::to_owned);
        Box::pin(async move {
            let full = self
                .cwd
                .join(&path)
                .canonicalize()
                .map_err(|error| format!("{path}: {error}"))?;
            if !full.is_file() {
                return Err(format!("{path} is not a file."));
            }
            self.park(json!({"file": full, "notice": message})).await?;
            Ok(format!("File {path} sent to the inbox."))
        })
    }
}

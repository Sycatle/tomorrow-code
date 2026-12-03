//! `PushNotification` and `SendUserFile`, as in Claude Code 2.1.330: the model tells the user
//! something now, or hands over a file. The host routes them ([`Notifier`], decision
//! « notifications »): the terminal when one is attached, else the inbox, the web tab and the
//! channels. `SendUserFile` is offered only when a remote surface exists.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::{Tool, parse_input};

/// Where a notification goes, which the host knows and the tools do not.
pub trait Notifier: Send + Sync {
    /// Notifies the user; the text the model reads back, `Err` when nothing was sent.
    fn push(&self, message: &str) -> BoxFuture<'_, Result<String, String>>;
    /// Hands the file at `path` (relative to the project) to the user, with `message`.
    fn send_file(&self, path: &str, message: Option<&str>)
    -> BoxFuture<'_, Result<String, String>>;
}

const PUSH_DESCRIPTION: &str = "This tool sends a desktop notification in the user's terminal. \
If Remote Control is connected, it also pushes to their phone. Either way, it pulls their \
attention from whatever they're doing \u{2014} a meeting, another task, dinner \u{2014} to this \
session. That's the cost. The benefit is they learn something now that they'd want to know now: \
a long task finished while they were away, a build is ready, you've hit something that needs \
their decision before you can continue.\n\nBecause a notification they didn't need is annoying \
in a way that accumulates, err toward not sending one. Don't notify for routine progress, or to \
announce you've answered something they asked seconds ago and are clearly still watching, or \
when a quick task completes. Notify when there's a real chance they've walked away and there's \
something worth coming back for \u{2014} or when they've explicitly asked you to notify \
them.\n\nKeep the message under 200 characters, one line, no markdown. Lead with what they'd \
act on \u{2014} \"build failed: 2 auth tests\" tells them more than \"task done\" and more than \
a status dump.\n\nWhen the user is actively at the terminal, your output already reaches them \
\u{2014} a notification on top of it would be a duplicate, so the tool skips it and says so. A \
\"not sent\" result is expected and only ever about this one notification: it was redundant, \
turned off, or had nowhere to go.";

const FILE_DESCRIPTION: &str = "Sends a file to the user's other device (the paired web client): \
a report, a log, a build artifact they would want in hand. The file is attached to an inbox \
entry and downloads from the web. Give a path inside the project and a short message saying \
what it is.";

pub struct PushNotification {
    notifier: Arc<dyn Notifier>,
}

impl PushNotification {
    pub fn new(notifier: Arc<dyn Notifier>) -> Self {
        Self { notifier }
    }
}

#[derive(Deserialize)]
struct PushInput {
    message: String,
}

impl Tool for PushNotification {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: true,
            name: "PushNotification".into(),
            description: PUSH_DESCRIPTION.into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "message": {
                        "description": "The notification body. Keep it under 200 characters; \
                            mobile OSes truncate.",
                        "type": "string",
                        "minLength": 1
                    },
                    "status": {"type": "string", "const": "proactive"}
                },
                "required": ["message"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<PushInput>("PushNotification", input)?;
            self.notifier.push(&input.message).await
        })
    }
}

pub struct SendUserFile {
    notifier: Arc<dyn Notifier>,
}

impl SendUserFile {
    pub fn new(notifier: Arc<dyn Notifier>) -> Self {
        Self { notifier }
    }
}

#[derive(Deserialize)]
struct FileInput {
    file_path: String,
    #[serde(default)]
    message: Option<String>,
}

impl Tool for SendUserFile {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: true,
            name: "SendUserFile".into(),
            description: FILE_DESCRIPTION.into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "file_path": {
                        "description": "The path of the file to send.",
                        "type": "string"
                    },
                    "message": {
                        "description": "A short note saying what the file is.",
                        "type": "string"
                    }
                },
                "required": ["file_path"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<FileInput>("SendUserFile", input)?;
            self.notifier
                .send_file(&input.file_path, input.message.as_deref())
                .await
        })
    }
}

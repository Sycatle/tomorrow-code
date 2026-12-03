//! `SendMessage` within the session, as in Claude Code 2.1.330 (decision L7-1): a message to a
//! background subagent of the session tree, by agentId or by name, or to the main conversation
//! from a background subagent. A subagent that runs gets it at its next tool round; one whose
//! run ended is resumed from its journaled transcript, in the background, and reports to the
//! sender.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::task::{AgentDef, Background, CALLER, Caller, Finished, SubagentRun, escape_xml};
use crate::{Tool, parse_input};

/// What resuming a background subagent needs, kept from its launch: its definition, its
/// description, its name, and the session it reports to.
#[derive(Clone)]
pub(crate) struct Launch {
    pub(crate) agent: AgentDef,
    pub(crate) description: String,
    pub(crate) name: Option<String>,
    pub(crate) parent: Caller,
}

/// Every background subagent of a session tree, running or ended, by agentId.
#[derive(Default)]
pub(crate) struct Addressbook(Mutex<Entries>);

#[derive(Default)]
struct Entries {
    /// Each with the rank of its last launch: the latest of a name answers to it.
    launches: HashMap<String, (u64, Launch)>,
    next: u64,
}

impl Addressbook {
    /// `id` was launched, or resumed, as `launch` says.
    pub(crate) fn write(&self, id: &str, launch: Launch) {
        let mut entries = self.lock();
        entries.next += 1;
        let rank = entries.next;
        entries.launches.insert(id.to_owned(), (rank, launch));
    }

    /// The subagent whose agentId is `key`, else the latest one named `key`.
    fn find(&self, key: &str) -> Option<(String, Launch)> {
        let entries = self.lock();
        if let Some((_, launch)) = entries.launches.get(key) {
            return Some((key.to_owned(), launch.clone()));
        }
        entries
            .launches
            .iter()
            .filter(|(_, (_, launch))| launch.name.as_deref() == Some(key))
            .max_by_key(|(_, (rank, _))| *rank)
            .map(|(id, (_, launch))| (id.clone(), launch.clone()))
    }

    /// The conversation at the top of the background subagents that led to `session`; `None`
    /// when `session` is no background subagent.
    fn root_of(&self, session: &str) -> Option<String> {
        let entries = self.lock();
        let mut current = entries.launches.get(session)?.1.parent.session.to_string();
        while let Some((_, launch)) = entries.launches.get(&current) {
            current = launch.parent.session.to_string();
        }
        Some(current)
    }

    /// How a message of `caller` names it: its name, its agentId, or `main`.
    fn sender(&self, caller: &Caller) -> String {
        let entries = self.lock();
        match entries.launches.get(caller.session.as_ref()) {
            Some((_, launch)) => launch
                .name
                .clone()
                .unwrap_or_else(|| caller.session.to_string()),
            None if caller.depth == 0 => MAIN.into(),
            None => caller.session.to_string(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

const MAIN: &str = "main";

/// Claude Code 2.1.330's description, without its cross-session part (decision L7-1).
const DESCRIPTION: &str = "# SendMessage\n\nSend a message to another agent.\n\n```json\n\
{\"to\": \"researcher\", \"summary\": \"assign task 1\", \"message\": \"start on task #1\"}\n```\n\n\
| `to` | |\n|---|---|\n| `\"researcher\"` | An agent of this session by name |\n| `\"main\"` | \
The main conversation (background subagents only) |\n\nYour plain text output is NOT visible to \
other agents \u{2014} to communicate, you MUST call this tool. Messages from teammates are \
delivered automatically; you don't check an inbox. Refer to agents by name \u{2014} names keep \
working after an agent completes (a send resumes it from its transcript). Use the raw `agentId` \
(format `a...-...`) from its spawn result only when the agent has no name, or when a newer agent \
took the name (latest wins). When relaying, don't quote the original \u{2014} it's already \
rendered to the user.\n";

pub struct SendMessage {
    background: Arc<Background>,
}

impl SendMessage {
    pub fn new(background: Arc<Background>) -> Self {
        Self { background }
    }

    async fn send(&self, input: Input) -> Result<String, String> {
        let caller = CALLER.try_with(Caller::clone).unwrap_or_default();
        let to = input.to.trim();
        if input.message.trim().is_empty() {
            return Err("Not sent: the message is empty.".into());
        }
        let book = self.background.book();
        let from = book.sender(&caller);
        if to == MAIN {
            let Some(root) = book.root_of(&caller.session) else {
                return Err(
                    "Not sent: \"main\" is the main conversation, which only a background \
                     subagent writes to."
                        .into(),
                );
            };
            self.deliver(&root, &caller.session, &from, &input.message);
            return Ok("Message sent to main's inbox".into());
        }
        let Some((id, launch)) = book.find(to) else {
            return Err(format!(
                "No agent named '{to}' is currently addressable. Spawn a new one or use the \
                 agent ID."
            ));
        };
        if id == *caller.session {
            return Err("Not sent: you cannot send a message to yourself.".into());
        }
        if self.background.runs(&id) {
            self.deliver(&id, &caller.session, &from, &input.message);
            return Ok(format!(
                "Agent \"{}\" is already running; queued your message for its next tool round.",
                launch.description
            ));
        }
        self.resume(id, launch, caller, input.message).await
    }

    /// Puts `message` of `from` in the inbox of `session`, read at its next tool round.
    fn deliver(&self, session: &str, sender: &str, from: &str, message: &str) {
        let notification = format!(
            "<agent-message from=\"{}\">\n{message}\n</agent-message>",
            escape_xml(from)
        );
        let report = Finished::told(
            sender.to_owned(),
            format!("Message from {from}"),
            Ok(message.to_owned()),
            notification,
        );
        self.background.post(session, report);
    }

    /// Opens the ended subagent `id` again with `message`, in the background; it reports to
    /// `caller`.
    async fn resume(
        &self,
        id: String,
        launch: Launch,
        caller: Caller,
        message: String,
    ) -> Result<String, String> {
        let runner = self
            .background
            .runner()
            .ok_or("Not sent: agents cannot be resumed in this session.")?;
        let slot = self.background.acquire()?;
        let launch = Launch {
            parent: caller.clone(),
            ..launch
        };
        let started = runner
            .resume(
                SubagentRun {
                    agent: launch.agent.clone(),
                    description: launch.description.clone(),
                    prompt: message,
                    parent: caller,
                },
                id,
            )
            .await?;
        let description = launch.description.clone();
        let id = self.background.follow(started, slot, launch);
        Ok(format!(
            "Agent \"{description}\" was resumed with your message and works in the background \
             (agentId: {id}). You will be notified automatically when it completes. You know \
             nothing about its results until that notification arrives."
        ))
    }
}

#[derive(Deserialize)]
struct Input {
    to: String,
    /// A label for the sender's own transcript row: not transmitted.
    #[serde(default)]
    #[allow(dead_code)]
    summary: Option<String>,
    message: String,
}

impl Tool for SendMessage {
    fn concurrent(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "SendMessage".into(),
            description: DESCRIPTION.into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "to": {
                        "description": "Recipient: the name or agentId of an agent of this \
                            session, or \"main\" (from a subagent)",
                        "type": "string",
                        "allOf": [
                            {"pattern": "^[^\\n\\r]*$"},
                            {"pattern": "^[\\s\\S]{0,300}$"}
                        ]
                    },
                    "summary": {
                        "description": "A 5-10 word label for your own transcript row (not \
                            transmitted \u{2014} the recipient previews the first line of \
                            `message`). Truncated to 200 characters rather than rejected.",
                        "type": "string",
                        "maxLength": 200
                    },
                    "message": {
                        "description": "Plain text message content. The recipient's human sees \
                            only the FIRST LINE as a one-line preview until they expand it, so \
                            make the first line a clear, self-contained sentence saying what this \
                            is about \u{2014} not a greeting, preamble, or bare @-mention.",
                        "type": "string"
                    }
                },
                "required": ["to", "message"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move { self.send(parse_input::<Input>("SendMessage", input)?).await })
    }
}

//! What the channel servers push into the session: queued as a prompt, the way a message
//! between sessions is.

use tmrw_core::{Command, Event};
use tmrw_mcp::{Channels, Inbound, PermissionRequest};
use tmrw_tools::{Answer, Topic};
use tokio::sync::mpsc;

/// Queues each message of the channels in the session, until the session ends, and turns the
/// answer of a channel to a relayed permission prompt into the answer of the person.
pub(super) fn forward(channels: &Channels, commands: mpsc::Sender<Command>) {
    let Some(mut inbound) = channels.take_inbound() else {
        return;
    };
    tokio::spawn(async move {
        while let Some(received) = inbound.recv().await {
            let text = match received {
                Inbound::Message { text, .. } => text,
                Inbound::Permission {
                    request_id, allow, ..
                } => {
                    let answer = if allow {
                        Answer::Allow
                    } else {
                        Answer::Deny { instruction: None }
                    };
                    let answered = Command::Permission {
                        id: request_id,
                        answer,
                    };
                    if commands.send(answered).await.is_err() {
                        return;
                    }
                    continue;
                }
                Inbound::Decision { .. } => continue,
            };
            let queued = Command::Enqueue {
                text,
                images: Vec::new(),
                after_turn: false,
                prepared: None,
                now: false,
            };
            if commands.send(queued).await.is_err() {
                return;
            }
        }
    });
}

/// `events`, with each call that asks relayed to the channels that take permission prompts: the
/// terminal and a channel race, and the first answer wins.
pub(super) fn relay_permissions(
    channels: &Channels,
    mut events: mpsc::Receiver<Event>,
) -> mpsc::Receiver<Event> {
    let (sender, receiver) = mpsc::channel(1024);
    let channels = channels.clone();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            if let Event::PermissionRequest { id, question, .. } = &event {
                if let Topic::Call {
                    summary, reason, ..
                } = &question.topic
                {
                    let request = PermissionRequest {
                        request_id: id.clone(),
                        tool_name: question.tool.clone(),
                        description: reason.clone(),
                        input_preview: summary.clone(),
                    };
                    channels.relay_permission(&request).await;
                }
            }
            if sender.send(event).await.is_err() {
                return;
            }
        }
    });
    receiver
}

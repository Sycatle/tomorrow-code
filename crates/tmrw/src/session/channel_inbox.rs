//! What the channel servers push into the session: queued as a prompt, the way a message
//! between sessions is.

use tmrw_core::Command;
use tmrw_mcp::{Channels, Inbound};
use tokio::sync::mpsc;

/// Queues each message of the channels in the session, until the session ends. A permission
/// answer waits for the host that relays prompts.
pub(super) fn forward(channels: &Channels, commands: mpsc::Sender<Command>) {
    let Some(mut inbound) = channels.take_inbound() else {
        return;
    };
    tokio::spawn(async move {
        while let Some(received) = inbound.recv().await {
            let Inbound::Message { text, .. } = received else {
                continue;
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

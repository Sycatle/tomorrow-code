//! `tmrw queue <session> "…"`: a message for a live session, queued at its next safe point
//! through the socket of the process that hosts it. A session that is not live is refused with
//! the command that resumes it.

use std::io::Write;

use clap::Args;
use tmrw_core::{CrossSessionMessage, Directory, PeerCard};

#[derive(Debug, Args)]
pub struct QueueArgs {
    /// The session: its id, the start of it, or its name in `/list-agents`
    session: String,
    /// The message
    #[arg(required = true, num_args = 1..)]
    message: Vec<String>,
}

impl QueueArgs {
    /// Returns the exit code.
    pub async fn run(&self, directory: &Directory, err: &mut dyn Write) -> i32 {
        let cards = directory.list();
        let Some(card) = self.find(&cards) else {
            let _ = writeln!(
                err,
                "tmrw queue: no live session {0}; resume it with `tmrw --resume {0}`",
                self.session
            );
            return 1;
        };
        let message = CrossSessionMessage::new("tmrw queue", self.message.join(" "));
        match crate::peers::deliver(card, &message).await {
            Ok(()) => 0,
            Err(error) => {
                let _ = writeln!(err, "tmrw queue: {error}");
                1
            }
        }
    }

    fn find<'a>(&self, cards: &'a [PeerCard]) -> Option<&'a PeerCard> {
        let key = self.session.as_str();
        cards
            .iter()
            .find(|card| card.session_id().0 == key || card.name() == key)
            .or_else(|| {
                let mut starts = cards
                    .iter()
                    .filter(|card| card.session_id().0.starts_with(key));
                starts.next().filter(|_| starts.next().is_none())
            })
    }
}

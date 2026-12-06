//! The prompts the user sends while a turn runs: each waits in a queue the host shows, until it
//! reaches the model. A prompt steers the turn that runs by default, at its next safe point: the end
//! of any call, even within a batch of parallel ones (it then follows the results of the message),
//! or the end of a streamed answer, which the turn carries on from. Nothing is cut short. One sent to wait for the end of the turn (Ctrl+Q) never steers it.
//! The prompts still waiting when a turn ends open the next one together, merged into one.

use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use tmrw_provider::{ContentBlock, ImageSource};
use tokio::sync::mpsc;

use crate::agent::Closed;
use crate::{Event, SessionId};

/// A prompt that waits in the queue, as the host shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedPrompt {
    id: u64,
    text: String,
    /// It waits for the end of the turn instead of steering it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    after_turn: bool,
}

impl QueuedPrompt {
    /// What [`crate::Command::Unqueue`] names it by.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// What the user typed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether it waits for the end of the turn instead of steering it.
    pub fn after_turn(&self) -> bool {
        self.after_turn
    }
}

/// A prompt the host sends to the queue ([`crate::Command::Enqueue`]).
pub(crate) struct Sent {
    pub(crate) text: String,
    pub(crate) images: Vec<ImageSource>,
    pub(crate) after_turn: bool,
    pub(crate) prepared: Option<String>,
}

/// How a queued prompt reached the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Inside the turn that runs, between two tool calls.
    Steered,
    /// As the prompt of a turn of its own.
    Turn,
}

struct Waiting {
    prompt: QueuedPrompt,
    images: Vec<ImageSource>,
    /// What the model reads, when it is not what the user typed.
    prepared: Option<String>,
}

impl Waiting {
    /// It may join the turn that runs: no image, and not held for the end of the turn.
    fn steers(&self) -> bool {
        self.images.is_empty() && !self.prompt.after_turn
    }

    /// What the model reads.
    fn read(self) -> String {
        self.prepared.unwrap_or(self.prompt.text)
    }
}

/// The prompt a turn opens with: the queued ones merged, as the user typed them and as the model
/// reads them.
pub(crate) struct Merged {
    pub(crate) shown: String,
    pub(crate) read: String,
    pub(crate) images: Vec<ImageSource>,
}

#[derive(Default)]
struct Queue {
    next: u64,
    waiting: Vec<Waiting>,
}

/// The queue of a session, shared by the loop that takes the commands and the turn that runs.
/// Each change is told to the host with [`Event::Queue`].
#[derive(Clone)]
pub(crate) struct PromptQueue {
    queue: Arc<Mutex<Queue>>,
    session: SessionId,
    events: mpsc::Sender<Event>,
}

impl PromptQueue {
    pub(crate) fn new(session: SessionId, events: mpsc::Sender<Event>) -> Self {
        Self {
            queue: Arc::default(),
            session,
            events,
        }
    }

    /// Queues a prompt; returns what names it.
    pub(crate) async fn push(&self, sent: Sent) -> Result<u64, Closed> {
        let id = {
            let mut queue = self.lock();
            let id = queue.next;
            queue.next += 1;
            queue.waiting.push(Waiting {
                prompt: QueuedPrompt {
                    id,
                    text: sent.text,
                    after_turn: sent.after_turn,
                },
                images: sent.images,
                prepared: sent.prepared,
            });
            id
        };
        self.changed().await?;
        Ok(id)
    }

    /// Takes the prompt `id` out of the queue, unsent. One that already left it is ignored.
    pub(crate) async fn remove(&self, id: u64) -> Result<(), Closed> {
        let removed = self.take(id).is_some();
        if removed {
            self.changed().await?;
        }
        Ok(())
    }

    /// Moves the prompt `id` to the place `to` of the queue (the last one past its end). One
    /// that already left it is ignored.
    pub(crate) async fn reorder(&self, id: u64, to: usize) -> Result<(), Closed> {
        let moved = {
            let mut queue = self.lock();
            let Some(at) = queue.waiting.iter().position(|w| w.prompt.id == id) else {
                return Ok(());
            };
            let waiting = queue.waiting.remove(at);
            let to = to.min(queue.waiting.len());
            queue.waiting.insert(to, waiting);
            at != to
        };
        if moved {
            self.changed().await?;
        }
        Ok(())
    }

    /// The prompt of the turn that starts: `id` and every prompt still waiting with it, out of
    /// the queue, merged in order; `None` when `id` already left it.
    pub(crate) async fn start(&self, id: u64) -> Result<Option<Merged>, Closed> {
        let waiting = {
            let mut queue = self.lock();
            if !queue.waiting.iter().any(|waiting| waiting.prompt.id == id) {
                return Ok(None);
            }
            std::mem::take(&mut queue.waiting)
        };
        let mut shown = Vec::with_capacity(waiting.len());
        let mut read = Vec::with_capacity(waiting.len());
        let mut images = Vec::new();
        for mut each in waiting {
            images.append(&mut each.images);
            shown.push(each.prompt.text.clone());
            read.push(each.read());
        }
        let merged = Merged {
            shown: shown.join("\n"),
            read: read.join("\n"),
            images,
        };
        self.delivered(merged.shown.clone(), Delivery::Turn).await?;
        self.changed().await?;
        Ok(Some(merged))
    }

    /// The prompts that steer the turn at this safe point, out of the queue, as the blocks that
    /// follow the results of the tools. A prompt with images, or held for the end of the turn,
    /// waits for a turn of its own.
    pub(crate) async fn steer(&self) -> Result<Vec<ContentBlock>, Closed> {
        let steered = {
            let mut queue = self.lock();
            if !queue.waiting.iter().any(Waiting::steers) {
                return Ok(Vec::new());
            }
            let (steered, kept) = std::mem::take(&mut queue.waiting)
                .into_iter()
                .partition::<Vec<_>, _>(Waiting::steers);
            queue.waiting = kept;
            steered
        };
        let mut blocks = Vec::with_capacity(steered.len());
        for waiting in steered {
            let shown = waiting.prompt.text.clone();
            blocks.push(ContentBlock::text(format!(
                "<system-reminder>\nThe user sent the following message:\n{}\n\nPlease \
                     address this message and continue with your tasks.\n</system-reminder>",
                waiting.read()
            )));
            self.delivered(shown, Delivery::Steered).await?;
        }
        self.changed().await?;
        Ok(blocks)
    }

    fn take(&self, id: u64) -> Option<Waiting> {
        let mut queue = self.lock();
        let at = queue
            .waiting
            .iter()
            .position(|waiting| waiting.prompt.id == id)?;
        Some(queue.waiting.remove(at))
    }

    async fn delivered(&self, text: String, delivery: Delivery) -> Result<(), Closed> {
        self.emit(Event::Delivered {
            session_id: self.session.clone(),
            text,
            delivery,
        })
        .await
    }

    async fn changed(&self) -> Result<(), Closed> {
        let prompts = self
            .lock()
            .waiting
            .iter()
            .map(|waiting| waiting.prompt.clone())
            .collect();
        self.emit(Event::Queue {
            session_id: self.session.clone(),
            prompts,
        })
        .await
    }

    async fn emit(&self, event: Event) -> Result<(), Closed> {
        self.events.send(event).await.map_err(|_| Closed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue() -> (PromptQueue, mpsc::Receiver<Event>) {
        let (events, received) = mpsc::channel(16);
        (PromptQueue::new(SessionId("s".into()), events), received)
    }

    fn sent(text: &str) -> Sent {
        Sent {
            text: text.into(),
            images: Vec::new(),
            after_turn: false,
            prepared: None,
        }
    }

    fn texts(event: Event) -> Vec<String> {
        match event {
            Event::Queue { prompts, .. } => prompts.iter().map(|p| p.text().to_owned()).collect(),
            other => panic!("not a queue: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_prompt_steers_the_turn_and_one_with_images_waits_for_its_own() {
        let (queue, mut events) = queue();
        queue.push(sent("also the CLI")).await.ok();
        let image = ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "AA==".into(),
        };
        let pictured = queue
            .push(Sent {
                images: vec![image],
                ..sent("this one")
            })
            .await
            .ok()
            .unwrap();
        assert_eq!(texts(events.recv().await.unwrap()), ["also the CLI"]);
        events.recv().await;

        let blocks = queue.steer().await.ok().unwrap();

        assert!(
            matches!(&blocks[..], [ContentBlock::Text { text, .. }] if text.contains("also the CLI"))
        );
        assert_eq!(
            events.recv().await,
            Some(Event::Delivered {
                session_id: SessionId("s".into()),
                text: "also the CLI".into(),
                delivery: Delivery::Steered,
            })
        );
        assert_eq!(texts(events.recv().await.unwrap()), ["this one"]);
        let started = queue.start(pictured).await.ok().unwrap().unwrap();
        assert_eq!(
            (started.read.as_str(), started.images.len()),
            ("this one", 1)
        );
        assert!(queue.start(pictured).await.ok().unwrap().is_none());
    }

    #[tokio::test]
    async fn a_removed_prompt_leaves_the_queue_unsent() {
        let (queue, mut events) = queue();
        let id = queue.push(sent("never mind")).await.ok().unwrap();
        events.recv().await;

        queue.remove(id).await.ok();

        assert!(texts(events.recv().await.unwrap()).is_empty());
        assert!(queue.steer().await.ok().unwrap().is_empty());
        assert!(events.try_recv().is_err(), "nothing to tell");
    }

    #[tokio::test]
    async fn a_prompt_held_for_the_end_never_steers_and_what_waits_opens_one_turn_merged() {
        let (queue, mut events) = queue();
        let held = queue
            .push(Sent {
                after_turn: true,
                ..sent("then the docs")
            })
            .await
            .ok()
            .unwrap();
        queue
            .push(Sent {
                prepared: Some("read @a.rs\n<file a.rs>".into()),
                after_turn: true,
                ..sent("read @a.rs")
            })
            .await
            .ok();
        let queued = events.recv().await;
        assert!(
            matches!(&queued, Some(Event::Queue { prompts, .. }) if prompts[0].after_turn()),
            "{queued:?}"
        );
        events.recv().await;

        assert!(queue.steer().await.ok().unwrap().is_empty());
        let merged = queue.start(held).await.ok().unwrap().unwrap();

        assert_eq!(merged.shown, "then the docs\nread @a.rs");
        assert_eq!(merged.read, "then the docs\nread @a.rs\n<file a.rs>");
        assert_eq!(
            events.recv().await,
            Some(Event::Delivered {
                session_id: SessionId("s".into()),
                text: merged.shown,
                delivery: Delivery::Turn,
            })
        );
        assert!(texts(events.recv().await.unwrap()).is_empty());
    }
}

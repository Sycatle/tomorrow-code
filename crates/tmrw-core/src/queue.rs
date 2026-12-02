//! The prompts the user sends while a turn runs: each waits in a queue the host shows, until it
//! reaches the model. A prompt steers the turn that runs by default: it joins the next results of
//! tools, the safe point between two calls (as Claude Code does). One the turn ends before is the
//! prompt of the next turn.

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
}

impl QueuedPrompt {
    /// What [`crate::Command::Unqueue`] names it by.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn text(&self) -> &str {
        &self.text
    }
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
    pub(crate) async fn push(&self, text: String, images: Vec<ImageSource>) -> Result<u64, Closed> {
        let id = {
            let mut queue = self.lock();
            let id = queue.next;
            queue.next += 1;
            queue.waiting.push(Waiting {
                prompt: QueuedPrompt { id, text },
                images,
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

    /// The prompt `id`, out of the queue, as the prompt of the turn that starts; `None` when it
    /// already left it.
    pub(crate) async fn start(
        &self,
        id: u64,
    ) -> Result<Option<(String, Vec<ImageSource>)>, Closed> {
        let Some(Waiting { prompt, images }) = self.take(id) else {
            return Ok(None);
        };
        self.delivered(prompt.text.clone(), Delivery::Turn).await?;
        self.changed().await?;
        Ok(Some((prompt.text, images)))
    }

    /// The prompts that steer the turn at this safe point, out of the queue, as the blocks that
    /// follow the results of the tools. A prompt with images waits for a turn of its own.
    pub(crate) async fn steer(&self) -> Result<Vec<ContentBlock>, Closed> {
        let steered = {
            let mut queue = self.lock();
            if queue
                .waiting
                .iter()
                .all(|waiting| !waiting.images.is_empty())
            {
                return Ok(Vec::new());
            }
            let (steered, kept) = std::mem::take(&mut queue.waiting)
                .into_iter()
                .partition::<Vec<_>, _>(|waiting| waiting.images.is_empty());
            queue.waiting = kept;
            steered
        };
        let mut blocks = Vec::with_capacity(steered.len());
        for Waiting { prompt, .. } in steered {
            blocks.push(ContentBlock::Text {
                text: format!(
                    "<system-reminder>\nThe user sent the following message:\n{}\n\nPlease \
                     address this message and continue with your tasks.\n</system-reminder>",
                    prompt.text
                ),
            });
            self.delivered(prompt.text, Delivery::Steered).await?;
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

    fn texts(event: Event) -> Vec<String> {
        match event {
            Event::Queue { prompts, .. } => prompts.iter().map(|p| p.text().to_owned()).collect(),
            other => panic!("not a queue: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_prompt_steers_the_turn_and_one_with_images_waits_for_its_own() {
        let (queue, mut events) = queue();
        queue.push("also the CLI".into(), Vec::new()).await.ok();
        let image = ImageSource::Base64 {
            media_type: "image/png".into(),
            data: "AA==".into(),
        };
        let pictured = queue
            .push("this one".into(), vec![image])
            .await
            .ok()
            .unwrap();
        assert_eq!(texts(events.recv().await.unwrap()), ["also the CLI"]);
        events.recv().await;

        let blocks = queue.steer().await.ok().unwrap();

        assert!(
            matches!(&blocks[..], [ContentBlock::Text { text }] if text.contains("also the CLI"))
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
        assert_eq!((started.0.as_str(), started.1.len()), ("this one", 1));
        assert!(queue.start(pictured).await.ok().unwrap().is_none());
    }

    #[tokio::test]
    async fn a_removed_prompt_leaves_the_queue_unsent() {
        let (queue, mut events) = queue();
        let id = queue
            .push("never mind".into(), Vec::new())
            .await
            .ok()
            .unwrap();
        events.recv().await;

        queue.remove(id).await.ok();

        assert!(texts(events.recv().await.unwrap()).is_empty());
        assert!(queue.steer().await.ok().unwrap().is_empty());
        assert!(events.try_recv().is_err(), "nothing to tell");
    }
}

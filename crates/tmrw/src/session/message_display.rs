//! `MessageDisplay`: each batch of newly completed lines of an assistant message passes through
//! the hooks before the screen shows it. What they give in `displayContent` takes the place of
//! the lines on screen; the stored message and what the model reads do not change.

use std::collections::HashMap;

use tmrw_core::{Event, SessionId};
use tmrw_hooks::{Fire, HookEvent, Hooks};
use tokio::sync::mpsc;

/// The message of one conversation on its way to the screen.
#[derive(Default)]
struct Stream {
    turn: Option<String>,
    message: Option<String>,
    /// The flush to come, from zero in each message.
    index: u64,
    /// The text of the line not complete yet.
    pending: String,
}

/// The events of the core as the screen shows them.
pub struct MessageDisplay {
    hooks: Hooks,
    streams: HashMap<SessionId, Stream>,
}

impl MessageDisplay {
    /// `events` as the screen shows them: as they are when no hook listens to `MessageDisplay`.
    pub fn wrap(hooks: Hooks, mut events: mpsc::Receiver<Event>) -> mpsc::Receiver<Event> {
        if !hooks.listens(HookEvent::MessageDisplay) {
            return events;
        }
        let (sender, receiver) = mpsc::channel(1024);
        let mut display = Self {
            hooks,
            streams: HashMap::new(),
        };
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                for event in display.pass(event).await {
                    if sender.send(event).await.is_err() {
                        return;
                    }
                }
            }
        });
        receiver
    }

    /// What the screen gets for `event`: the text deltas wait for their line to end, and the
    /// end of the message flushes what is left, before the event that ends it.
    async fn pass(&mut self, event: Event) -> Vec<Event> {
        match event {
            Event::TurnStarted { ref session_id, .. } => {
                self.streams.entry(session_id.clone()).or_default().turn = Some(super::uuid());
                vec![event]
            }
            Event::TextDelta { session_id, text } => {
                let stream = self.streams.entry(session_id.clone()).or_default();
                stream.message.get_or_insert_with(super::uuid);
                stream.pending.push_str(&text);
                let Some(end) = stream.pending.rfind('\n') else {
                    return Vec::new();
                };
                let delta = stream.pending.drain(..=end).collect::<String>();
                self.flush(&session_id, delta, false)
                    .await
                    .map(|text| Event::TextDelta { session_id, text })
                    .into_iter()
                    .collect()
            }
            Event::AssistantMessage { ref session_id, .. }
            | Event::TurnEnd { ref session_id, .. } => {
                let session_id = session_id.clone();
                let mut out = Vec::new();
                let open = self
                    .streams
                    .get_mut(&session_id)
                    .filter(|stream| stream.message.is_some())
                    .map(|stream| std::mem::take(&mut stream.pending));
                if let Some(delta) = open
                    && let Some(text) = self.flush(&session_id, delta, true).await
                {
                    out.push(Event::TextDelta { session_id, text });
                }
                out.push(event);
                out
            }
            other => vec![other],
        }
    }

    /// Runs the hooks on `delta`: what to show in its place, `None` for nothing.
    async fn flush(&mut self, session: &SessionId, delta: String, last: bool) -> Option<String> {
        let stream = self.streams.entry(session.clone()).or_default();
        let turn = stream.turn.get_or_insert_with(super::uuid).clone();
        let message = stream.message.get_or_insert_with(super::uuid).clone();
        let index = stream.index;
        stream.index += 1;
        if last {
            stream.message = None;
            stream.index = 0;
        }
        let fire = Fire::new(HookEvent::MessageDisplay, &session.0)
            .field("turn_id", turn)
            .field("message_id", message)
            .field("index", index)
            .field("final", last)
            .field("delta", delta.as_str());
        let outcome = self.hooks.fire(fire).await;
        let shown = outcome.display_content().map_or(delta, str::to_owned);
        (!shown.is_empty()).then_some(shown)
    }
}

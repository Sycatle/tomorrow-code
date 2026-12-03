//! The frames waiting for one client, bounded in bytes: a client that falls behind by more than
//! the bound is cut, and comes back from where it stopped or from a snapshot. It never makes the
//! daemon grow.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use futures::Stream;
use tokio::sync::mpsc;

/// What one client may have waiting.
pub(crate) const CLIENT_QUEUE_BYTES: usize = 256 * 1024;

/// The client is gone, or cut for being too slow.
#[derive(Debug)]
pub(crate) struct Cut;

pub(crate) struct Outbox {
    frames: mpsc::UnboundedSender<Bytes>,
    queued: Arc<AtomicUsize>,
    bound: usize,
}

impl Outbox {
    /// The outbox and the stream that drains it into the response.
    pub(crate) fn new(bound: usize) -> (Self, impl Stream<Item = Bytes> + Send + 'static) {
        let (frames, mut receiver) = mpsc::unbounded_channel::<Bytes>();
        let queued = Arc::new(AtomicUsize::new(0));
        let drained = Arc::clone(&queued);
        let stream = futures::stream::poll_fn(move |context| {
            receiver.poll_recv(context).map(|frame| {
                frame.inspect(|frame| {
                    drained.fetch_sub(frame.len(), Ordering::Relaxed);
                })
            })
        });
        (
            Self {
                frames,
                queued,
                bound,
            },
            stream,
        )
    }

    pub(crate) fn push(&self, frame: Bytes) -> Result<(), Cut> {
        let size = frame.len();
        if self.queued.fetch_add(size, Ordering::Relaxed) + size > self.bound {
            return Err(Cut);
        }
        self.frames.send(frame).map_err(|_| Cut)
    }

    /// Resolves when the client has gone.
    pub(crate) async fn closed(&self) {
        self.frames.closed().await;
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;

    use super::*;

    #[tokio::test]
    async fn a_client_past_the_bound_is_cut() {
        let (outbox, stream) = Outbox::new(10);
        assert!(outbox.push(Bytes::from_static(b"12345")).is_ok());
        assert!(outbox.push(Bytes::from_static(b"12345")).is_ok());
        assert!(outbox.push(Bytes::from_static(b"1")).is_err());
        let mut stream = Box::pin(stream);
        assert_eq!(stream.next().await.as_deref(), Some(&b"12345"[..]));
    }

    #[tokio::test]
    async fn drained_frames_free_the_bound() {
        let (outbox, stream) = Outbox::new(10);
        let mut stream = Box::pin(stream);
        for _ in 0..5 {
            outbox.push(Bytes::from_static(b"1234567890")).unwrap();
            stream.next().await.unwrap();
        }
    }
}

//! A page's deltas as server-sent events: `: open` first, then each delta numbered by its `seq`
//! (`id:`), so that the browser resumes with `Last-Event-ID`. A `seq` the backend no longer holds
//! gets a `resync` event: the client takes a new snapshot.

use std::convert::Infallible;
use std::future::Future;

use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::StreamExt;
use serde::Serialize;
use tmrw_web_types::{Delta, DetailDelta};
use tokio::sync::broadcast;

use crate::backend::Follow;
use crate::outbox::{CLIENT_QUEUE_BYTES, Cut, Outbox};

const OPEN: &[u8] = b": open\n\n";
const RESYNC: &[u8] = b": open\n\nevent: resync\ndata: \n\n";

/// A delta and its number.
pub(crate) trait Numbered: Serialize + Clone + Send + 'static {
    fn seq(&self) -> u64;
}

impl Numbered for Delta {
    fn seq(&self) -> u64 {
        self.seq
    }
}

impl Numbered for DetailDelta {
    fn seq(&self) -> u64 {
        self.seq
    }
}

/// The response that streams `follow` to one client.
/// It ends when `cut` resolves: the device of the client was revoked.
pub(crate) fn stream<D: Numbered>(
    follow: Follow<D>,
    cut: impl Future<Output = ()> + Send + 'static,
) -> Response {
    let body = match follow {
        Follow::Lost => Body::from(Bytes::from_static(RESYNC)),
        Follow::From { missed, live } => {
            let (outbox, frames) = Outbox::new(CLIENT_QUEUE_BYTES);
            tokio::spawn(relay(outbox, missed, live, cut));
            let opening = futures::stream::once(async { Bytes::from_static(OPEN) });
            Body::from_stream(opening.chain(frames).map(Ok::<_, Infallible>))
        }
    };
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    // A reverse proxy (`tailscale serve`, nginx) must not hold the events back.
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

/// Moves the deltas into the client's outbox until it goes, falls behind, or the feed ends.
async fn relay<D: Numbered>(
    outbox: Outbox,
    missed: Vec<D>,
    mut live: broadcast::Receiver<D>,
    cut: impl Future<Output = ()>,
) {
    tokio::pin!(cut);
    let mut last = 0;
    for delta in missed {
        if send(&outbox, &delta, &mut last).is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            () = outbox.closed() => return,
            () = &mut cut => return,
            received = live.recv() => match received {
                Ok(delta) => {
                    if send(&outbox, &delta, &mut last).is_err() {
                        return;
                    }
                }
                // Behind the feed: cut, the client resumes from its last id.
                Err(broadcast::error::RecvError::Lagged(_) | broadcast::error::RecvError::Closed) => return,
            },
        }
    }
}

fn send<D: Numbered>(outbox: &Outbox, delta: &D, last: &mut u64) -> Result<(), Cut> {
    let seq = delta.seq();
    if seq <= *last {
        return Ok(());
    }
    *last = seq;
    let data = match serde_json::to_string(delta) {
        Ok(data) => data,
        Err(error) => {
            tracing::error!(%error, seq, "delta does not serialize");
            return Err(Cut);
        }
    };
    outbox.push(Bytes::from(format!("id: {seq}\ndata: {data}\n\n")))
}

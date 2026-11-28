//! The loop that turns an SSE response into [`StreamEvent`]s, shared by the adapters whose stream
//! has no terminal event of its own to wait for (Gemini ends with the body, Chat Completions with
//! `[DONE]` or the body).

use crate::anthropic::network_error;
use crate::sse::SseParser;
use crate::{ProviderError, StreamEvent};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use std::collections::VecDeque;

pub(crate) trait Decode: Send + 'static {
    /// Decodes one SSE payload.
    fn feed(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError>;

    /// Called once when the body ends without the decoder having finished: the last events, or
    /// the error of a stream that was cut.
    fn end(&mut self) -> Result<Vec<StreamEvent>, ProviderError>;

    /// The decoder saw the end of the response and wants nothing more.
    fn done(&self) -> bool;
}

struct Decoding<D> {
    body: BoxStream<'static, Result<Vec<u8>, reqwest::Error>>,
    parser: SseParser,
    decoder: D,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
    finished: bool,
}

pub(crate) fn decode<D: Decode>(
    response: reqwest::Response,
    decoder: D,
) -> impl futures::Stream<Item = Result<StreamEvent, ProviderError>> {
    let state = Decoding {
        body: response
            .bytes_stream()
            .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
            .boxed(),
        parser: SseParser::default(),
        decoder,
        queue: VecDeque::new(),
        finished: false,
    };
    stream::unfold(state, |mut state| async move {
        loop {
            if let Some(item) = state.queue.pop_front() {
                return Some((item, state));
            }
            if state.finished {
                return None;
            }
            match state.body.next().await {
                Some(Ok(chunk)) => {
                    let payloads = state.parser.push(&chunk);
                    state.feed(payloads);
                }
                Some(Err(error)) => {
                    state.queue.push_back(Err(network_error(error)));
                    state.finished = true;
                }
                None => {
                    let payloads = state.parser.finish();
                    state.feed(payloads);
                    if !state.finished {
                        state.finished = true;
                        match state.decoder.end() {
                            Ok(events) => state.queue.extend(events.into_iter().map(Ok)),
                            Err(error) => state.queue.push_back(Err(error)),
                        }
                    }
                }
            }
        }
    })
}

impl<D: Decode> Decoding<D> {
    /// Decodes SSE payloads into the queue; the first decoding error ends the stream.
    fn feed(&mut self, payloads: Vec<String>) {
        for payload in payloads {
            match self.decoder.feed(&payload) {
                Ok(events) => self.queue.extend(events.into_iter().map(Ok)),
                Err(error) => {
                    self.queue.push_back(Err(error));
                    self.finished = true;
                    return;
                }
            }
            if self.decoder.done() {
                self.finished = true;
                return;
            }
        }
    }
}

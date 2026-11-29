//! Entry points to the hot paths of the Anthropic adapter, for the `tmrw-perf` micro-benches.
//! Behind the `bench` feature; not part of the API.

use crate::Request;
use crate::anthropic::prepare;
use crate::sse::{Decoder, SseParser};

/// Builds the Anthropic request body the way a real call does and returns its size in bytes.
pub fn prepare_body(request: &Request, oauth: bool) -> usize {
    prepare(request, oauth).body.len()
}

/// Frames and decodes a whole SSE stream delivered in `chunk_size` pieces, like the network
/// does, and returns the number of events it produced.
///
/// # Panics
/// When the stream does not decode: the bench feeds it a stream it built itself.
pub fn decode_stream(sse: &[u8], chunk_size: usize) -> usize {
    let mut parser = SseParser::default();
    let mut decoder = Decoder::default();
    let mut events = 0;
    for chunk in sse.chunks(chunk_size) {
        for payload in parser.push(chunk) {
            events += decoder.feed(&payload).expect("a valid stream").len();
        }
    }
    events
}

//! Entry points to the hot paths of the adapters, for the `tmrw-perf` micro-benches.
//! Behind the `bench` feature; not part of the API.

use crate::anthropic::prepare;
use crate::shared::{self, Body};
use crate::sse::{Decoder, SseParser};
use crate::{Endpoint, OpenAiProvider, Request, compat, gemini};

/// The adapters whose request bodies the benches build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adapter {
    Anthropic,
    OpenAi,
    Gemini,
    Compat,
}

impl Adapter {
    pub const ALL: [Adapter; 4] = [Self::Anthropic, Self::OpenAi, Self::Gemini, Self::Compat];

    /// The name the cases of the report carry.
    pub fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Gemini => "gemini",
            Self::Compat => "compat",
        }
    }
}

/// What preparing a request made.
#[derive(Debug, Clone, Copy)]
pub struct Prepared {
    /// The size of the body, in bytes.
    pub bytes: usize,
    /// The parts it is made of, a run kept from the request before counting as one.
    pub parts: usize,
    /// The messages of the history that were translated and joined for it, as opposed to taken
    /// from what the request before kept.
    pub assembled: u64,
}

/// An adapter ready to prepare requests the way a real call does.
pub struct Preparer {
    adapter: Adapter,
    openai: OpenAiProvider,
    endpoint: Endpoint,
}

impl Preparer {
    pub fn new(adapter: Adapter) -> Self {
        Self {
            adapter,
            openai: OpenAiProvider::new(),
            endpoint: Endpoint::default(),
        }
    }

    pub fn adapter(&self) -> Adapter {
        self.adapter
    }

    pub(crate) fn body(&self, request: &Request) -> Body {
        match self.adapter {
            Adapter::Anthropic => prepare(request, true, &[]).body,
            Adapter::OpenAi => self.openai.api_body(request),
            Adapter::Gemini => gemini::api_key_body(request),
            Adapter::Compat => compat::request_body(&self.endpoint, &request.model, request),
        }
    }

    /// Builds the body of `request` and measures it.
    pub fn prepare(&self, request: &Request) -> Prepared {
        let before = shared::assembled();
        let body = self.body(request);
        Prepared {
            bytes: body.len(),
            parts: body.parts(),
            assembled: shared::assembled() - before,
        }
    }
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

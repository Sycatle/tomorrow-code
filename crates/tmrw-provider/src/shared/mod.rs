//! The history as it travels (#58): each message is serialized once, when it is added, and the
//! session, every request and the journal share those bytes. A request body is assembled from
//! them as pieces, never rebuilt as one value, and what an adapter assembled for the messages of
//! one request is kept for the next, which assembles only what was added.
//!
//! - `message`: the message, its bytes, its index and the translation it keeps;
//! - `transcript`: the messages of a request, cheap to clone;
//! - `prefix`: how an adapter assembles them, and the prefixes kept for the next request;
//! - `runs`: the pieces of those prefixes, shared by the bodies that carry them;
//! - `persistent`: the tables that grow with the messages without being copied;
//! - `wire`: how an adapter writes a message, and the holes of what it writes;
//! - `body`: the request body assembled from the pieces;
//! - `tools`: the tools of a request, written once per adapter and kept with their specs;
//! - `json`: the canonical form of the JSON the adapters write.

mod body;
mod json;
mod message;
mod persistent;
mod prefix;
mod runs;
mod tools;
mod transcript;
mod wire;

pub(crate) use body::{Body, Top};
pub(crate) use json::{canonical, joined};
pub(crate) use message::Anchor;
pub use message::{Recorded, SharedMessage};
#[cfg(any(test, feature = "bench"))]
pub(crate) use prefix::assembled;
pub(crate) use prefix::{Assembly, Plain};
pub(crate) use runs::Items;
pub use tools::ToolSpecs;
pub(crate) use tools::{Canonical, Referenced, ToolFormat, array};
pub use transcript::Transcript;
pub(crate) use wire::{Fragment, FragmentBuilder, ToolNames, WireFormat};

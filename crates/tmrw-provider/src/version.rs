//! The version tmrw shows and sends as its identity (User-Agent, `clientInfo`, the head of the
//! story): the build's `TMRW_VERSION`, which the binary sets at its start. It is set at run time
//! rather than compiled into each crate, so that a new commit rebuilds only the binary.

use std::sync::OnceLock;

static VERSION: OnceLock<&'static str> = OnceLock::new();

/// Sets the version of the build, once; later calls change nothing.
pub fn set_version(version: &'static str) {
    let _ = VERSION.set(version);
}

/// The version of the build; the crate's own before the binary set it (tests, other tools).
pub fn version() -> &'static str {
    VERSION.get().copied().unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// `tmrw/<version>`, the User-Agent of tmrw.
pub fn user_agent() -> String {
    format!("tmrw/{}", version())
}

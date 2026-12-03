//! Where the permission mode of the main conversation goes, so that a resume (`-c`, `--resume`,
//! `/resume`) takes it back.

use std::sync::Arc;

use tmrw_core::{Journal, SessionId};

use crate::cli::PermissionMode;

/// The journal and the session whose mode it keeps: the one the screen shows.
pub(crate) struct ModeRecord {
    journal: Arc<dyn Journal>,
    session: SessionId,
}

impl std::fmt::Debug for ModeRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ModeRecord").field(&self.session.0).finish()
    }
}

impl ModeRecord {
    pub fn new(journal: Arc<dyn Journal>, session: SessionId) -> Self {
        Self { journal, session }
    }

    /// Notes that the session is in `mode` from now on. The row is queued at once, from any
    /// thread; only a full queue leaves it to a task, when there is a runtime to run one.
    pub fn write(&self, mode: PermissionMode) {
        let queued = self.journal.permission_mode(&self.session, mode.name());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(queued);
        }
    }
}

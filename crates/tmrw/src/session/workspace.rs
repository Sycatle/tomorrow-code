//! The snapshots of a session, as the terminal client asks for them.

use std::sync::Arc;

use tmrw_tools::Checkpoints;
use tmrw_tui::{DiffScope, Undo, Workspace};

/// `/undo` and `/diff` over the snapshots of the session's project.
#[derive(Debug)]
pub struct SnapshotWorkspace {
    checkpoints: Arc<Checkpoints>,
}

impl SnapshotWorkspace {
    pub fn new(checkpoints: Arc<Checkpoints>) -> Self {
        Self { checkpoints }
    }
}

impl Workspace for SnapshotWorkspace {
    fn begin_turn(&self) {
        self.checkpoints.begin_turn();
    }

    fn undo(&self) -> Result<Undo, String> {
        match self.checkpoints.undo() {
            Ok(Some(paths)) => Ok(Undo::Restored(paths)),
            Ok(None) => Ok(Undo::Nothing),
            Err(error) => Err(error.to_string()),
        }
    }

    fn diff(&self, scope: DiffScope) -> Result<String, String> {
        match scope {
            DiffScope::Session => self.checkpoints.diff_session(),
            DiffScope::LastTurn => self.checkpoints.diff_last_turn(),
        }
        .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use tmrw_tools::ShadowRepo;

    use super::*;

    #[test]
    fn the_workspace_follows_the_turns_of_the_checkpoints() {
        let project = tempfile::tempdir().unwrap();
        let shadow = tempfile::tempdir().unwrap();
        let file = project.path().join("f.txt");
        std::fs::write(&file, "before").unwrap();
        let checkpoints = Arc::new(Checkpoints::new(
            ShadowRepo::for_project(shadow.path(), project.path()),
            "s",
        ));
        let workspace = SnapshotWorkspace::new(checkpoints.clone());

        assert_eq!(workspace.undo(), Ok(Undo::Nothing));
        workspace.begin_turn();
        checkpoints.before_mutation();
        std::fs::write(&file, "after").unwrap();

        let patch = workspace.diff(DiffScope::LastTurn).unwrap();
        assert!(
            patch.contains("-before") && patch.contains("+after"),
            "{patch}"
        );
        assert_eq!(workspace.diff(DiffScope::Session).unwrap(), patch);
        assert_eq!(workspace.undo(), Ok(Undo::Restored(vec!["f.txt".into()])));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
    }
}

//! The switchover to `tmrw` (spec 1, slice 7): proposed in the inbox once the parity matrix is
//! complete, never before.

use serde_json::json;

use crate::{Inbox, InboxKind, Parked, SessionId};

/// The statuses of the rows of the parity matrix (`docs/internal/parity.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParityMatrix {
    rows: usize,
    open: usize,
}

impl ParityMatrix {
    /// Reads the table rows outside the « Hors périmètre » section, as `docs/internal/parity-totals.sh`
    /// does: the status is the last cell of a row.
    pub fn parse(text: &str) -> Self {
        let (mut rows, mut open, mut out) = (0, 0, false);
        for line in text.lines() {
            if line.starts_with("## ") {
                out = line.starts_with("## Hors périmètre");
            }
            if out || !line.starts_with('|') {
                continue;
            }
            let cells: Vec<&str> = line.split('|').collect();
            if cells.len() < 6 {
                continue;
            }
            let status = cells[cells.len() - 2].trim();
            if status == "Statut" || status.chars().all(|c| c == '-') {
                continue;
            }
            rows += 1;
            if !matches!(status, "fait" | "remplacé" | "hors périmètre") {
                open += 1;
            }
        }
        Self { rows, open }
    }

    /// Every row is `fait`, `remplacé` or `hors périmètre`.
    pub fn is_complete(&self) -> bool {
        self.rows > 0 && self.open == 0
    }
}

/// Proposes the switchover in the inbox, once.
pub struct Switchover {
    inbox: Inbox,
    project: String,
}

impl Switchover {
    pub fn new(inbox: Inbox, project: String) -> Self {
        Self { inbox, project }
    }

    /// Parks the proposal when `matrix` is complete and none waits yet. `true` when it parked.
    pub async fn propose(&self, matrix: &ParityMatrix) -> Result<bool, String> {
        if !matrix.is_complete() {
            return Ok(false);
        }
        let session = SessionId("switchover".into());
        let waiting = self.inbox.pending_of(&session).await?;
        if !waiting.is_empty() {
            return Ok(false);
        }
        self.inbox
            .park(Parked {
                session,
                project: self.project.clone(),
                kind: InboxKind::Notice,
                question: json!({
                    "notice": "The parity matrix is at 100 %: the switchover to tmrw can be decided.",
                    "switchover": true,
                }),
                recommendation: None,
                reversible: false,
            })
            .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str =
        "| Fonction | Source | Équivalent | Tranche | Statut |\n|---|---|---|---|---|\n";

    #[test]
    fn open_rows_block_the_switchover() {
        let open = format!("{HEAD}| a | CC | x | 1 | fait |\n| b | CC | y | 7 | à faire |\n");
        assert!(!ParityMatrix::parse(&open).is_complete());
        let done = format!("{HEAD}| a | CC | x | 1 | fait |\n| b | CC | y | 7 | remplacé |\n");
        assert!(ParityMatrix::parse(&done).is_complete());
    }
}

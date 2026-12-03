//! The backlog file read from a frozen copy of the repository's `docs/backlog.md`.

use tmrw_work::{BacklogFile, TicketState};

#[test]
fn the_repository_backlog_reads_into_objectives_and_tickets() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/backlog.md");
    let mut backlog = BacklogFile::at(path);
    let snapshot = backlog.read().unwrap();
    let objectives: Vec<_> = snapshot.objectives().iter().map(|o| o.name()).collect();
    assert!(objectives.contains(&"Phase 3 : tranche 4"));
    let phase_0 = snapshot
        .tickets_of("Phase 0 : stabiliser (faite le 2026-12-01)")
        .count();
    assert_eq!(phase_0, 10);
    let worktrees = snapshot
        .tickets()
        .iter()
        .find(|t| t.reference().as_str() == "#182")
        .unwrap();
    assert_eq!(worktrees.state(), TicketState::Todo);
    assert_eq!(worktrees.section(), Some("Remise à plat"));

    // A second reading gives the same references.
    let again = backlog.read().unwrap();
    assert_eq!(snapshot.tickets(), again.tickets());
}

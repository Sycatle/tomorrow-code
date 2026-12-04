//! The GitHub adapter against a real repository: `TMRW_SYNC_SANDBOX=owner/repo cargo test -p
//! tmrw-work --test github_live -- --ignored`. It creates one issue there, takes it, lets the
//! repository move it behind tmrw's back (`gh issue close`), and checks the synchronisation sees the
//! conflict, the write on a moved issue is refused, and a write after a fresh read goes through.
//! The token is `gh auth token`'s, as in the daemon.

use std::process::Command;

use tmrw_work::{Error, GithubSource, NewTicket, Sync, TicketRef, TicketSource, TicketState};

/// Moves the issue as a person would, outside tmrw.
fn gh(repo: &str, verb: &str, issue: &TicketRef) {
    let number = issue.as_str().trim_start_matches('#');
    let status = Command::new("gh")
        .args(["issue", verb, number, "-R", repo])
        .status()
        .unwrap();
    assert!(status.success(), "gh issue {verb} {number}");
}

/// Reads the source until `issue` shows `state`: the list of issues of GitHub lags a few seconds
/// behind a write.
async fn read_until(
    source: &mut GithubSource,
    issue: &TicketRef,
    state: TicketState,
) -> tmrw_work::Snapshot {
    for _ in 0..30 {
        let snapshot = source.snapshot().await.unwrap();
        let seen = snapshot
            .tickets()
            .iter()
            .find(|ticket| ticket.reference() == issue)
            .map(|ticket| ticket.state());
        if seen == Some(state) {
            return snapshot;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    panic!("{issue} never showed {state:?}");
}

#[tokio::test]
#[ignore = "writes to the GitHub repository named by TMRW_SYNC_SANDBOX"]
async fn the_synchronisation_holds_against_a_real_repository() {
    let repo = std::env::var("TMRW_SYNC_SANDBOX").expect("TMRW_SYNC_SANDBOX=owner/repo");
    let mut source = GithubSource::new(&repo);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let title = format!("tmrw live sync {stamp}");
    let issue = source
        .create(NewTicket {
            title: title.clone(),
            objective: None,
            parent: None,
        })
        .await
        .unwrap();

    let first = read_until(&mut source, &issue, TicketState::Todo).await;

    let mut sync = Sync::default();
    source
        .set_state(&issue, TicketState::Working)
        .await
        .unwrap();
    sync.wrote(issue.clone(), TicketState::Working);
    gh(&repo, "close", &issue);

    let second = read_until(&mut source, &issue, TicketState::Delivered).await;
    let changes = sync.compare(&second, first.tickets());
    let conflict = changes
        .conflicts
        .iter()
        .find(|conflict| conflict.reference == issue)
        .expect("the source moving a written ticket is a conflict");
    assert_eq!(
        (conflict.written, conflict.seen),
        (TicketState::Working, TicketState::Delivered)
    );

    gh(&repo, "reopen", &issue);
    // The reopening reaches the API before the write is tried.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let refused = source.set_state(&issue, TicketState::Delivered).await;
    assert!(
        matches!(refused, Err(Error::Conflict(_))),
        "a write on an issue moved since the last read is refused: {refused:?}"
    );

    // Reopened, it keeps the label tmrw wrote: taken again.
    read_until(&mut source, &issue, TicketState::Working).await;
    source
        .set_state(&issue, TicketState::Delivered)
        .await
        .unwrap();
    read_until(&mut source, &issue, TicketState::Delivered).await;
}

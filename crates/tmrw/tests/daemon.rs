//! The daemon through its socket: handshake, status, single instance, 0600 and stop.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use tmrw::daemon::{CallError, Client, DaemonPaths, Origin, StartError, Supervisor, VERSION};

fn paths(dir: &std::path::Path) -> DaemonPaths {
    DaemonPaths::new(
        dir.join("run/daemon.sock"),
        dir.join("state/daemon.lock"),
        dir.join("state/daemon.log"),
    )
}

#[tokio::test]
async fn the_daemon_answers_on_its_socket_then_stops() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(dir.path());
    let supervisor = Supervisor::start(paths.clone(), Origin::Foreground).unwrap();
    let mode = std::fs::metadata(paths.socket())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(matches!(
        Supervisor::start(paths.clone(), Origin::Foreground),
        Err(StartError::Running(Some(pid))) if pid == std::process::id()
    ));
    let served = tokio::spawn(supervisor.serve());

    let mut client = Client::connect(paths.socket()).await.unwrap();
    let status = client.hello().await.unwrap();
    assert_eq!(status.pid, std::process::id());
    assert_eq!(status.version, VERSION);
    assert_eq!(status.origin, Origin::Foreground);
    assert!(status.check_version().is_ok());

    client.stop(false, Duration::from_secs(5)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), served)
        .await
        .unwrap()
        .unwrap();
    assert!(!paths.socket().exists());
    assert!(matches!(
        Client::connect(paths.socket()).await,
        Err(CallError::NotRunning)
    ));
    let log = std::fs::read_to_string(paths.log()).unwrap();
    assert!(log.contains("[daemon] exit: shutdown requested via control socket"));
}

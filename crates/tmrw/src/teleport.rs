//! `tmrw teleport <host> [session]` sends a session to the daemon of a host, `tmrw --teleport
//! <session> [--remote <host>]` brings it back (ADR 0002, D7). The package goes through the SSH
//! bridge; the source is then frozen, read-only, and says where it went.

use std::io::Write;

use clap::Args;
use serde_json::json;
use tmrw_config::Dirs;
use tmrw_store::Journal;

use crate::daemon::protocol::{TELEPORT_EXPORT, TELEPORT_FREEZE, TELEPORT_IMPORT};
use crate::daemon::teleport::Departures;
use crate::daemon::{CallError, Client, DaemonPaths};

#[derive(Debug, Args)]
pub struct TeleportArgs {
    /// The host as `ssh` names it (see `tmrw remote add`)
    pub host: String,
    /// The session to send (default: the latest of this directory)
    pub session: Option<String>,
}

/// The message of a frozen session that someone tries to resume, `None` when it is here.
pub fn frozen(dirs: &Dirs, session: &str) -> Option<String> {
    let host = Departures::beside(&dirs.journal()).host(session)?;
    Some(format!(
        "Session {session} was teleported to {host} and is read-only here. Bring it back with `tmrw --teleport {session} --remote {host}`."
    ))
}

async fn client(paths: &DaemonPaths) -> Result<Client, CallError> {
    match paths.host() {
        Some(_) => paths.connect().await,
        None => crate::daemon::ensure(paths, false).await,
    }
}

/// Which way the package goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// From this machine to `host`.
    Send,
    /// From `host` to this machine.
    Bring,
}

/// Moves the session; returns the exit code.
pub async fn run(
    dirs: &Dirs,
    way: Way,
    host: Option<&str>,
    session: Option<&str>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    match transfer(dirs, way, host, session).await {
        Ok(line) => {
            let _ = writeln!(out, "{line}");
            0
        }
        Err(message) => {
            let _ = writeln!(err, "Error: {message}");
            1
        }
    }
}

async fn transfer(
    dirs: &Dirs,
    way: Way,
    host: Option<&str>,
    session: Option<&str>,
) -> Result<String, String> {
    let local = DaemonPaths::from_dirs(dirs, None);
    let id = match (way, session) {
        (_, Some(id)) => id.to_owned(),
        (Way::Bring, None) => return Err("--teleport needs the session to bring back".into()),
        (Way::Send, None) => {
            let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
            Journal::open(&dirs.journal())
                .and_then(|journal| journal.latest_session(&cwd.to_string_lossy()))
                .map_err(|error| error.to_string())?
                .ok_or("no session in this directory to send")?
        }
    };
    let host = match (host, Departures::beside(&dirs.journal()).host(&id)) {
        (Some(host), _) => host.to_owned(),
        (None, Some(away)) => away,
        (None, None) => return Err("name the host with --remote <host>".into()),
    };
    if let Some(message) = crate::daemon::sessions::running_in_background(&local, &id).await
        && way == Way::Send
    {
        return Err(message);
    }
    let remote = local.clone().over(dirs, Some(&host));
    let (source, target) = match way {
        Way::Send => (&local, &remote),
        Way::Bring => (&remote, &local),
    };
    let mut from = client(source).await.map_err(|error| error.to_string())?;
    let package = from
        .call(TELEPORT_EXPORT, json!({ "session": id }))
        .await
        .map_err(|error| error.to_string())?;
    let mut to = client(target).await.map_err(|error| error.to_string())?;
    let landed = to
        .call(TELEPORT_IMPORT, json!({ "package": package }))
        .await
        .map_err(|error| error.to_string())?;
    let (gone_to, place) = match way {
        Way::Send => (host.as_str(), host.clone()),
        Way::Bring => ("this machine", "here".to_owned()),
    };
    from.call(TELEPORT_FREEZE, json!({ "session": id, "host": gone_to }))
        .await
        .map_err(|error| error.to_string())?;
    let cwd = landed["cwd"].as_str().unwrap_or_default();
    Ok(format!("session {id} is now {place}, in {cwd}"))
}

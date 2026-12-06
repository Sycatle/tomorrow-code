//! The daemon's protocol: JSON-RPC 2.0, one message per line (NDJSON), on its Unix socket. The
//! `Command` and `Event` of `tmrw-core` travel as they are, as the params and results of later
//! methods.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The version of this binary, which the handshake exchanges.
pub const VERSION: &str = env!("TMRW_VERSION");

/// The methods of the control socket.
pub(crate) const HELLO: &str = "hello";
pub(crate) const STATUS: &str = "status";
pub(crate) const STOP: &str = "stop";
pub(crate) const JOB_SPAWN: &str = "job.spawn";
pub(crate) const JOB_LIST: &str = "job.list";
pub(crate) const JOB_LOGS: &str = "job.logs";
pub(crate) const JOB_STOP: &str = "job.stop";
pub(crate) const JOB_RM: &str = "job.rm";
pub(crate) const JOB_RESPAWN: &str = "job.respawn";
pub(crate) const JOB_ATTACH: &str = "job.attach";
pub(crate) const JOB_REPLY: &str = "job.reply";
pub(crate) const JOB_STATE: &str = "job.state";
pub(crate) const JOB_BEAT: &str = "job.beat";
/// What a session does, event by event, and the prompts it gets: a notification, unanswered.
pub(crate) const JOB_NEWS: &str = "job.news";
pub(crate) const BATCH_START: &str = "batch.start";
pub(crate) const INTENT_LAUNCH: &str = "intent.launch";
pub(crate) const WORK_WATCH: &str = "work.watch";
/// The repositories of a group ticket, chosen before its work starts.
pub(crate) const TICKET_REPOS: &str = "ticket.repos";
pub(crate) const WORK_SYNC: &str = "work.sync";
/// Cuts or restarts the pilot of the project of `root`: `{on}` sets it, without it flips it.
pub(crate) const PILOT_SWITCH: &str = "pilot.switch";
/// The next item of the backlog of the project of `root`, now (« go »).
pub(crate) const PILOT_NEXT: &str = "pilot.next";
pub(crate) const TRIGGER_FIRE: &str = "trigger.fire";
pub(crate) const ROUTINE: &str = "routine";
pub(crate) const WORK_VISIT: &str = "work.visit";
pub(crate) const TELEPORT_EXPORT: &str = "teleport.export";
pub(crate) const TELEPORT_IMPORT: &str = "teleport.import";
pub(crate) const TELEPORT_FREEZE: &str = "teleport.freeze";
pub(crate) const TELEPORT_CODE_EXPORT: &str = "teleport.code_export";
pub(crate) const TELEPORT_CODE_IMPORT: &str = "teleport.code_import";
/// Where a new session would run: the chosen host, else the preferred one, else the most room.
pub(crate) const SESSION_ROUTE: &str = "session.route";
/// Starts a session on a host, in the copy of its project there.
pub(crate) const SESSION_PLACE: &str = "session.place";
/// The diff of a session against the base of its branch, from the daemon that runs it; with
/// `host`, forwarded to that host over the bridge.
pub(crate) const SESSION_DIFF: &str = "session.diff";
/// The branch of a session on a host comes back: pushed to the git remote, else fetched here.
/// With `host`, `cwd` and `branch` as given; with `id` only, the session this machine started on
/// a host (a delivery asked for), once per head.
pub(crate) const SESSION_RETURN: &str = "session.return";
/// The accounts a holder delegated to this host, with the expiry of the token in use.
pub(crate) const ACCOUNT_DELEGATED: &str = "account.delegated";
/// A fresh access token of a delegated account, pushed by its holder.
pub(crate) const ACCOUNT_DELEGATE: &str = "account.delegate";

/// JSON-RPC's codes, and the one of the daemon's own refusals.
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const INVALID_REQUEST: i64 = -32600;
pub(crate) const REFUSED: i64 = -32000;

/// A call from a client.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Request {
    jsonrpc: String,
    pub(crate) id: Value,
    pub(crate) method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub(crate) params: Value,
}

impl Request {
    pub(crate) fn new(id: u64, method: &str, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id: Value::from(id),
            method: method.to_owned(),
            params,
        }
    }
}

/// The daemon's answer to one call: a result, or an error.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Response {
    jsonrpc: String,
    id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

impl Response {
    pub(crate) fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub(crate) fn error(id: Value, error: RpcError) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }

    pub(crate) fn into_result(self) -> Result<Value, RpcError> {
        match (self.result, self.error) {
            (_, Some(error)) => Err(error),
            (Some(result), None) => Ok(result),
            (None, None) => Ok(Value::Null),
        }
    }
}

/// A JSON-RPC error; `data.errno` names the daemon's refusals (`EPEERUID`…) as Claude Code does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    code: i64,
    pub(crate) message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<ErrorData>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ErrorData {
    errno: String,
}

impl RpcError {
    pub(crate) fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub(crate) fn refused(errno: &str, message: impl Into<String>) -> Self {
        Self {
            code: REFUSED,
            message: message.into(),
            data: Some(ErrorData {
                errno: errno.to_owned(),
            }),
        }
    }

    pub fn errno(&self) -> Option<&str> {
        self.data.as_ref().map(|data| data.errno.as_str())
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

/// Who started the daemon: `daemon run` in a terminal, the systemd unit, or a client on demand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Foreground,
    Service,
    Transient,
}

impl Origin {
    pub fn name(self) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::Service => "service",
            Self::Transient => "transient",
        }
    }
}

/// What the handshake and `status` say about the running daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub pid: u32,
    pub version: String,
    pub uptime_secs: u64,
    pub origin: Origin,
    pub log: String,
    /// The ceiling of sessions this daemon runs at once (`maxConcurrent`); absent from an older
    /// daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub places: Option<usize>,
}

impl DaemonStatus {
    /// A client refuses a daemon older than itself: it could not keep the client's sessions.
    pub fn check_version(&self) -> Result<(), String> {
        self.check_against(VERSION)
    }

    /// The check of a client at version `ours`.
    fn check_against(&self, ours: &str) -> Result<(), String> {
        if parse(&self.version) < parse(ours) {
            return Err(
                "the background service that is running is an older version, which can't keep \
                 this session's profile. Run tmrw daemon stop --any, which stops background \
                 sessions, and try again. If it runs as a service, run tmrw daemon install \
                 instead. Continue a session that was stopped with tmrw --resume, as you started it"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

/// `1.2.3` as numbers, a missing or unreadable part as 0.
fn parse(version: &str) -> Vec<u64> {
    version
        .split(['.', '-', '+'])
        .take(3)
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// The uptime as `2d 3h`, `4m 5s`: the two largest units.
pub fn format_uptime(secs: u64) -> String {
    let parts = [
        (secs / 86_400, "d"),
        (secs / 3_600 % 24, "h"),
        (secs / 60 % 60, "m"),
        (secs % 60, "s"),
    ];
    let first = parts.iter().position(|(n, _)| *n > 0).unwrap_or(3);
    parts[first..]
        .iter()
        .take(2)
        .map(|(n, unit)| format!("{n}{unit}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_daemon_is_refused_and_a_newer_one_is_not() {
        let status = |version: &str| DaemonStatus {
            pid: 1,
            version: version.to_owned(),
            uptime_secs: 0,
            origin: Origin::Foreground,
            log: String::new(),
            places: None,
        };
        assert!(status("1.1.9").check_against("1.2.0").is_err());
        assert!(status("1.2.0").check_against("1.2.0").is_ok());
        assert!(status("999.0.0").check_against("1.2.0").is_ok());
        assert!(status(VERSION).check_version().is_ok());
    }

    #[test]
    fn uptime_keeps_the_two_largest_units() {
        assert_eq!(format_uptime(5), "5s");
        assert_eq!(format_uptime(3_725), "1h 2m");
        assert_eq!(format_uptime(90_061), "1d 1h");
    }
}

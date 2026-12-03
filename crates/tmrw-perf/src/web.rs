//! The sobriety of the web server (spec 2-web § 1): what `tmrw-web` adds to the daemon when it
//! serves nobody, and what each connected client costs, its event stream open and at rest.
//!
//! Measured in a process of its own (the hidden `web` command), like a load point, so that no
//! earlier heap blurs `RssAnon`: the runtime first, then the server bound on an ephemeral port with
//! an idle backend, then [`CLIENTS`] clients on `/api/events`. The clients are blocking sockets of a
//! plain thread, whose memory is the kernel's, not this process's.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tmrw_web::{Backend, Devices, Follow, Rejected, WebServer, WebSettings};
use tmrw_web_types::{
    Change, Command, Delta, DetailDelta, DeviceKind, Reply, SessionDetail, Snapshot,
};
use tokio::sync::broadcast;

use crate::load::{median, rss_anon_kib};

/// Clients connected for the per-client figure.
pub const CLIENTS: usize = 50;

/// The web server's memory, in KiB of `RssAnon`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct WebFootprint {
    /// Growth when the server is bound and serving, with no client.
    pub idle_server_kib: f64,
    /// Growth with [`CLIENTS`] streams open, over the client count.
    pub client_kib: f64,
    /// Growth while a client that reads nothing is fed [`FLOOD`] deltas and cut.
    pub slow_growth_kib: f64,
    /// 1 when a client resuming from a `seq` the backend lost is sent a `resync` event, else 0.
    pub resynced: f64,
}

/// Deltas published to the client that reads nothing, each of [`DELTA_BYTES`].
const FLOOD: u64 = 4000;
const DELTA_BYTES: usize = 4096;

/// A backend with nothing to say: the cost measured is the server's.
struct Idle {
    live: broadcast::Sender<Delta>,
}

#[async_trait]
impl Backend for Idle {
    fn snapshot(&self) -> Snapshot {
        Snapshot::default()
    }

    fn follow(&self, since: Option<u64>) -> Follow<Delta> {
        if since.is_some() {
            return Follow::Lost;
        }
        Follow::From {
            missed: Vec::new(),
            live: self.live.subscribe(),
        }
    }

    fn session(&self, _id: &str) -> Option<SessionDetail> {
        None
    }

    fn follow_session(&self, _id: &str, _since: Option<u64>) -> Option<Follow<DetailDelta>> {
        None
    }

    async fn execute(&self, _command: Command) -> Result<Option<Reply>, Rejected> {
        Ok(None)
    }
}

/// One measurement in this process.
///
/// # Errors
/// When the server cannot bind or a client cannot open its stream.
pub fn run_point() -> Result<WebFootprint, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(settle());
    let before = rss();
    let live = broadcast::channel(64).0;
    let backend = Arc::new(Idle { live: live.clone() });
    let store = std::env::temp_dir().join(format!("tmrw-perf-devices-{}", std::process::id()));
    let devices = Devices::new(&store);
    let code = devices
        .mint("http://127.0.0.1/pair")
        .map_err(|error| error.to_string())?
        .code;
    let token = devices
        .redeem(&code, "perf", DeviceKind::Laptop)
        .ok_or("the perf device does not pair")?;
    let server = runtime
        .block_on(WebServer::bind(
            &WebSettings::new(0, Vec::new()),
            backend,
            devices,
        ))
        .map_err(|error| format!("cannot bind the web server: {error}"))?;
    let address = server.local_addr().map_err(|error| error.to_string())?;
    runtime.spawn(server.serve(std::future::pending()));
    runtime.block_on(settle());
    let idle = rss();
    let clients = std::thread::spawn({
        let token = token.clone();
        move || open_clients(address, &token, CLIENTS, "/api/events")
    })
    .join()
    .map_err(|_| "the client thread panicked".to_owned())??;
    runtime.block_on(settle());
    let connected = rss();
    drop(clients);
    runtime.block_on(settle());
    let calm = rss();
    let slow = std::thread::spawn({
        let token = token.clone();
        move || open_clients(address, &token, 1, "/api/events")
    })
    .join()
    .map_err(|_| "the client thread panicked".to_owned())??;
    for seq in 1..=FLOOD {
        let _ = live.send(Delta {
            seq,
            change: Change::DecisionRemove {
                id: "x".repeat(DELTA_BYTES),
            },
        });
        if seq % 64 == 0 {
            runtime.block_on(tokio::task::yield_now());
        }
    }
    runtime.block_on(settle());
    let flooded = rss();
    drop(slow);
    let resynced = resync_seen(address, &token)?;
    Ok(WebFootprint {
        slow_growth_kib: (flooded - calm).max(0.0),
        resynced: f64::from(u8::from(resynced)),
        idle_server_kib: (idle - before).max(0.0),
        client_kib: ((connected - idle) / CLIENTS as f64).max(0.0),
    })
}

/// A client resuming from a `seq` the backend no longer holds is told to take a snapshot.
fn resync_seen(address: SocketAddr, token: &str) -> Result<bool, String> {
    let mut stream = open_clients(address, token, 1, "/api/events?since=0")?
        .pop()
        .ok_or("no stream")?;
    let mut seen = Vec::new();
    let mut chunk = [0; 512];
    while !String::from_utf8_lossy(&seen).contains("event: resync") {
        match stream.read(&mut chunk) {
            Ok(read) if read > 0 => seen.extend_from_slice(&chunk[..read]),
            _ => return Ok(false),
        }
    }
    Ok(true)
}

fn open_clients(
    address: SocketAddr,
    token: &str,
    count: usize,
    path: &str,
) -> Result<Vec<TcpStream>, String> {
    (0..count)
        .map(|_| {
            let mut stream = TcpStream::connect(address).map_err(|error| error.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .map_err(|error| error.to_string())?;
            stream
                .write_all(
                    format!(
                        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: tmrw_device={token}\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .map_err(|error| error.to_string())?;
            let mut seen = Vec::new();
            let mut chunk = [0; 512];
            while !String::from_utf8_lossy(&seen).contains(": open") {
                let read = stream
                    .read(&mut chunk)
                    .map_err(|error| format!("event stream did not open: {error}"))?;
                if read == 0 {
                    return Err("event stream closed before it opened".into());
                }
                seen.extend_from_slice(&chunk[..read]);
            }
            Ok(stream)
        })
        .collect()
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

fn rss() -> f64 {
    rss_anon_kib().unwrap_or(0) as f64
}

/// Runs [`run_point`] `runs` times, each in a fresh child process of this binary, and keeps the
/// medians.
///
/// # Errors
/// When a child fails or prints something that is not a [`WebFootprint`].
pub fn run_points(runs: usize) -> Result<WebFootprint, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let samples = (0..runs.max(1))
        .map(|_| {
            let output = std::process::Command::new(&exe)
                .arg("web-point")
                .stderr(std::process::Stdio::inherit())
                .output()
                .map_err(|error| format!("cannot start {}: {error}", exe.display()))?;
            if !output.status.success() {
                return Err(format!("web point failed: {}", output.status));
            }
            serde_json::from_slice::<WebFootprint>(&output.stdout)
                .map_err(|error| format!("web point: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let of = |pick: fn(&WebFootprint) -> f64| median(&samples.iter().map(pick).collect::<Vec<_>>());
    Ok(WebFootprint {
        idle_server_kib: of(|footprint| footprint.idle_server_kib),
        client_kib: of(|footprint| footprint.client_kib),
        slow_growth_kib: of(|footprint| footprint.slow_growth_kib),
        resynced: of(|footprint| footprint.resynced).floor(),
    })
}

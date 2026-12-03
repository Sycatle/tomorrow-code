//! The routes, behind the gate: the snapshots and deltas of the pages, the commands, and the front
//! for everything else.

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use tmrw_web_types::Command;
use tokio::net::TcpListener;

use crate::assets::Front;
use crate::backend::Backend;
use crate::gate::Gate;
use crate::sse;

/// The port when `web.port` says none: fixed, so that the origin of the PWA and of its cookies
/// stays the same from one start to the next.
pub const DEFAULT_PORT: u16 = 7420;

/// `web` of the user's `tmrw.jsonc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSettings {
    port: u16,
    /// Host names besides `localhost` and `127.0.0.1`, such as the Tailscale name of the machine.
    allowed_hosts: Vec<String>,
}

impl WebSettings {
    pub fn new(port: u16, allowed_hosts: Vec<String>) -> Self {
        Self {
            port,
            allowed_hosts,
        }
    }
}

impl Default for WebSettings {
    fn default() -> Self {
        Self::new(DEFAULT_PORT, Vec::new())
    }
}

/// The server, bound to 127.0.0.1 and ready to serve.
pub struct WebServer {
    listener: TcpListener,
    router: Router,
}

impl WebServer {
    /// Binds 127.0.0.1 on the port of `settings`, and only it.
    pub async fn bind(settings: &WebSettings, backend: Arc<dyn Backend>) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, settings.port)).await?;
        let app = Arc::new(App {
            backend,
            front: Front::embedded(),
            gate: Gate::new(&settings.allowed_hosts),
        });
        Ok(Self {
            listener,
            router: router(app),
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Serves until `shutdown` resolves.
    pub async fn serve(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        axum::serve(self.listener, self.router)
            .with_graceful_shutdown(shutdown)
            .await
    }
}

struct App {
    backend: Arc<dyn Backend>,
    front: Front,
    gate: Gate,
}

fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/snapshot", get(snapshot))
        .route("/api/events", get(events))
        .route("/api/session", get(session))
        .route("/api/session/events", get(session_events))
        .route("/api/commands", post(command))
        .fallback(front)
        .layer(middleware::from_fn_with_state(Arc::clone(&app), guard))
        .with_state(app)
}

async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    if app.gate.admits(request.method(), request.headers()) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

#[derive(Deserialize)]
struct Since {
    since: Option<u64>,
}

#[derive(Deserialize)]
struct SessionQuery {
    id: String,
    since: Option<u64>,
}

/// Where a stream resumes: the last event the browser saw, else the `seq` the page asked for.
fn resume_from(headers: &HeaderMap, since: Option<u64>) -> Option<u64> {
    headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
        .or(since)
}

async fn snapshot(State(app): State<Arc<App>>) -> Response {
    Json(app.backend.snapshot()).into_response()
}

async fn events(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<Since>,
) -> Response {
    sse::stream(app.backend.follow(resume_from(&headers, query.since)))
}

async fn session(State(app): State<Arc<App>>, Query(query): Query<SessionQuery>) -> Response {
    match app.backend.session(&query.id) {
        Some(detail) => Json(detail).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn session_events(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<SessionQuery>,
) -> Response {
    match app
        .backend
        .follow_session(&query.id, resume_from(&headers, query.since))
    {
        Some(follow) => sse::stream(follow),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn command(State(app): State<Arc<App>>, Json(command): Json<Command>) -> Response {
    match app.backend.execute(command).await {
        Ok(Some(reply)) => Json(reply).into_response(),
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => (StatusCode::UNPROCESSABLE_ENTITY, rejected.to_string()).into_response(),
    }
}

async fn front(
    State(app): State<Arc<App>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if uri.path().starts_with("/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    app.front.respond(uri.path(), &headers)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use tmrw_web_types::{Change, Delta, DetailDelta, Reply, SessionDetail, Snapshot};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::broadcast;

    use super::*;
    use crate::backend::{Follow, Rejected};

    /// Holds the deltas after `kept_from` and feeds the live ones.
    struct Fake {
        seq: u64,
        kept_from: u64,
        log: Vec<Delta>,
        live: broadcast::Sender<Delta>,
        executed: Mutex<Vec<Command>>,
    }

    impl Fake {
        fn new() -> Arc<Self> {
            let delta = |seq| Delta {
                seq,
                change: Change::SessionRemove {
                    id: format!("s{seq}"),
                },
            };
            Arc::new(Self {
                seq: 3,
                kept_from: 1,
                log: vec![delta(2), delta(3)],
                live: broadcast::channel(16).0,
                executed: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl Backend for Fake {
        fn snapshot(&self) -> Snapshot {
            Snapshot {
                seq: self.seq,
                ..Snapshot::default()
            }
        }

        fn follow(&self, since: Option<u64>) -> Follow<Delta> {
            let since = since.unwrap_or(self.seq);
            if since < self.kept_from {
                return Follow::Lost;
            }
            Follow::From {
                missed: self
                    .log
                    .iter()
                    .filter(|delta| delta.seq > since)
                    .cloned()
                    .collect(),
                live: self.live.subscribe(),
            }
        }

        fn session(&self, _id: &str) -> Option<SessionDetail> {
            None
        }

        fn follow_session(&self, _id: &str, _since: Option<u64>) -> Option<Follow<DetailDelta>> {
            None
        }

        async fn execute(&self, command: Command) -> Result<Option<Reply>, Rejected> {
            self.executed.lock().unwrap().push(command);
            Ok(None)
        }
    }

    async fn serve(backend: Arc<Fake>) -> SocketAddr {
        let server = WebServer::bind(&WebSettings::new(0, Vec::new()), backend)
            .await
            .unwrap();
        let address = server.local_addr().unwrap();
        tokio::spawn(server.serve(std::future::pending()));
        address
    }

    /// Sends `request` and reads until `until` shows up in the answer, or the answer ends.
    async fn exchange(address: SocketAddr, request: &str, until: &str) -> String {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let read =
                tokio::time::timeout(std::time::Duration::from_secs(5), stream.read(&mut chunk))
                    .await
                    .unwrap()
                    .unwrap();
            answer.extend_from_slice(&chunk[..read]);
            if read == 0 || String::from_utf8_lossy(&answer).contains(until) {
                return String::from_utf8_lossy(&answer).into_owned();
            }
        }
    }

    #[tokio::test]
    async fn snapshot_is_served_to_a_local_host() {
        let address = serve(Fake::new()).await;
        let answer = exchange(
            address,
            "GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            "\"seq\":3",
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(!answer.to_ascii_lowercase().contains("access-control-"));
    }

    #[tokio::test]
    async fn a_foreign_host_is_refused() {
        let address = serve(Fake::new()).await;
        let answer = exchange(
            address,
            "GET /api/snapshot HTTP/1.1\r\nHost: rebound.example\r\nConnection: close\r\n\r\n",
            "\r\n\r\n",
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    }

    #[tokio::test]
    async fn events_resume_from_last_event_id() {
        let address = serve(Fake::new()).await;
        let answer = exchange(
            address,
            "GET /api/events?since=0 HTTP/1.1\r\nHost: localhost\r\nLast-Event-ID: 2\r\n\r\n",
            "id: 3\n",
        )
        .await;
        assert!(answer.contains(": open\n\n"), "{answer}");
        assert!(!answer.contains("id: 2\n"), "{answer}");
        assert!(answer.contains("id: 3\ndata: {\"seq\":3"), "{answer}");
    }

    #[tokio::test]
    async fn a_lost_seq_asks_for_a_snapshot() {
        let address = serve(Fake::new()).await;
        let answer = exchange(
            address,
            "GET /api/events?since=0 HTTP/1.1\r\nHost: localhost\r\n\r\n",
            "event: resync\n",
        )
        .await;
        assert!(answer.contains("event: resync\n"), "{answer}");
    }

    #[tokio::test]
    async fn a_command_needs_its_origin() {
        let fake = Fake::new();
        let address = serve(Arc::clone(&fake)).await;
        let body = r#"{"cmd":"set_auto_switch","enabled":true}"#;
        let request = |origin: &str| {
            format!(
                "POST /api/commands HTTP/1.1\r\nHost: localhost:7420\r\n{origin}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        let refused = exchange(
            address,
            &request("Origin: https://evil.example\r\n"),
            "\r\n\r\n",
        )
        .await;
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
        let done = exchange(
            address,
            &request("Origin: http://localhost:7420\r\n"),
            "\r\n\r\n",
        )
        .await;
        assert!(done.starts_with("HTTP/1.1 204"), "{done}");
        assert_eq!(fake.executed.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unknown_paths_get_the_shell() {
        let address = serve(Fake::new()).await;
        let answer = exchange(
            address,
            "GET /sessions/s1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "</html>",
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.contains("text/html"), "{answer}");
    }
}

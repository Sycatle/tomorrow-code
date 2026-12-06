//! The routes, behind the gate: the snapshots and deltas of the pages, the commands, and the front
//! for everything else.

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Deserialize;
use tmrw_web_types::{Command, DeviceKind, SessionState, Worktree};
use tokio::net::TcpListener;

use crate::access;
use crate::api;
use crate::assets::Front;
use crate::backend::Backend;
use crate::devices::{COOKIE, Devices, Identity};
use crate::gate::{Gate, Tailnet};
use crate::push::{PushKind, PushNotice, Pusher};
use crate::sse;
use crate::terminal::{self, Binding, PROGRAMS, ProjectQuery, TerminalQuery};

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
    push: Option<Arc<Pusher>>,
}

impl WebServer {
    /// Binds 127.0.0.1 on the port of `settings`, and only it.
    pub async fn bind(
        settings: &WebSettings,
        backend: Arc<dyn Backend>,
        devices: Devices,
    ) -> io::Result<Self> {
        let listener = match inherited()? {
            Some(listener) => listener,
            None => TcpListener::bind((Ipv4Addr::LOCALHOST, settings.port)).await?,
        };
        let devices = Arc::new(devices);
        let push = match Pusher::new(Arc::clone(&devices)) {
            Ok(push) => Some(Arc::new(push)),
            Err(error) => {
                tracing::warn!(%error, "no Web Push: the VAPID keys cannot be kept");
                None
            }
        };
        if let Some(push) = &push {
            tokio::spawn(crate::push::follow(Arc::clone(&backend), Arc::clone(push)));
        }
        let app = Arc::new(App {
            backend,
            front: Front::embedded(),
            gate: Gate::new(
                &settings.allowed_hosts,
                Tailnet::read(|| Box::pin(access::dns_name())).await,
            ),
            port: listener.local_addr()?.port(),
            devices,
            push,
            shell_notes: crate::api::ShellNotes::default(),
        });
        Ok(Self {
            listener,
            push: app.push.clone(),
            router: router(app),
        })
    }

    /// What sends Web Push notices to the paired devices; `None` without VAPID keys.
    pub fn pusher(&self) -> Option<Arc<Pusher>> {
        self.push.clone()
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

/// The port systemd listened on for the daemon (`tmrw.socket`, `LISTEN_FDS`): the connection
/// that started the daemon waits in its queue. `None` when the daemon was not socket-activated.
fn inherited() -> io::Result<Option<TcpListener>> {
    let Some(listener) = listenfd::ListenFd::from_env().take_tcp_listener(0)? else {
        return Ok(None);
    };
    // systemd hands the socket over without close-on-exec: the copy has it, so the workers the
    // daemon starts do not hold the port.
    let listener = listener.try_clone()?;
    listener.set_nonblocking(true)?;
    TcpListener::from_std(listener).map(Some)
}

pub(crate) struct App {
    pub(crate) backend: Arc<dyn Backend>,
    front: Front,
    gate: Gate,
    pub(crate) devices: Arc<Devices>,
    /// `None` when the VAPID keys cannot be kept.
    push: Option<Arc<Pusher>>,
    port: u16,
    /// The commands run through the shell route, told to the model with the next prompt.
    pub(crate) shell_notes: crate::api::ShellNotes,
}

fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/snapshot", get(snapshot))
        .route("/api/events", get(events))
        .route("/api/session", get(session))
        .route("/api/session/events", get(session_events))
        .route("/api/commands", post(command))
        .route("/api/terminal", get(terminal))
        .route("/api/terminals", get(terminals))
        .route("/api/terminals/session", post(terminal_session))
        .route("/api/pair", post(pair))
        .route("/api/pairing", get(pairing))
        .route("/api/devices", get(devices))
        .route("/api/push", get(push_key))
        .route("/api/push/subscribe", post(push_subscribe))
        .route("/api/push/unsubscribe", post(push_unsubscribe))
        .route("/api/push/test", post(push_test))
        .route("/api/system", get(system))
        .route("/api/settings", get(settings))
        .route("/api/extensions", get(extensions))
        .route("/api/starters", get(starters))
        .route("/api/route", get(route))
        .route("/api/tickets", get(tickets))
        .route("/api/history", get(history))
        .route("/api/prs", get(pull_requests))
        .route("/api/delivery", get(delivery))
        .route("/api/attachment", get(attachment))
        .route("/api/discover", get(discover))
        .route("/api/projects", get(registry))
        .route("/api/bilan", get(bilan))
        .route("/api/objective", get(objective))
        .route("/api/capacity", get(capacity))
        .route(
            "/api/upload",
            post(upload).layer(DefaultBodyLimit::max(crate::UPLOAD_MAX)),
        )
        .route("/api/tree", get(code_tree))
        .route("/api/file", get(code_file))
        .route("/api/preview", get(code_preview))
        .route("/api/files", get(code_files))
        .route("/api/search", get(code_search))
        .route("/api/git", get(code_git))
        .route("/api/commit", get(code_commit))
        .route("/api/capture", get(code_capture))
        .route("/api/access", get(access))
        .route("/api/welcome", get(welcome))
        .route("/share/{token}", get(share))
        .route("/api/artifacts", get(artifacts))
        .route("/a/{id}", get(artifact))
        .route("/hooks/{id}", post(hook))
        .nest("/api/v1", api::routes())
        .fallback(front)
        .layer(middleware::from_fn_with_state(Arc::clone(&app), guard))
        .with_state(app)
}

async fn guard(State(app): State<Arc<App>>, mut request: Request, next: Next) -> Response {
    // A script holds a bearer token and sends no Origin: nothing a page could forge.
    // A webhook carries the token of its trigger and sends no Origin either.
    let scripted = request.uri().path().starts_with("/hooks/")
        || request.uri().path().starts_with("/api/v1/") && bearer(request.headers()).is_some();
    let method = if scripted {
        &Method::GET
    } else {
        request.method()
    };
    if !app
        .gate
        .admits(method, request.uri().path(), request.headers())
        .await
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    // The front and the exchange of a code are open: the page that pairs must load first.
    let path = request.uri().path();
    if !(path.starts_with("/api/") || path.starts_with("/a/")) || path == "/api/pair" {
        return next.run(request).await;
    }
    match token(request.headers())
        .or_else(|| bearer(request.headers()))
        .and_then(|token| app.devices.identify(&token))
    {
        Some(identity) => {
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

#[derive(serde::Deserialize)]
struct HookQuery {
    root: String,
}

/// A POST for a webhook trigger of the project `root`; the token of the trigger is the bearer, the
/// body (if any) is the payload the routine receives.
async fn hook(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Query(query): Query<HookQuery>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let payload = Some(body.as_str()).filter(|body| !body.trim().is_empty());
    match app.backend.fire_trigger(&query.root, &id, &token, payload) {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(rejected) => (StatusCode::FORBIDDEN, rejected.to_string()).into_response(),
    }
}

/// The device token in the `Cookie` header.
fn token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value.to_owned())
}

/// The token of `Authorization: Bearer`.
fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(|token| token.trim().to_owned())
}

#[derive(Deserialize)]
struct PairRequest {
    code: String,
    name: Option<String>,
    kind: Option<DeviceKind>,
}

/// Exchanges a pairing code for the cookie of a device. `Secure` unless the host is local.
async fn pair(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(request): Json<PairRequest>,
) -> Response {
    let kind = request.kind.unwrap_or(DeviceKind::Laptop);
    let name = request.name.unwrap_or_default();
    let Some(token) = app.devices.redeem(&request.code, &name, kind) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let local = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| host.starts_with("localhost") || host.starts_with("127.0.0.1"));
    let secure = if local { "" } else { "; Secure" };
    let cookie =
        format!("{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=315360000{secure}");
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

/// A fresh code, with its QR code, for the phone.
async fn pairing(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("localhost");
    let scheme = if host.starts_with("localhost") || host.starts_with("127.0.0.1") {
        "http"
    } else {
        "https"
    };
    match app.devices.mint(&format!("{scheme}://{host}/pair")) {
        Ok(pairing) => Json(pairing).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

/// How a phone reaches this machine, read from the `tailscale` CLI each time.
async fn access(State(app): State<Arc<App>>) -> Response {
    Json(access::detect(app.port).await).into_response()
}

/// What the welcome page shows: the account and habits found on the machine.
async fn welcome(State(app): State<Arc<App>>) -> Response {
    match app.backend.workspace() {
        Some(workspace) => Json(workspace.welcome()).into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

/// The published pages, the newest first, for the list of the cockpit.
async fn artifacts(State(app): State<Arc<App>>) -> Response {
    let Some(shelf) = app.backend.artifacts() else {
        return Json(Vec::<ArtifactRow>::new()).into_response();
    };
    match shelf.pages() {
        Ok(pages) => Json(
            pages
                .into_iter()
                .map(|page| ArtifactRow {
                    link: shelf.link(&page.id),
                    id: page.id,
                    version: page.version,
                    title: page.title,
                    kind: page.kind,
                    at_ms: page.at_ms,
                })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
    }
}

#[derive(serde::Serialize)]
struct ArtifactRow {
    id: String,
    link: String,
    version: u64,
    title: String,
    kind: String,
    at_ms: i64,
}

#[derive(Deserialize)]
struct ArtifactQuery {
    version: Option<u64>,
}

/// A page, as bytes the browser shows and never as anything the server runs. The CSP sandboxes
/// it: no other origin, no form, no frame, and its scripts run in an opaque origin.
async fn artifact(
    State(app): State<Arc<App>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Query(query): Query<ArtifactQuery>,
) -> Response {
    let Some(page) = app
        .backend
        .artifacts()
        .and_then(|shelf| shelf.page(&id, query.version).ok().flatten())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = if page.kind == "md" {
        format!(
            "<!doctype html><meta charset=utf-8><title>{title}</title>\
             <body style=\"max-width:46rem;margin:2rem auto;padding:0 1rem\">\
             <pre style=\"white-space:pre-wrap;font:inherit\">{text}</pre>",
            title = escape(&page.title),
            text = escape(&page.body)
        )
    } else {
        page.body
    };
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (
                header::CONTENT_SECURITY_POLICY,
                "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; \
                 style-src 'unsafe-inline'; img-src data:; font-src data:; connect-src 'none'; \
                 form-action 'none'; frame-ancestors 'self'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        body,
    )
        .into_response()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[derive(Deserialize)]
struct CodeQuery {
    /// The project; the backend's first one when the page gives none.
    p: Option<String>,
    #[serde(default)]
    dir: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    q: String,
}

/// Runs `read` on the project of the Code page, off the runtime: it reads the disk and runs git.
async fn on_code<T: serde::Serialize + Send + 'static>(
    app: &App,
    project: Option<&str>,
    read: impl FnOnce(crate::Code, String) -> Result<T, String> + Send + 'static,
) -> Response {
    let Some((id, root)) = app.backend.code_root(project) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::task::spawn_blocking(move || read(crate::Code::new(root), id)).await {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => (StatusCode::NOT_FOUND, error).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default)]
    q: String,
    state: Option<String>,
    repo: Option<String>,
}

/// The history of the sessions by day.
async fn history(State(app): State<Arc<App>>, Query(query): Query<HistoryQuery>) -> Response {
    let state = query
        .state
        .filter(|state| !state.is_empty())
        .and_then(|state| serde_json::from_value(serde_json::Value::String(state)).ok());
    let repo = query.repo.filter(|repo| !repo.is_empty());
    let backend = Arc::clone(&app.backend);
    let read = move || backend.history(&query.q, state, repo.as_deref());
    match tokio::task::spawn_blocking(read).await {
        Ok(Some(history)) => Json(history).into_response(),
        Ok(None) => StatusCode::NOT_IMPLEMENTED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The Capacity page.
async fn capacity(State(app): State<Arc<App>>) -> Response {
    let backend = Arc::clone(&app.backend);
    match tokio::task::spawn_blocking(move || backend.capacity()).await {
        Ok(Some(report)) => Json(report).into_response(),
        Ok(None) => StatusCode::NOT_IMPLEMENTED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct BilanQuery {
    period: Option<tmrw_web_types::BilanPeriod>,
}

/// The review of a period, the week when none is given.
async fn bilan(State(app): State<Arc<App>>, Query(query): Query<BilanQuery>) -> Response {
    let period = query.period.unwrap_or(tmrw_web_types::BilanPeriod::Week);
    let backend = Arc::clone(&app.backend);
    match tokio::task::spawn_blocking(move || backend.bilan(period)).await {
        Ok(Some(bilan)) => Json(bilan).into_response(),
        Ok(None) => StatusCode::NOT_IMPLEMENTED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct HostQuery {
    #[serde(default)]
    host: String,
    /// The group whose GitHub org the repositories come from.
    #[serde(default)]
    group: Option<String>,
}

/// The folders and repositories the New project dialog offers.
async fn discover(State(app): State<Arc<App>>, Query(query): Query<HostQuery>) -> Response {
    match app
        .backend
        .discover(&query.host, query.group.as_deref())
        .await
    {
        Some(found) => Json(found).into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

/// The projects, their groups and the proposals.
async fn registry(State(app): State<Arc<App>>) -> Response {
    match app.backend.registry() {
        Some(registry) => Json(registry).into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

/// The open pull requests of every project.
async fn pull_requests(State(app): State<Arc<App>>) -> Response {
    match app.backend.pull_requests().await {
        Some(prs) => Json(prs).into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

#[derive(Deserialize)]
struct ObjectiveQuery {
    #[serde(default)]
    id: String,
}

/// The page of an objective.
async fn objective(State(app): State<Arc<App>>, Query(query): Query<ObjectiveQuery>) -> Response {
    let backend = Arc::clone(&app.backend);
    match tokio::task::spawn_blocking(move || backend.objective(&query.id)).await {
        Ok(Some(Some(detail))) => Json(detail).into_response(),
        Ok(Some(None)) => StatusCode::NOT_FOUND.into_response(),
        Ok(None) => StatusCode::NOT_IMPLEMENTED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Deserialize)]
struct AttachmentQuery {
    id: String,
}

/// The file a notice of the inbox names, downloaded.
async fn attachment(State(app): State<Arc<App>>, Query(query): Query<AttachmentQuery>) -> Response {
    match app.backend.attachment(&query.id).await {
        Some(Some((name, bytes))) => {
            let name = name.replace(['"', '\\', '\r', '\n'], "_");
            (
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{name}\""),
                    ),
                ],
                bytes,
            )
                .into_response()
        }
        Some(None) => StatusCode::NOT_FOUND.into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

#[derive(Deserialize)]
struct DeliveryQuery {
    pr: u32,
}

/// The page of the delivery of a pull request.
async fn delivery(State(app): State<Arc<App>>, Query(query): Query<DeliveryQuery>) -> Response {
    match app.backend.delivery(query.pr).await {
        Some(Some(delivery)) => Json(delivery).into_response(),
        Some(None) => StatusCode::NOT_FOUND.into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

/// The tickets of every project.
async fn tickets(State(app): State<Arc<App>>) -> Response {
    let backend = Arc::clone(&app.backend);
    match tokio::task::spawn_blocking(move || backend.tickets()).await {
        Ok(Some(tickets)) => Json(tickets).into_response(),
        Ok(None) => StatusCode::NOT_IMPLEMENTED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The suggested starts of the New page, of the project `p` when given.
async fn starters(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64);
    let project = query.p.filter(|p| !p.is_empty());
    let sessions = app.backend.snapshot().sessions;
    Json(crate::starters::starters(
        &sessions,
        project.as_deref(),
        now,
    ))
    .into_response()
}

/// Where a new session of the project `p` would start, before it starts.
async fn route(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    let project = query.p.unwrap_or_default();
    match app.backend.route(&project).await {
        Some(route) => Json(route).into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    name: String,
}

/// A file attached to a new session: kept, and its id returned for the start to name.
async fn upload(
    State(app): State<Arc<App>>,
    Query(query): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> Response {
    let Some(uploads) = app.backend.uploads() else {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    };
    match tokio::task::spawn_blocking(move || uploads.keep(&query.name, &body)).await {
        Ok(Ok(id)) => Json(serde_json::json!({ "id": id })).into_response(),
        Ok(Err(error)) => (StatusCode::INTERNAL_SERVER_ERROR, error).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The extensions of a project's sessions (`p`), or only the user's without one.
async fn extensions(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    let project = query.p.filter(|p| !p.is_empty());
    let backend = Arc::clone(&app.backend);
    match tokio::task::spawn_blocking(move || backend.extensions(project.as_deref())).await {
        Ok(Some(extensions)) => Json(extensions).into_response(),
        Ok(None) => StatusCode::NOT_IMPLEMENTED.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn code_tree(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    on_code(&app, query.p.as_deref(), move |code, _| {
        code.tree(&query.dir)
    })
    .await
}

async fn code_file(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    on_code(&app, query.p.as_deref(), move |code, _| {
        code.file(&query.path)
    })
    .await
}

async fn code_preview(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    on_code(&app, query.p.as_deref(), move |code, _| {
        code.preview(&query.path)
    })
    .await
}

async fn code_files(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    on_code(&app, query.p.as_deref(), |code, _| Ok(code.files())).await
}

async fn code_search(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    on_code(&app, query.p.as_deref(), move |code, _| {
        Ok(code.search(&query.q))
    })
    .await
}

/// The diff of a commit that proves work done (`q` is its sha).
async fn code_commit(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    on_code(&app, query.p.as_deref(), move |code, _| {
        code.show_commit(&query.q)
    })
    .await
}

/// The image of a capture that proves work done, when it lies in the project.
async fn code_capture(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    let Some((_, root)) = app.backend.code_root(query.p.as_deref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let read = tokio::task::spawn_blocking(move || crate::Code::new(root).capture(&query.path));
    match read.await {
        Ok(Ok((kind, bytes))) => ([(header::CONTENT_TYPE, kind)], bytes).into_response(),
        Ok(Err(error)) => (StatusCode::NOT_FOUND, error).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The git state of the project, with the sessions that work on it (four at most).
async fn code_git(State(app): State<Arc<App>>, Query(query): Query<CodeQuery>) -> Response {
    let sessions = app.backend.snapshot().sessions;
    on_code(&app, query.p.as_deref(), move |code, id| {
        let worktrees = sessions
            .into_iter()
            .filter(|session| session.project == id && session.state != SessionState::Queued)
            .take(4)
            .map(|session| Worktree {
                session: session.id,
                branch: session.branch,
                title: session.title,
                state: session.state,
            })
            .collect();
        Ok(code.git_state(worktrees))
    })
    .await
}

#[derive(Deserialize)]
struct ScopeQuery {
    scope: Option<String>,
}

/// The Settings page at a scope, `global` when none is given.
async fn settings(State(app): State<Arc<App>>, Query(query): Query<ScopeQuery>) -> Response {
    let scope = query.scope.unwrap_or_else(|| "global".to_owned());
    match app.backend.settings(&scope) {
        Some(Ok(doc)) => Json(doc).into_response(),
        Some(Err(rejected)) => (StatusCode::NOT_FOUND, rejected.to_string()).into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

/// The System page: the backend's host, the sandbox and the journal, with the paired devices.
async fn system(State(app): State<Arc<App>>, Extension(me): Extension<Identity>) -> Response {
    match app.backend.system().await {
        Some(mut report) => {
            report.devices = app.devices.list(&me);
            Json(report).into_response()
        }
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

async fn devices(State(app): State<Arc<App>>, Extension(me): Extension<Identity>) -> Response {
    Json(app.devices.list(&me)).into_response()
}

/// The public VAPID key, which the browser subscribes with.
async fn push_key(State(app): State<Arc<App>>) -> Response {
    match &app.push {
        Some(push) => Json(serde_json::json!({"key": push.public_key()})).into_response(),
        None => StatusCode::NOT_IMPLEMENTED.into_response(),
    }
}

/// The subscription of the device that asks (`PushSubscription.toJSON()`), in place of its last.
async fn push_subscribe(
    State(app): State<Arc<App>>,
    Extension(me): Extension<Identity>,
    Json(subscription): Json<serde_json::Value>,
) -> Response {
    let endpoint = subscription["endpoint"].as_str().unwrap_or_default();
    let keyed = ["p256dh", "auth"]
        .iter()
        .all(|key| subscription["keys"][key].is_string());
    if !endpoint.starts_with("https://") || !keyed {
        return (StatusCode::UNPROCESSABLE_ENTITY, "not a push subscription").into_response();
    }
    let subscription = serde_json::json!({
        "endpoint": endpoint,
        "keys": {"p256dh": subscription["keys"]["p256dh"], "auth": subscription["keys"]["auth"]},
    });
    match app.devices.subscribe(&me, subscription) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

async fn push_unsubscribe(
    State(app): State<Arc<App>>,
    Extension(me): Extension<Identity>,
) -> Response {
    app.devices.unsubscribe(&me.0);
    StatusCode::NO_CONTENT.into_response()
}

/// A test notice to the device that asks.
async fn push_test(State(app): State<Arc<App>>, Extension(me): Extension<Identity>) -> Response {
    let Some(push) = &app.push else {
        return StatusCode::NOT_IMPLEMENTED.into_response();
    };
    let notice = PushNotice::new(PushKind::Test, "tmrw");
    if push.notify_device(&me.0, &notice).await {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (StatusCode::BAD_GATEWAY, "the push service did not take it").into_response()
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
pub(crate) fn resume_from(headers: &HeaderMap, since: Option<u64>) -> Option<u64> {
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
    Extension(me): Extension<Identity>,
    headers: HeaderMap,
    Query(query): Query<Since>,
) -> Response {
    sse::stream(
        app.backend.follow(resume_from(&headers, query.since)),
        app.devices.revoked(&me),
    )
}

async fn session(State(app): State<Arc<App>>, Query(query): Query<SessionQuery>) -> Response {
    match app.backend.session(&query.id) {
        Some(detail) => Json(detail).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn session_events(
    State(app): State<Arc<App>>,
    Extension(me): Extension<Identity>,
    headers: HeaderMap,
    Query(query): Query<SessionQuery>,
) -> Response {
    match app
        .backend
        .follow_session(&query.id, resume_from(&headers, query.since))
    {
        Some(follow) => sse::stream(follow, app.devices.revoked(&me)),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn command(
    State(app): State<Arc<App>>,
    Extension(me): Extension<Identity>,
    Json(command): Json<Command>,
) -> Response {
    if let Command::RevokeDevice { name } = &command {
        return match app.devices.revoke(name, &me) {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(why) => (StatusCode::UNPROCESSABLE_ENTITY, why).into_response(),
        };
    }
    match app.backend.execute(command).await {
        Ok(Some(reply)) => Json(reply).into_response(),
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => (StatusCode::UNPROCESSABLE_ENTITY, rejected.to_string()).into_response(),
    }
}

/// The page of a shared session: the token of the link is the only key, read only.
async fn share(State(app): State<Arc<App>>, Path(token): Path<String>) -> Response {
    match app.backend.shared_page(&token) {
        Some(page) => (
            [
                (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                (header::CACHE_CONTROL, "no-store"),
                (header::REFERRER_POLICY, "no-referrer"),
            ],
            page,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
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

async fn terminal(
    State(app): State<Arc<App>>,
    Query(query): Query<TerminalQuery>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(terminals) = app.backend.terminals() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !PROGRAMS.contains(&query.program.as_str()) {
        return (StatusCode::UNPROCESSABLE_ENTITY, "unknown program").into_response();
    }
    match terminals.open(&query.id, &query.program, &query.p).await {
        Ok(terminal) => upgrade.on_upgrade(move |socket| terminal::bridge(socket, terminal)),
        Err(rejected) => (StatusCode::UNPROCESSABLE_ENTITY, rejected.to_string()).into_response(),
    }
}

async fn terminals(State(app): State<Arc<App>>, Query(query): Query<ProjectQuery>) -> Response {
    match app.backend.terminals() {
        Some(terminals) => Json(terminals.list(&query.p)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn terminal_session(State(app): State<Arc<App>>, Json(binding): Json<Binding>) -> Response {
    let Some(terminals) = app.backend.terminals() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match terminals.bind(&binding.id, binding.session) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => (StatusCode::UNPROCESSABLE_ENTITY, rejected.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use tmrw_web_types::{Change, Delta, DetailDelta, DeviceKind, Reply, SessionDetail, Snapshot};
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
        /// The folder of the one session `live`, when the test has one.
        worktree: Option<String>,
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
                worktree: None,
            })
        }

        /// With the session `live` working in `worktree`.
        fn with_session(worktree: &std::path::Path) -> Arc<Self> {
            let mut fake = Arc::into_inner(Self::new()).unwrap();
            fake.worktree = Some(worktree.display().to_string());
            Arc::new(fake)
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

        fn session(&self, id: &str) -> Option<SessionDetail> {
            let worktree = self.worktree.clone().filter(|_| id == "live")?;
            let identity = crate::projection::SessionIdentity {
                id: tmrw_core::SessionId(id.into()),
                title: String::new(),
                project: worktree.clone(),
                account: String::new(),
                model: String::new(),
                host: String::new(),
                worktree,
                journal: String::new(),
                permission: tmrw_web_types::PermissionMode::Ask,
                started_at: 0,
                classifier: None,
                version: String::new(),
            };
            Some(crate::projection::SessionProjection::new(identity).detail())
        }

        fn follow_session(&self, _id: &str, _since: Option<u64>) -> Option<Follow<DetailDelta>> {
            None
        }

        async fn execute(&self, command: Command) -> Result<Option<Reply>, Rejected> {
            self.executed.lock().unwrap().push(command);
            Ok(None)
        }
    }

    const PAIRED: &str = "Cookie: tmrw_device=";

    /// A server with one paired device: its token, a code still unspent, and the store.
    struct Served {
        address: SocketAddr,
        token: String,
        code: String,
        /// The bearer token of a script.
        script: String,
        _dir: tempfile::TempDir,
    }

    impl Served {
        fn cookie(&self) -> String {
            format!("{PAIRED}{}\r\n", self.token)
        }
    }

    async fn serve(backend: Arc<Fake>) -> Served {
        let dir = tempfile::tempdir().unwrap();
        let devices = Devices::new(dir.path());
        let first = devices.mint("http://localhost/pair").unwrap().code;
        let token = devices.redeem(&first, "Test", DeviceKind::Laptop).unwrap();
        let code = devices.mint("http://localhost/pair").unwrap().code;
        let script = devices.issue("ci").unwrap();
        let server = WebServer::bind(&WebSettings::new(0, Vec::new()), backend, devices)
            .await
            .unwrap();
        let address = server.local_addr().unwrap();
        tokio::spawn(server.serve(std::future::pending()));
        Served {
            address,
            token,
            code,
            script,
            _dir: dir,
        }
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
    async fn snapshot_is_served_to_a_paired_local_host() {
        let served = serve(Fake::new()).await;
        let request = format!(
            "GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\n{}Connection: close\r\n\r\n",
            served.cookie()
        );
        let answer = exchange(served.address, &request, "\"seq\":3").await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(!answer.to_ascii_lowercase().contains("access-control-"));
    }

    #[tokio::test]
    async fn an_unpaired_request_gets_401() {
        let served = serve(Fake::new()).await;
        let answer = exchange(
            served.address,
            "GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: tmrw_device=nope\r\nConnection: close\r\n\r\n",
            "\r\n\r\n",
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    }

    #[tokio::test]
    async fn a_foreign_host_is_refused() {
        let served = serve(Fake::new()).await;
        let request = format!(
            "GET /api/snapshot HTTP/1.1\r\nHost: rebound.example\r\n{}Connection: close\r\n\r\n",
            served.cookie()
        );
        let answer = exchange(served.address, &request, "\r\n\r\n").await;
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    }

    #[tokio::test]
    async fn events_resume_from_last_event_id() {
        let served = serve(Fake::new()).await;
        let request = format!(
            "GET /api/events?since=0 HTTP/1.1\r\nHost: localhost\r\n{}Last-Event-ID: 2\r\n\r\n",
            served.cookie()
        );
        let answer = exchange(served.address, &request, "id: 3\n").await;
        assert!(answer.contains(": open\n\n"), "{answer}");
        assert!(!answer.contains("id: 2\n"), "{answer}");
        assert!(answer.contains("id: 3\ndata: {\"seq\":3"), "{answer}");
    }

    #[tokio::test]
    async fn a_lost_seq_asks_for_a_snapshot() {
        let served = serve(Fake::new()).await;
        let request = format!(
            "GET /api/events?since=0 HTTP/1.1\r\nHost: localhost\r\n{}\r\n",
            served.cookie()
        );
        let answer = exchange(served.address, &request, "event: resync\n").await;
        assert!(answer.contains("event: resync\n"), "{answer}");
    }

    fn post(path: &str, host: &str, origin: &str, cookie: &str, body: &str) -> String {
        format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\n{origin}{cookie}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn a_command_needs_its_origin() {
        let fake = Fake::new();
        let served = serve(Arc::clone(&fake)).await;
        let body = r#"{"cmd":"set_auto_switch","enabled":true}"#;
        let request = |origin: &str| {
            post(
                "/api/commands",
                "localhost:7420",
                origin,
                &served.cookie(),
                body,
            )
        };
        let refused = exchange(
            served.address,
            &request("Origin: https://evil.example\r\n"),
            "\r\n\r\n",
        )
        .await;
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
        let done = exchange(
            served.address,
            &request("Origin: http://localhost:7420\r\n"),
            "\r\n\r\n",
        )
        .await;
        assert!(done.starts_with("HTTP/1.1 204"), "{done}");
        assert_eq!(fake.executed.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_code_is_exchanged_once_for_a_cookie() {
        let served = serve(Fake::new()).await;
        let body = format!(
            r#"{{"code":"{}","name":"Phone","kind":"phone"}}"#,
            served.code
        );
        let request = post(
            "/api/pair",
            "localhost:7420",
            "Origin: http://localhost:7420\r\n",
            "",
            &body,
        );
        let done = exchange(served.address, &request, "\r\n\r\n").await;
        assert!(done.starts_with("HTTP/1.1 204"), "{done}");
        let lower = done.to_ascii_lowercase();
        assert!(lower.contains("set-cookie: tmrw_device="), "{done}");
        assert!(
            lower.contains("httponly") && lower.contains("samesite=strict"),
            "{done}"
        );
        assert!(!lower.contains("secure"), "{done}");
        let replay = exchange(served.address, &request, "\r\n\r\n").await;
        assert!(replay.starts_with("HTTP/1.1 401"), "{replay}");
    }

    #[tokio::test]
    async fn a_code_from_a_foreign_origin_or_host_is_refused() {
        let served = serve(Fake::new()).await;
        let body = format!(r#"{{"code":"{}"}}"#, served.code);
        let origin = post(
            "/api/pair",
            "localhost:7420",
            "Origin: https://evil.example\r\n",
            "",
            &body,
        );
        let refused = exchange(served.address, &origin, "\r\n\r\n").await;
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
        let host = post(
            "/api/pair",
            "rebound.example",
            "Origin: http://rebound.example\r\n",
            "",
            &body,
        );
        let refused = exchange(served.address, &host, "\r\n\r\n").await;
        assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");
    }

    #[tokio::test]
    async fn revoking_a_device_cuts_its_open_stream() {
        let served = serve(Fake::new()).await;
        let body = format!(r#"{{"code":"{}","name":"Phone"}}"#, served.code);
        let paired = exchange(
            served.address,
            &post(
                "/api/pair",
                "localhost",
                "Origin: http://localhost\r\n",
                "",
                &body,
            ),
            "\r\n\r\n",
        )
        .await;
        let phone = paired
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("set-cookie: ")
                    .map(|_| line)
            })
            .and_then(|line| line.split(['=', ';']).nth(1))
            .unwrap()
            .to_owned();
        let mut stream = TcpStream::connect(served.address).await.unwrap();
        stream
            .write_all(
                format!("GET /api/events HTTP/1.1\r\nHost: localhost\r\n{PAIRED}{phone}\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut chunk = [0; 512];
        let _ = stream.read(&mut chunk).await.unwrap();
        let revoke = post(
            "/api/commands",
            "localhost",
            "Origin: http://localhost\r\n",
            &served.cookie(),
            r#"{"cmd":"revoke_device","name":"Phone"}"#,
        );
        let done = exchange(served.address, &revoke, "\r\n\r\n").await;
        assert!(done.starts_with("HTTP/1.1 204"), "{done}");
        // The stream ends: the body is chunked, so it closes with the last chunk (the connection
        // itself may be kept alive for another request).
        let ended = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut seen = Vec::new();
            loop {
                let read = stream.read(&mut chunk).await.unwrap();
                seen.extend_from_slice(&chunk[..read]);
                if read == 0 || seen.windows(5).any(|window| window == b"0\r\n\r\n") {
                    break;
                }
            }
        })
        .await;
        assert!(ended.is_ok(), "the stream is still open");
    }

    #[tokio::test]
    async fn the_current_device_is_not_revoked() {
        let served = serve(Fake::new()).await;
        let revoke = post(
            "/api/commands",
            "localhost",
            "Origin: http://localhost\r\n",
            &served.cookie(),
            r#"{"cmd":"revoke_device","name":"Test"}"#,
        );
        let answer = exchange(served.address, &revoke, "\r\n\r\n").await;
        assert!(answer.starts_with("HTTP/1.1 422"), "{answer}");
    }

    #[tokio::test]
    async fn unknown_paths_get_the_shell() {
        let served = serve(Fake::new()).await;
        let answer = exchange(
            served.address,
            "GET /sessions/s1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            "</html>",
        )
        .await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.contains("text/html"), "{answer}");
    }

    #[tokio::test]
    async fn a_script_runs_a_shell_command_and_the_model_hears_of_it_with_the_next_prompt() {
        let folder = tempfile::tempdir().unwrap();
        let fake = Fake::with_session(folder.path());
        let served = serve(Arc::clone(&fake)).await;
        let bearer = format!("Authorization: Bearer {}\r\n", served.script);
        let shell = post(
            "/api/v1/sessions/live/shell",
            "localhost",
            "",
            &bearer,
            r#"{"command":"echo hi"}"#,
        );
        let answer = exchange(served.address, &shell, "}").await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.contains(r#""stdout":"hi\n""#), "{answer}");
        let prompt = post(
            "/api/v1/sessions/live/prompt_async",
            "localhost",
            "",
            &bearer,
            r#"{"text":"go on"}"#,
        );
        let answer = exchange(served.address, &prompt, "\r\n\r\n").await;
        assert!(answer.starts_with("HTTP/1.1 202"), "{answer}");
        let sent = fake.executed.lock().unwrap().pop();
        let Some(Command::Session {
            command: tmrw_core::Command::Prompt { text, .. },
            ..
        }) = sent
        else {
            panic!("no prompt sent: {sent:?}");
        };
        assert_eq!(
            text,
            "[tmrw] The user ran `echo hi` in the shell: it succeeded. Its output:\nhi\n\ngo on"
        );
        let unknown = post(
            "/api/v1/sessions/gone/shell",
            "localhost",
            "",
            &bearer,
            r#"{"command":"true"}"#,
        );
        let answer = exchange(served.address, &unknown, "\r\n\r\n").await;
        assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");
        let forged = post(
            "/api/v1/sessions/live/shell",
            "localhost",
            "",
            "Authorization: Bearer nope\r\n",
            r#"{"command":"true"}"#,
        );
        let answer = exchange(served.address, &forged, "\r\n\r\n").await;
        assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    }
}

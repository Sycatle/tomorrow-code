//! The HTTP API v1 under `/api/v1`, for scripts: sessions, the turn and the streams of events. Each
//! action is a command of the daemon (the core's `Command` for a session); the streams carry the
//! web's deltas as they are. A script holds the token of `tmrw web pair --token` as a bearer.

use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tmrw_provider::Effort;
use tmrw_web_types::{
    Autonomy, Command, DecisionKind, DetailChange, NewSession, PermissionMode, Reply, SessionState,
    SettingValue, StartWhen, Turn,
};
use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityRequirement, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::backend::Follow;
use crate::devices::Identity;
use crate::server::{App, resume_from};
use crate::sse;

/// The turns a page of messages holds when the client asks for none, and the most it may ask.
const PAGE: usize = 50;
const PAGE_MAX: usize = 200;

/// Adds the bearer token of `tmrw web pair --token` to the schema.
struct Bearer;

impl Modify for Bearer {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi
            .components
            .get_or_insert_default()
            .add_security_scheme(
                "token",
                SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer)),
            );
        openapi.security = Some(vec![SecurityRequirement::new(
            "token",
            Vec::<String>::new(),
        )]);
    }
}

#[derive(OpenApi)]
#[openapi(
    info(title = "tmrw HTTP API", version = "1"),
    paths(health, events, list, inbox, create, read, remove, messages, prompt, prompt_async, abort, session_events, permissions, reply, reject, fork, revert, unrevert, diff, todo, children, summarize, slash, shell, model, effort, mode, config, set_config, reset_config, providers, models, accounts, agents, commands, skills, mcp, mcp_connect, mcp_disconnect, find_text, find_files, file, vcs, vcs_diff),
    modifiers(&Bearer)
)]
struct ApiDoc;

/// The OpenAPI 3.1 schema of `/api/v1`, derived from the handlers and their types.
pub fn openapi() -> String {
    ApiDoc::openapi()
        .to_pretty_json()
        .expect("the schema is serializable")
}

pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/health", get(health))
        .route("/events", get(events))
        .route("/sessions", get(list).post(create))
        .route("/sessions/{id}", get(read).delete(remove))
        .route("/sessions/{id}/messages", get(messages))
        .route("/sessions/{id}/prompt", post(prompt))
        .route("/sessions/{id}/prompt_async", post(prompt_async))
        .route("/sessions/{id}/abort", post(abort))
        .route("/sessions/{id}/events", get(session_events))
        .route("/sessions/{id}/permissions", get(permissions))
        .route("/sessions/{id}/permissions/{request}/reply", post(reply))
        .route("/sessions/{id}/permissions/{request}/reject", post(reject))
        .route("/inbox", get(inbox))
        .route("/sessions/{id}/fork", post(fork))
        .route("/sessions/{id}/revert", post(revert))
        .route("/sessions/{id}/unrevert", post(unrevert))
        .route("/sessions/{id}/diff", get(diff))
        .route("/sessions/{id}/todo", get(todo))
        .route("/sessions/{id}/children", get(children))
        .route("/sessions/{id}/summarize", post(summarize))
        .route("/sessions/{id}/command", post(slash))
        .route("/sessions/{id}/shell", post(shell))
        .route("/sessions/{id}/model", post(model))
        .route("/sessions/{id}/effort", post(effort))
        .route("/sessions/{id}/mode", post(mode))
        .route("/config", get(config))
        .route("/config/{key}", put(set_config).delete(reset_config))
        .route("/provider", get(providers))
        .route("/model", get(models))
        .route("/account", get(accounts))
        .route("/agent", get(agents))
        .route("/command", get(commands))
        .route("/skill", get(skills))
        .route("/mcp", get(mcp))
        .route("/mcp/{name}/connect", post(mcp_connect))
        .route("/mcp/{name}/disconnect", post(mcp_disconnect))
        .route("/find", get(find_text))
        .route("/find/file", get(find_files))
        .route("/file", get(file))
        .route("/vcs", get(vcs))
        .route("/vcs/diff", get(vcs_diff))
}

#[utoipa::path(get, path = "/api/v1/health", responses((status = 200, description = "Done")))]
async fn health() -> Response {
    Json(serde_json::json!({"status": "ok", "api": 1})).into_response()
}

#[utoipa::path(get, path = "/api/v1/sessions", responses((status = 200, description = "Done")))]
async fn list(State(app): State<Arc<App>>) -> Response {
    Json(app.backend.snapshot().sessions).into_response()
}

#[derive(Deserialize, utoipa::ToSchema)]
struct CreateSession {
    text: String,
    /// The folder of the session.
    cwd: String,
    model: Option<String>,
    /// The agent the session runs as; the default one when absent.
    agent: Option<String>,
    #[schema(value_type = Option<String>)]
    permission: Option<PermissionMode>,
}

#[utoipa::path(post, path = "/api/v1/sessions", request_body = CreateSession, responses((status = 200, description = "Done")))]
async fn create(State(app): State<Arc<App>>, Json(request): Json<CreateSession>) -> Response {
    let session = NewSession {
        text: request.text,
        project: request.cwd,
        objective: None,
        autonomy: Autonomy::Balanced,
        account: None,
        model: request.model,
        effort: None,
        agent: request.agent,
        budget_cents: None,
        new_worktree: false,
        when: StartWhen::Now,
        attachments: Vec::new(),
        host: None,
    };
    match app.backend.execute(Command::StartSession { session }).await {
        Ok(Some(Reply::Started { session: id })) => {
            if let Some(mode) = request.permission
                && let Err(rejected) = app
                    .backend
                    .execute(Command::SetPermission {
                        id: id.clone(),
                        mode,
                    })
                    .await
            {
                return refused(rejected.to_string());
            }
            (StatusCode::CREATED, Json(serde_json::json!({"id": id}))).into_response()
        }
        Ok(_) => refused("the session did not start".to_owned()),
        Err(rejected) => refused(rejected.to_string()),
    }
}

#[utoipa::path(get, path = "/api/v1/sessions/{id}", params(("id" = String, Path)), responses((status = 200, description = "Done")))]
async fn read(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.backend.session(&id) {
        Some(detail) => Json(detail).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[utoipa::path(delete, path = "/api/v1/sessions/{id}", params(("id" = String, Path)), responses((status = 200, description = "Done")))]
async fn remove(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match app.backend.delete_session(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

#[derive(Deserialize)]
struct Page {
    /// The id of the turn the page ends before; none for the latest turns.
    before: Option<String>,
    limit: Option<usize>,
}

#[derive(Serialize)]
struct Messages {
    turns: Vec<Turn>,
    /// Pass it as `before` for the page of older turns; `None` at the first turn.
    next_before: Option<String>,
}

#[utoipa::path(get, path = "/api/v1/sessions/{id}/messages", params(("id" = String, Path), ("before" = Option<String>, Query, description = "Turn id the page ends before"), ("limit" = Option<usize>, Query, description = "Turns per page")), responses((status = 200, description = "Done")))]
async fn messages(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Query(page): Query<Page>,
) -> Response {
    let Some(detail) = app.backend.session(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut turns = detail.turns;
    if let Some(before) = &page.before {
        let Some(at) = turns.iter().position(|turn| &turn.id == before) else {
            return refused(format!("unknown turn: {before}"));
        };
        turns.truncate(at);
    }
    let start = turns
        .len()
        .saturating_sub(page.limit.unwrap_or(PAGE).clamp(1, PAGE_MAX));
    let turns = turns.split_off(start);
    let next_before = (start > 0).then(|| turns[0].id.clone());
    Json(Messages { turns, next_before }).into_response()
}

#[derive(Deserialize, utoipa::ToSchema)]
struct PromptRequest {
    text: String,
}

/// The longest output of a shell command the model is told.
const NOTE_LIMIT: usize = 10_000;

/// What `/shell` ran in each session since its last prompt: the model hears of it with the
/// next one, as after `!` in the terminal.
#[derive(Default)]
pub(crate) struct ShellNotes(std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>);

impl ShellNotes {
    fn notes(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, Vec<String>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn push(&self, session: &str, command: &str, ok: bool, output: &str) {
        let status = if ok { "it succeeded" } else { "it failed" };
        let output = output.trim_end();
        let note = if output.is_empty() {
            format!("The user ran `{command}` in the shell: {status}, with no output.")
        } else {
            let kept: String = output.chars().take(NOTE_LIMIT).collect();
            let cut = if kept.len() < output.len() {
                "\n[output cut]"
            } else {
                ""
            };
            format!("The user ran `{command}` in the shell: {status}. Its output:\n{kept}{cut}")
        };
        self.notes()
            .entry(session.to_owned())
            .or_default()
            .push(note);
    }

    /// `text` after the notes of `session`, which are then spent.
    fn noted(&self, session: &str, text: String) -> String {
        match self.notes().remove(session) {
            Some(notes) if !notes.is_empty() => {
                let notes: Vec<String> =
                    notes.iter().map(|note| format!("[tmrw] {note}")).collect();
                format!("{}\n\n{text}", notes.join("\n"))
            }
            _ => text,
        }
    }
}

fn prompt_command(session: String, text: String) -> Command {
    Command::Session {
        session,
        command: tmrw_core::Command::Prompt {
            text,
            images: Vec::new(),
        },
    }
}

/// Sends the prompt and answers once the turn is over, with the turn.
#[utoipa::path(post, path = "/api/v1/sessions/{id}/prompt", params(("id" = String, Path)), request_body = PromptRequest, responses((status = 200, description = "Done")))]
async fn prompt(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<PromptRequest>,
) -> Response {
    // The feed is taken before the prompt goes, so that the turn cannot end unseen.
    let Some(Follow::From { mut live, .. }) = app.backend.follow_session(&id, None) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Err(rejected) = app
        .backend
        .execute(prompt_command(
            id.clone(),
            app.shell_notes.noted(&id, request.text),
        ))
        .await
    {
        return refused(rejected.to_string());
    }
    let mut working = false;
    while let Ok(delta) = live.recv().await {
        if let DetailChange::HeadSet { head } = delta.change {
            match head.state {
                SessionState::Working => working = true,
                SessionState::Queued => {}
                _ if working => break,
                _ => {}
            }
        }
    }
    match app
        .backend
        .session(&id)
        .and_then(|mut detail| detail.turns.pop())
    {
        Some(turn) => Json(turn).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/prompt_async", params(("id" = String, Path)), request_body = PromptRequest, responses((status = 200, description = "Done")))]
async fn prompt_async(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<PromptRequest>,
) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let text = app.shell_notes.noted(&id, request.text);
    match app.backend.execute(prompt_command(id, text)).await {
        Ok(_) => StatusCode::ACCEPTED.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/abort", params(("id" = String, Path)), responses((status = 200, description = "Done")))]
async fn abort(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let command = Command::Session {
        session: id,
        command: tmrw_core::Command::Interrupt,
    };
    match app.backend.execute(command).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

#[derive(Deserialize)]
struct Since {
    since: Option<u64>,
}

#[utoipa::path(get, path = "/api/v1/events", params(("since" = Option<u64>, Query, description = "Resume after this event; Last-Event-ID also works")), responses((status = 200, content_type = "text/event-stream", description = "Server-sent events, each frame carrying the id to resume from")))]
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

#[utoipa::path(get, path = "/api/v1/sessions/{id}/events", params(("id" = String, Path), ("since" = Option<u64>, Query, description = "Resume after this event; Last-Event-ID also works")), responses((status = 200, content_type = "text/event-stream", description = "Server-sent events, each frame carrying the id to resume from")))]
async fn session_events(
    State(app): State<Arc<App>>,
    Extension(me): Extension<Identity>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<Since>,
) -> Response {
    match app
        .backend
        .follow_session(&id, resume_from(&headers, query.since))
    {
        Some(follow) => sse::stream(follow, app.devices.revoked(&me)),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Sends a command of the core to a known session; `204` when it was taken.
async fn core(app: &App, id: String, command: tmrw_core::Command) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let command = Command::Session {
        session: id,
        command,
    };
    match app.backend.execute(command).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

/// The permissions and questions of every session that wait for an answer, oldest first.
#[utoipa::path(get, path = "/api/v1/inbox", responses((status = 200, description = "Done")))]
async fn inbox(State(app): State<Arc<App>>) -> Response {
    Json(waiting(&app)).into_response()
}

fn waiting(app: &App) -> Vec<tmrw_web_types::Decision> {
    app.backend
        .snapshot()
        .decisions
        .into_iter()
        .filter(|decision| {
            matches!(
                decision.kind,
                DecisionKind::Permission | DecisionKind::Question
            )
        })
        .collect()
}

/// The permissions and questions that wait for an answer.
#[utoipa::path(get, path = "/api/v1/sessions/{id}/permissions", params(("id" = String, Path)), responses((status = 200, description = "Done")))]
async fn permissions(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(waiting(&app)).into_response()
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/permissions/{request}/reply", params(("id" = String, Path), ("request" = String, Path)), request_body(content = serde_json::Value, content_type = "application/json"), responses((status = 200, description = "Done")))]
async fn reply(
    State(app): State<Arc<App>>,
    Path((id, request)): Path<(String, String)>,
    Json(answer): Json<tmrw_core::Answer>,
) -> Response {
    core(
        &app,
        id,
        tmrw_core::Command::Permission {
            id: request,
            answer,
        },
    )
    .await
}

#[derive(Deserialize, utoipa::ToSchema)]
struct Rejection {
    /// What to do instead, which the model reads.
    instruction: Option<String>,
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/permissions/{request}/reject", params(("id" = String, Path), ("request" = String, Path)), request_body = Rejection, responses((status = 200, description = "Done")))]
async fn reject(
    State(app): State<Arc<App>>,
    Path((id, request)): Path<(String, String)>,
    body: Option<Json<Rejection>>,
) -> Response {
    let answer = tmrw_core::Answer::Deny {
        instruction: body.and_then(|Json(body)| body.instruction),
    };
    core(
        &app,
        id,
        tmrw_core::Command::Permission {
            id: request,
            answer,
        },
    )
    .await
}

#[derive(Deserialize, utoipa::ToSchema)]
struct Task {
    task: String,
}

/// Sends a task off to a fork of the conversation, which works in the background.
#[utoipa::path(post, path = "/api/v1/sessions/{id}/fork", params(("id" = String, Path)), request_body = Task, responses((status = 200, description = "Done")))]
async fn fork(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<Task>,
) -> Response {
    core(&app, id, tmrw_core::Command::Subtask { task: request.task }).await
}

#[derive(Deserialize, utoipa::ToSchema)]
struct Revert {
    path: String,
    hunk: Option<u32>,
    /// The snapshot of the turn; none for the last one.
    snapshot: Option<String>,
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/revert", params(("id" = String, Path)), request_body = Revert, responses((status = 200, description = "Done")))]
async fn revert(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<Revert>,
) -> Response {
    let command = tmrw_core::Command::Revert {
        path: request.path,
        hunk: request.hunk,
        snapshot: request.snapshot,
    };
    core(&app, id, command).await
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/unrevert", params(("id" = String, Path)), responses((status = 200, description = "Done")))]
async fn unrevert(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    core(&app, id, tmrw_core::Command::Undo).await
}

#[utoipa::path(get, path = "/api/v1/sessions/{id}/diff", params(("id" = String, Path)), responses((status = 200, description = "Done")))]
async fn diff(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.backend.session(&id) {
        Some(detail) => Json(detail.files).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/sessions/{id}/todo", params(("id" = String, Path)), responses((status = 200, description = "Done")))]
async fn todo(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.backend.session(&id) {
        Some(detail) => Json(detail.todos).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[utoipa::path(get, path = "/api/v1/sessions/{id}/children", params(("id" = String, Path)), responses((status = 200, description = "Done")))]
async fn children(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.backend.session(&id) {
        Some(detail) => Json(detail.team).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize, Default, utoipa::ToSchema)]
struct Summarize {
    /// What the summary must keep.
    instructions: Option<String>,
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/summarize", params(("id" = String, Path)), request_body = Summarize, responses((status = 200, description = "Done")))]
async fn summarize(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    body: Option<Json<Summarize>>,
) -> Response {
    let instructions = body.and_then(|Json(body)| body.instructions);
    core(&app, id, tmrw_core::Command::Compact { instructions }).await
}

#[derive(Deserialize, utoipa::ToSchema)]
struct Slash {
    /// The name of the command, with or without its slash.
    command: String,
    #[serde(default)]
    arguments: String,
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/command", params(("id" = String, Path)), request_body = Slash, responses((status = 200, description = "Done")))]
async fn slash(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<Slash>,
) -> Response {
    let name = request.command.trim_start_matches('/');
    let text = format!("/{name} {}", request.arguments)
        .trim_end()
        .to_owned();
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match app.backend.execute(prompt_command(id, text)).await {
        Ok(_) => StatusCode::ACCEPTED.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
struct Shell {
    command: String,
}

/// Runs a command in the folder of the session, as `!` does, and answers with its output.
#[utoipa::path(post, path = "/api/v1/sessions/{id}/shell", params(("id" = String, Path)), request_body = Shell, responses((status = 200, description = "Done")))]
async fn shell(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<Shell>,
) -> Response {
    let Some(detail) = app.backend.session(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let output = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(&request.command)
        .current_dir(&detail.head.worktree)
        .kill_on_drop(true)
        .output()
        .await;
    match output {
        Ok(output) => {
            let mut said = String::from_utf8_lossy(&output.stdout).into_owned();
            said.push_str(&String::from_utf8_lossy(&output.stderr));
            app.shell_notes
                .push(&id, &request.command, output.status.success(), &said);
            Json(serde_json::json!({
            "code": output.status.code(),
            "stdout": String::from_utf8_lossy(&output.stdout),
            "stderr": String::from_utf8_lossy(&output.stderr),
            }))
            .into_response()
        }
        Err(failed) => refused(failed.to_string()),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
struct ModelRequest {
    model: String,
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/model", params(("id" = String, Path)), request_body = ModelRequest, responses((status = 200, description = "Done")))]
async fn model(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<ModelRequest>,
) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match app
        .backend
        .execute(Command::SetModel {
            id,
            model: request.model,
        })
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
struct EffortRequest {
    #[schema(value_type = String)]
    effort: Effort,
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/effort", params(("id" = String, Path)), request_body = EffortRequest, responses((status = 200, description = "Done")))]
async fn effort(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<EffortRequest>,
) -> Response {
    core(
        &app,
        id,
        tmrw_core::Command::Effort {
            effort: request.effort,
        },
    )
    .await
}

#[derive(Deserialize, utoipa::ToSchema)]
struct ModeRequest {
    #[schema(value_type = String)]
    mode: PermissionMode,
}

#[utoipa::path(post, path = "/api/v1/sessions/{id}/mode", params(("id" = String, Path)), request_body = ModeRequest, responses((status = 200, description = "Done")))]
async fn mode(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<ModeRequest>,
) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match app
        .backend
        .execute(Command::SetPermission {
            id,
            mode: request.mode,
        })
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

fn refused(why: String) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, why).into_response()
}

/// The workspace of the daemon, or the answer that says it has none.
fn no_workspace() -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        "this daemon has no workspace to read",
    )
        .into_response()
}

fn json_of(read: Result<serde_json::Value, String>) -> Response {
    match read {
        Ok(value) => Json(value).into_response(),
        Err(why) => (StatusCode::INTERNAL_SERVER_ERROR, why).into_response(),
    }
}

fn text_of(read: Result<String, String>) -> Response {
    match read {
        Ok(text) => text.into_response(),
        Err(why) => refused(why),
    }
}

/// Answers one read of the workspace, 501 without one.
macro_rules! read {
    ($app:expr, |$w:ident| $body:expr) => {
        match $app.backend.workspace() {
            Some($w) => $body,
            None => no_workspace(),
        }
    };
}

#[utoipa::path(get, path = "/api/v1/config", responses((status = 200, description = "Done")))]
async fn config(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| json_of(w.config()))
}

#[derive(Deserialize)]
struct ScopeQuery {
    scope: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
struct SetConfig {
    scope: String,
    #[schema(value_type = Object)]
    value: SettingValue,
}

#[utoipa::path(put, path = "/api/v1/config/{key}", params(("key" = String, Path)), request_body = SetConfig, responses((status = 200, description = "Done")))]
async fn set_config(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    Json(request): Json<SetConfig>,
) -> Response {
    let command = Command::SetSetting {
        scope: request.scope,
        key,
        value: request.value,
    };
    match app.backend.execute(command).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

#[utoipa::path(delete, path = "/api/v1/config/{key}", params(("key" = String, Path), ("scope" = Option<String>, Query, description = "Scope of the setting")), responses((status = 200, description = "Done")))]
async fn reset_config(
    State(app): State<Arc<App>>,
    Path(key): Path<String>,
    Query(query): Query<ScopeQuery>,
) -> Response {
    let command = Command::ResetSetting {
        scope: query.scope,
        key,
    };
    match app.backend.execute(command).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

#[utoipa::path(get, path = "/api/v1/provider", responses((status = 200, description = "Done")))]
async fn providers(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| json_of(w.providers()))
}

#[utoipa::path(get, path = "/api/v1/model", responses((status = 200, description = "Done")))]
async fn models(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.models()).into_response())
}

#[utoipa::path(get, path = "/api/v1/account", responses((status = 200, description = "Done")))]
async fn accounts(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| json_of(w.accounts()))
}

#[utoipa::path(get, path = "/api/v1/agent", responses((status = 200, description = "Done")))]
async fn agents(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.agents()).into_response())
}

#[utoipa::path(get, path = "/api/v1/command", responses((status = 200, description = "Done")))]
async fn commands(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.skills(true)).into_response())
}

#[utoipa::path(get, path = "/api/v1/skill", responses((status = 200, description = "Done")))]
async fn skills(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.skills(false)).into_response())
}

#[utoipa::path(get, path = "/api/v1/mcp", responses((status = 200, description = "Done")))]
async fn mcp(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.mcp()).into_response())
}

#[utoipa::path(post, path = "/api/v1/mcp/{name}/connect", params(("name" = String, Path)), responses((status = 200, description = "Done")))]
async fn mcp_connect(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    read!(app, |w| match w.connect(&name).await {
        Ok(Some(server)) => Json(server).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(why) => refused(why),
    })
}

#[utoipa::path(post, path = "/api/v1/mcp/{name}/disconnect", params(("name" = String, Path)), responses((status = 200, description = "Done")))]
async fn mcp_disconnect(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    read!(app, |w| match w.disconnect(&name) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(why) => refused(why),
    })
}

#[derive(Deserialize)]
struct PatternQuery {
    pattern: String,
}

#[utoipa::path(get, path = "/api/v1/find", params(("pattern" = Option<String>, Query, description = "Text to search")), responses((status = 200, description = "Done")))]
async fn find_text(State(app): State<Arc<App>>, Query(query): Query<PatternQuery>) -> Response {
    read!(app, |w| text_of(w.find_text(&query.pattern).await))
}

#[utoipa::path(get, path = "/api/v1/find/file", params(("pattern" = Option<String>, Query, description = "Glob of files")), responses((status = 200, description = "Done")))]
async fn find_files(State(app): State<Arc<App>>, Query(query): Query<PatternQuery>) -> Response {
    read!(app, |w| text_of(w.find_files(&query.pattern).await))
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

#[utoipa::path(get, path = "/api/v1/file", params(("path" = Option<String>, Query, description = "Path of the file")), responses((status = 200, description = "Done")))]
async fn file(State(app): State<Arc<App>>, Query(query): Query<PathQuery>) -> Response {
    read!(app, |w| text_of(w.read(&query.path).await))
}

#[utoipa::path(get, path = "/api/v1/vcs", responses((status = 200, description = "Done")))]
async fn vcs(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| json_of(w.status().await))
}

#[utoipa::path(get, path = "/api/v1/vcs/diff", responses((status = 200, description = "Done")))]
async fn vcs_diff(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| text_of(w.diff().await))
}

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

use crate::backend::Follow;
use crate::devices::Identity;
use crate::server::{App, resume_from};
use crate::sse;
use crate::workspace::Workspace;

/// The turns a page of messages holds when the client asks for none, and the most it may ask.
const PAGE: usize = 50;
const PAGE_MAX: usize = 200;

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

async fn health() -> Response {
    Json(serde_json::json!({"status": "ok", "api": 1})).into_response()
}

async fn list(State(app): State<Arc<App>>) -> Response {
    Json(app.backend.snapshot().sessions).into_response()
}

#[derive(Deserialize)]
struct CreateSession {
    text: String,
    /// The folder of the session.
    cwd: String,
    model: Option<String>,
    permission: Option<PermissionMode>,
}

async fn create(State(app): State<Arc<App>>, Json(request): Json<CreateSession>) -> Response {
    let session = NewSession {
        text: request.text,
        project: request.cwd,
        objective: None,
        autonomy: Autonomy::Balanced,
        account: None,
        model: request.model,
        effort: None,
        budget_cents: None,
        new_worktree: false,
        when: StartWhen::Now,
        attachments: Vec::new(),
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

async fn read(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.backend.session(&id) {
        Some(detail) => Json(detail).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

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

#[derive(Deserialize)]
struct PromptRequest {
    text: String,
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
        .execute(prompt_command(id.clone(), request.text))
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

async fn prompt_async(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<PromptRequest>,
) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match app.backend.execute(prompt_command(id, request.text)).await {
        Ok(_) => StatusCode::ACCEPTED.into_response(),
        Err(rejected) => refused(rejected.to_string()),
    }
}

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

/// The permissions and questions that wait for an answer.
async fn permissions(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    if app.backend.session(&id).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let waiting: Vec<_> = app
        .backend
        .snapshot()
        .decisions
        .into_iter()
        .filter(|decision| {
            matches!(
                decision.kind,
                DecisionKind::Permission | DecisionKind::Question
            )
        })
        .collect();
    Json(waiting).into_response()
}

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

#[derive(Deserialize)]
struct Rejection {
    /// What to do instead, which the model reads.
    instruction: Option<String>,
}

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

#[derive(Deserialize)]
struct Task {
    task: String,
}

/// Sends a task off to a fork of the conversation, which works in the background.
async fn fork(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(request): Json<Task>,
) -> Response {
    core(&app, id, tmrw_core::Command::Subtask { task: request.task }).await
}

#[derive(Deserialize)]
struct Revert {
    path: String,
    hunk: Option<u32>,
    /// The snapshot of the turn; none for the last one.
    snapshot: Option<String>,
}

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

async fn unrevert(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    core(&app, id, tmrw_core::Command::Undo).await
}

async fn diff(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.backend.session(&id) {
        Some(detail) => Json(detail.files).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn todo(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.backend.session(&id) {
        Some(detail) => Json(detail.todos).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn children(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.backend.session(&id) {
        Some(detail) => Json(detail.team).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize, Default)]
struct Summarize {
    /// What the summary must keep.
    instructions: Option<String>,
}

async fn summarize(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    body: Option<Json<Summarize>>,
) -> Response {
    let instructions = body.and_then(|Json(body)| body.instructions);
    core(&app, id, tmrw_core::Command::Compact { instructions }).await
}

#[derive(Deserialize)]
struct Slash {
    /// The name of the command, with or without its slash.
    command: String,
    #[serde(default)]
    arguments: String,
}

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

#[derive(Deserialize)]
struct Shell {
    command: String,
}

/// Runs a command in the folder of the session, as `!` does, and answers with its output.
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
        Ok(output) => Json(serde_json::json!({
            "code": output.status.code(),
            "stdout": String::from_utf8_lossy(&output.stdout),
            "stderr": String::from_utf8_lossy(&output.stderr),
        }))
        .into_response(),
        Err(failed) => refused(failed.to_string()),
    }
}

#[derive(Deserialize)]
struct ModelRequest {
    model: String,
}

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

#[derive(Deserialize)]
struct EffortRequest {
    effort: Effort,
}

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

#[derive(Deserialize)]
struct ModeRequest {
    mode: PermissionMode,
}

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
fn workspace(app: &App) -> Result<Arc<Workspace>, Response> {
    app.backend.workspace().ok_or_else(|| {
        (StatusCode::NOT_IMPLEMENTED, "this daemon has no workspace to read").into_response()
    })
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
        match workspace(&$app) {
            Ok($w) => $body,
            Err(none) => none,
        }
    };
}

async fn config(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| json_of(w.config()))
}

#[derive(Deserialize)]
struct ScopeQuery {
    scope: String,
}

#[derive(Deserialize)]
struct SetConfig {
    scope: String,
    value: SettingValue,
}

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

async fn providers(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| json_of(w.providers()))
}

async fn models(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.models()).into_response())
}

async fn accounts(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| json_of(w.accounts()))
}

async fn agents(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.agents()).into_response())
}

async fn commands(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.skills(true)).into_response())
}

async fn skills(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.skills(false)).into_response())
}

async fn mcp(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| Json(w.mcp()).into_response())
}

async fn mcp_connect(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    read!(app, |w| match w.connect(&name).await {
        Ok(Some(server)) => Json(server).into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(why) => refused(why),
    })
}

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

async fn find_text(State(app): State<Arc<App>>, Query(query): Query<PatternQuery>) -> Response {
    read!(app, |w| text_of(w.find_text(&query.pattern).await))
}

async fn find_files(State(app): State<Arc<App>>, Query(query): Query<PatternQuery>) -> Response {
    read!(app, |w| text_of(w.find_files(&query.pattern).await))
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

async fn file(State(app): State<Arc<App>>, Query(query): Query<PathQuery>) -> Response {
    read!(app, |w| text_of(w.read(&query.path).await))
}

async fn vcs(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| json_of(w.status().await))
}

async fn vcs_diff(State(app): State<Arc<App>>) -> Response {
    read!(app, |w| text_of(w.diff().await))
}

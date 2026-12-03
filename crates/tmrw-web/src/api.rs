//! The HTTP API v1 under `/api/v1`, for scripts: sessions, the turn and the streams of events. Each
//! action is a command of the daemon (the core's `Command` for a session); the streams carry the
//! web's deltas as they are. A script holds the token of `tmrw web pair --token` as a bearer.

use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tmrw_web_types::{
    Autonomy, Command, DetailChange, NewSession, PermissionMode, Reply, SessionState, StartWhen,
    Turn,
};

use crate::backend::Follow;
use crate::devices::Identity;
use crate::server::{App, resume_from};
use crate::sse;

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

fn refused(why: String) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, why).into_response()
}

//! The `Elicitation` and `ElicitationResult` hooks of a session, run for its MCP servers.

use futures::future::BoxFuture;
use tmrw_hooks::{Fire, HookEvent, Hooks};
use tmrw_mcp::{ElicitationAnswer, ElicitationHooks, ElicitationRequest};

/// The hooks of the session that opened the servers; they match on the name of the server.
pub struct SessionElicitationHooks {
    hooks: Hooks,
    session: String,
}

impl SessionElicitationHooks {
    pub fn new(hooks: Hooks, session: String) -> Self {
        Self { hooks, session }
    }

    fn fire(&self, event: HookEvent, request: &ElicitationRequest) -> Fire {
        let mut fire = Fire::new(event, &self.session)
            .target(request.server.as_str())
            .field("mcp_server_name", request.server.as_str())
            .field("mode", request.mode);
        if let Some(id) = &request.id {
            fire = fire.field("elicitation_id", id.as_str());
        }
        fire
    }

    /// The answer after the `ElicitationResult` hooks.
    async fn result(
        &self,
        request: &ElicitationRequest,
        answer: ElicitationAnswer,
    ) -> ElicitationAnswer {
        if !self.hooks.listens(HookEvent::ElicitationResult) {
            return answer;
        }
        let mut fire = self
            .fire(HookEvent::ElicitationResult, request)
            .field("action", answer.action.as_str());
        if let Some(content) = &answer.content {
            fire = fire.field("content", content.clone());
        }
        let outcome = self.hooks.fire(fire).await;
        if outcome.blocked() {
            return ElicitationAnswer {
                action: "decline".into(),
                content: None,
            };
        }
        match outcome.elicitation() {
            Some((action, content)) => ElicitationAnswer {
                action: action.to_owned(),
                content: content.cloned().or(answer.content),
            },
            None => answer,
        }
    }
}

impl ElicitationHooks for SessionElicitationHooks {
    fn before<'a>(
        &'a self,
        request: &'a ElicitationRequest,
    ) -> BoxFuture<'a, Option<ElicitationAnswer>> {
        Box::pin(async move {
            let (kind, title) = match request.url {
                Some(_) => ("elicitation_url_dialog", "MCP server request"),
                None => ("elicitation_dialog", "MCP server request"),
            };
            super::hooks::notify(
                &self.hooks,
                &self.session,
                kind,
                &format!("{} needs your input", request.server),
                Some(title),
            );
            if !self.hooks.listens(HookEvent::Elicitation) {
                return None;
            }
            let mut fire = self
                .fire(HookEvent::Elicitation, request)
                .field("message", request.message.as_str());
            if let Some(url) = &request.url {
                fire = fire.field("url", url.as_str());
            }
            if let Some(schema) = &request.schema {
                fire = fire.field("requested_schema", schema.clone());
            }
            let outcome = self.hooks.fire(fire).await;
            // A hook that blocks declines, as Claude Code's "Elicitation blocked by hook".
            if outcome.blocked() {
                return Some(ElicitationAnswer {
                    action: "decline".into(),
                    content: None,
                });
            }
            outcome
                .elicitation()
                .map(|(action, content)| ElicitationAnswer {
                    action: action.to_owned(),
                    content: content.cloned(),
                })
        })
    }

    fn after<'a>(
        &'a self,
        request: &'a ElicitationRequest,
        answer: ElicitationAnswer,
    ) -> BoxFuture<'a, ElicitationAnswer> {
        Box::pin(async move {
            let answer = self.result(request, answer).await;
            // As Claude Code: the answer the server gets, after the hooks, is told to `Notification`.
            super::hooks::notify(
                &self.hooks,
                &self.session,
                "elicitation_response",
                &format!(
                    "Elicitation response for server \"{}\": {}",
                    request.server, answer.action
                ),
                None,
            );
            answer
        })
    }
}

//! A permission question of the core, put to the client as `session/request_permission`.

use serde_json::json;
use tmrw_tools::{Answer, Question, Topic};

use super::rpc::Peer;
use crate::session::Permissions;
use tmrw_tools::RuleScope;

/// Asks the client whether the call may run, and answers the core. A client that does not answer,
/// or has gone, refuses.
pub async fn answer(
    client: &Peer,
    permissions: &Permissions,
    session: &str,
    id: &str,
    call: Option<&str>,
    question: &Question,
) -> Answer {
    let (title, rule) = match &question.topic {
        Topic::Call {
            summary,
            rule,
            caution,
            ..
        } => (
            format!("{} {summary}", question.tool),
            rule.clone()
                .filter(|_| !caution.as_ref().is_some_and(|c| c.irreversible)),
        ),
        _ => (question.tool.clone(), None),
    };
    let scope = RuleScope::default();
    let mut options = vec![json!({ "optionId": "allow", "name": "Allow", "kind": "allow_once" })];
    if let Some(rule) = &rule {
        options.push(json!({
            "optionId": "always",
            "name": format!("Always allow {rule} ({})", scope_name(scope)),
            "kind": "allow_always",
        }));
    }
    options.push(json!({ "optionId": "reject", "name": "Reject", "kind": "reject_once" }));
    let request = json!({
        "sessionId": session,
        "toolCall": { "toolCallId": call.unwrap_or(id), "title": title },
        "options": options,
    });
    let Ok(outcome) = client.request("session/request_permission", request).await else {
        return refusal();
    };
    let chosen = match outcome["outcome"]["outcome"] == "selected" {
        true => outcome["outcome"]["optionId"].as_str().unwrap_or_default(),
        false => "reject",
    };
    match (chosen, rule) {
        ("always", Some(rule)) => {
            // A rule that cannot be kept still allows this call, for the session.
            if permissions.remember(&rule, scope).is_err() {
                let _ = permissions.remember(&rule, RuleScope::Session);
            }
            allow(question)
        }
        ("allow", _) => allow(question),
        _ => refusal(),
    }
}

fn allow(question: &Question) -> Answer {
    match question.accepts(&Answer::Allow) {
        true => Answer::Allow,
        false => refusal(),
    }
}

fn refusal() -> Answer {
    Answer::Deny { instruction: None }
}

fn scope_name(scope: RuleScope) -> &'static str {
    match scope {
        RuleScope::Session => "this session",
        RuleScope::LocalSettings => "this project",
        RuleScope::UserSettings => "every project",
    }
}

//! The signals of the Router, asked of Jev (`crate::jev`) at the frontiers of a session: the
//! first step of a request (ambiguity, deferred tools to preload) and the masking of old tool
//! outputs (which to keep). Without `TYPESAFE_API_KEY`, or while the breaker is open, no signal
//! comes and the Router goes on without.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_core::{DeferredBrief, FirstStep, MaskCandidate, RouterSignals, Signal};

use crate::jev::Jev;

/// Jev answers a signal within this time, or the Router goes on without it.
const TIMEOUT: Duration = Duration::from_millis(1500);

/// Jev as the classifier of the Router.
pub(super) struct JevSignals(Arc<Jev>);

impl JevSignals {
    pub(super) fn new(jev: Arc<Jev>) -> Self {
        Self(jev)
    }

    async fn ask(&self, state: String, questions: Value) -> Result<Value, String> {
        self.0
            .ask(&state, questions, TIMEOUT)
            .await
            .map_err(|error| error.to_string())
    }
}

/// A two-way question.
fn choice(instructions: &str, yes: (&str, &str), no: (&str, &str)) -> Value {
    json!({
        "type": "choice",
        "instructions": instructions,
        "criteria": { yes.0: yes.1, no.0: no.1 },
    })
}

impl RouterSignals for JevSignals {
    fn first_step<'a>(
        &'a self,
        prompt: &'a str,
        deferred: &'a [DeferredBrief],
    ) -> BoxFuture<'a, Result<Signal<FirstStep>, String>> {
        Box::pin(async move {
            let mut questions = serde_json::Map::new();
            questions.insert(
                "plan".into(),
                choice(
                    "Does this request of a developer to a coding agent leave the approach open?",
                    (
                        "ambiguous",
                        "several reasonable approaches, or the goal is not clear",
                    ),
                    ("clear", "the work to do is plain"),
                ),
            );
            for (at, tool) in deferred.iter().enumerate() {
                questions.insert(
                    format!("tool{at}"),
                    choice(
                        &format!(
                            "Will the agent need the tool `{}` ({}) to carry out the request?",
                            tool.name, tool.description
                        ),
                        ("load", "likely needed"),
                        ("skip", "not needed, or unlikely"),
                    ),
                );
            }
            let answers = self
                .ask(prompt.to_owned(), Value::Object(questions))
                .await?;
            let picked = |key: &str, value: &str| answers[key]["choice"].as_str() == Some(value);
            Ok(Signal {
                value: FirstStep {
                    ambiguous: picked("plan", "ambiguous"),
                    preload: deferred
                        .iter()
                        .enumerate()
                        .filter(|(at, _)| picked(&format!("tool{at}"), "load"))
                        .map(|(_, tool)| tool.name.clone())
                        .collect(),
                },
                cost_usd: None,
            })
        })
    }

    fn spared<'a>(
        &'a self,
        prompt: &'a str,
        candidates: &'a [MaskCandidate],
    ) -> BoxFuture<'a, Result<Signal<Vec<String>>, String>> {
        Box::pin(async move {
            let questions = candidates
                .iter()
                .enumerate()
                .map(|(at, candidate)| {
                    (
                        format!("out{at}"),
                        choice(
                            &format!(
                                "Will the agent still need the output of `{}` ({} bytes) that starts: {}",
                                candidate.tool, candidate.bytes, candidate.head
                            ),
                            ("keep", "still needed for the request"),
                            ("mask", "can be replaced by a stub, the journal keeps it"),
                        ),
                    )
                })
                .collect();
            let answers = self
                .ask(prompt.to_owned(), Value::Object(questions))
                .await?;
            Ok(Signal {
                value: candidates
                    .iter()
                    .enumerate()
                    .filter(|(at, _)| {
                        answers[format!("out{at}")]["choice"].as_str() == Some("keep")
                    })
                    .map(|(_, candidate)| candidate.tool_use_id.clone())
                    .collect(),
                cost_usd: None,
            })
        })
    }
}

//! What judges the `prompt` and `agent` hooks of a session: the provider, asked once, or a
//! subagent that may read the project (`Read`, `Grep`, `Glob`) before it answers.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::json;

use tokio::sync::Semaphore;

use futures::StreamExt;
use futures::future::BoxFuture;
use tmrw_hooks::{Judge, Judgement};
use tmrw_provider::{ClaudeModel, ContentBlock, Message, Provider, Request, Role, StreamEvent};
use tmrw_tools::{AgentDef, Caller, SubagentRun, SubagentRunner};

use super::switcher::ActiveModel;
use crate::jev::Jev;

/// The longest answer a hook's model writes: a verdict and its reason.
const MAX_TOKENS: u32 = 1024;

/// How long Jev has to answer a `jev` hook before the host's model takes over.
const JEV_TIMEOUT: Duration = Duration::from_secs(10);

/// How many model hooks run at once, as in Claude Code; the others wait for a place.
const AT_ONCE: usize = 12;

pub struct HookJudge {
    provider: Arc<dyn Provider>,
    /// The session's model, when the model in use is not known yet.
    model: String,
    /// The model in use: a hook that names no model gets its small fast model.
    active: OnceLock<ActiveModel>,
    /// Runs the `agent` hooks; set once the subagents of the session exist.
    runner: OnceLock<Arc<dyn SubagentRunner>>,
    places: Arc<Semaphore>,
}

impl HookJudge {
    pub fn new(provider: Arc<dyn Provider>, model: String) -> Arc<Self> {
        Arc::new(Self {
            provider,
            model,
            active: OnceLock::new(),
            runner: OnceLock::new(),
            places: Arc::new(Semaphore::new(AT_ONCE)),
        })
    }

    /// The model in use, which exists after the hooks.
    pub(super) fn follow(&self, active: ActiveModel) {
        let _ = self.active.set(active);
    }

    /// The model in use now.
    fn session_model(&self) -> String {
        self.active
            .get()
            .map_or_else(|| self.model.clone(), |active| active.current().model)
    }

    /// The model of a hook that names none: the small fast model of the provider of the model in
    /// use, as the judge of the gray zone takes it.
    fn small_model(&self) -> String {
        match self.active.get() {
            Some(active) => {
                let active = active.current();
                active
                    .profile
                    .fetch_model()
                    .map_or(active.model, str::to_owned)
            }
            None => self.model.clone(),
        }
    }

    /// What runs the `agent` hooks: the subagents of the session, which exist after the hooks.
    pub fn install(&self, runner: Arc<dyn SubagentRunner>) {
        // Installing twice keeps the first runner.
        let _ = self.runner.set(runner);
    }

    async fn ask(provider: Arc<dyn Provider>, request: Request) -> Result<String, String> {
        let model = request.model.clone();
        let mut stream = provider.stream(request);
        while let Some(event) = stream.next().await {
            let event = event.map_err(|error| format!("the hook's model failed: {error}"))?;
            if let StreamEvent::MessageDone { message, usage, .. } = event {
                tmrw_core::bill_side_call(&model, usage).await;
                return Ok(message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect());
            }
        }
        Err("the hook's model stopped before answering".into())
    }
}

impl HookJudge {
    /// The single request of a `prompt` hook to `model`.
    fn request(judgement: &Judgement, model: String) -> Request {
        let mut content = Vec::new();
        if let Some(transcript) = &judgement.transcript {
            content.push(ContentBlock::text(format!(
                "<transcript>\n{transcript}\n</transcript>"
            )));
        }
        content.push(ContentBlock::text(judgement.prompt.clone()));
        Request {
            model,
            system: judgement.system.clone().into(),
            messages: vec![
                Message {
                    role: Role::User,
                    content,
                }
                .into(),
            ]
            .into(),
            max_tokens: MAX_TOKENS,
            ..Request::default()
        }
    }

    /// What Jev says of a `jev` hook, as the verdict a model would write; `None` when Jev is
    /// absent or fails, and the host's model judges instead.
    async fn ask_jev(judgement: &Judgement) -> Option<String> {
        let vars = std::env::vars().collect();
        let jev = Jev::shared(&vars)?;
        let state = match &judgement.transcript {
            Some(transcript) => format!(
                "<transcript>\n{transcript}\n</transcript>\n\n{}",
                judgement.prompt
            ),
            None => judgement.prompt.clone(),
        };
        let questions = json!({ "verdict": {
            "type": "choice",
            "instructions": judgement.system,
            "criteria": {
                "ok": "the condition holds, or the action may go ahead",
                "block": "the condition does not hold, or the action must be blocked",
            },
        }});
        let answers = jev.ask(&state, questions, JEV_TIMEOUT).await.ok()?;
        match answers["verdict"]["choice"].as_str()? {
            "ok" => Some(json!({"ok": true}).to_string()),
            "block" => Some(json!({"ok": false, "reason": "Jev: block"}).to_string()),
            _ => None,
        }
    }

    /// The model a hook names, its alias (`haiku`, `sonnet`...) resolved.
    fn named(model: &str) -> String {
        ClaudeModel::alias(model).unwrap_or(model).to_owned()
    }
}

impl Judge for HookJudge {
    fn judge(&self, judgement: Judgement) -> BoxFuture<'static, Result<String, String>> {
        let places = self.places.clone();
        if !judgement.investigate {
            let provider = self.provider.clone();
            let session_model = self.session_model();
            let small = self.small_model();
            return Box::pin(async move {
                let _place = places.acquire_owned().await;
                if judgement.jev
                    && let Some(answer) = Self::ask_jev(&judgement).await
                {
                    return Ok(answer);
                }
                let named = judgement.model.as_deref().map_or(small, Self::named);
                match Self::ask(provider.clone(), Self::request(&judgement, named.clone())).await {
                    Ok(answer) => Ok(answer),
                    // A model the provider refuses: the session's judges, as in Claude Code.
                    Err(error) if named != session_model => {
                        tracing::warn!("Hooks: {named} failed ({error}), asking {session_model}");
                        Self::ask(provider, Self::request(&judgement, session_model)).await
                    }
                    Err(error) => Err(error),
                }
            });
        }
        let Some(runner) = self.runner.get().cloned() else {
            return Box::pin(async { Err("agent hooks cannot run without subagents".into()) });
        };
        let mut prompt = judgement.prompt;
        if judgement.transcript.is_some() && !judgement.transcript_path.is_empty() {
            // The same `.jsonl` the hooks read by `transcript_path`.
            prompt = format!(
                "The conversation transcript is in {}: read it with Read.\n\n{prompt}",
                judgement.transcript_path
            );
        } else if let Some(transcript) = &judgement.transcript {
            match write_transcript(&judgement.session, transcript) {
                Ok(path) => {
                    prompt = format!(
                        "The conversation transcript is in {}: read it with Read.\n\n{prompt}",
                        path.display()
                    );
                }
                Err(error) => tracing::warn!("Hooks: the transcript could not be written: {error}"),
            }
        }
        let run = SubagentRun {
            agent: AgentDef {
                name: "hook".into(),
                description: "Judges a hook's condition".into(),
                prompt: judgement.system,
                tools: Some(vec!["Read".into(), "Grep".into(), "Glob".into()]),
                disallowed_tools: Vec::new(),
                model: Some(
                    judgement
                        .model
                        .as_deref()
                        .map_or_else(|| self.small_model(), Self::named),
                ),
                ..AgentDef::default()
            },
            description: "hook".into(),
            prompt,
            parent: Caller {
                session: judgement.session.as_str().into(),
                model: self.session_model().into(),
                ..Caller::default()
            },
        };
        Box::pin(async move {
            let _place = places.acquire_owned().await;
            let started = runner.start(run).await?;
            // The judge's agent has no isolation: its report is the text alone.
            started.report.await.map(|report| report.text)
        })
    }
}

/// Writes the conversation an `agent` hook judges where its subagent may read it.
fn write_transcript(session: &str, transcript: &str) -> std::io::Result<std::path::PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let dir = tmrw_tools::scratch_dir().join("hooks");
    std::fs::create_dir_all(&dir)?;
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = dir.join(format!("transcript-{session}-{n}.txt"));
    std::fs::write(&path, transcript)?;
    Ok(path)
}

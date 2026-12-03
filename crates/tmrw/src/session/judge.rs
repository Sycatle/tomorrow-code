//! What judges the `prompt` and `agent` hooks of a session: the provider, asked once, or a
//! subagent that may read the project (`Read`, `Grep`, `Glob`) before it answers.

use std::sync::{Arc, OnceLock};

use futures::StreamExt;
use futures::future::BoxFuture;
use tmrw_hooks::{Judge, Judgement};
use tmrw_provider::{ClaudeModel, ContentBlock, Message, Provider, Request, Role, StreamEvent};
use tmrw_tools::{AgentDef, Caller, SubagentRun, SubagentRunner};

/// The longest answer a hook's model writes: a verdict and its reason.
const MAX_TOKENS: u32 = 1024;

pub struct HookJudge {
    provider: Arc<dyn Provider>,
    /// The model of a hook that names none: the session's.
    model: String,
    /// Runs the `agent` hooks; set once the subagents of the session exist.
    runner: OnceLock<Arc<dyn SubagentRunner>>,
}

impl HookJudge {
    pub fn new(provider: Arc<dyn Provider>, model: String) -> Arc<Self> {
        Arc::new(Self {
            provider,
            model,
            runner: OnceLock::new(),
        })
    }

    /// What runs the `agent` hooks: the subagents of the session, which exist after the hooks.
    pub fn install(&self, runner: Arc<dyn SubagentRunner>) {
        // Installing twice keeps the first runner.
        let _ = self.runner.set(runner);
    }

    async fn ask(provider: Arc<dyn Provider>, request: Request) -> Result<String, String> {
        let mut stream = provider.stream(request);
        while let Some(event) = stream.next().await {
            let event = event.map_err(|error| format!("the hook's model failed: {error}"))?;
            if let StreamEvent::MessageDone { message, .. } = event {
                return Ok(message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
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
            content.push(ContentBlock::Text {
                text: format!("<transcript>\n{transcript}\n</transcript>"),
            });
        }
        content.push(ContentBlock::Text {
            text: judgement.prompt.clone(),
        });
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

    /// The model a hook names, its alias (`haiku`, `sonnet`...) resolved.
    fn named(model: &str) -> String {
        ClaudeModel::alias(model).unwrap_or(model).to_owned()
    }
}

impl Judge for HookJudge {
    fn judge(&self, judgement: Judgement) -> BoxFuture<'static, Result<String, String>> {
        if !judgement.investigate {
            let provider = self.provider.clone();
            let session_model = self.model.clone();
            return Box::pin(async move {
                let Some(named) = judgement.model.as_deref().map(Self::named) else {
                    return Self::ask(provider, Self::request(&judgement, session_model)).await;
                };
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
        if let Some(transcript) = &judgement.transcript {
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
                model: judgement.model.as_deref().map(Self::named),
                ..AgentDef::default()
            },
            description: "hook".into(),
            prompt,
            parent: Caller {
                session: judgement.session.as_str().into(),
                model: self.model.as_str().into(),
                ..Caller::default()
            },
        };
        Box::pin(async move {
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

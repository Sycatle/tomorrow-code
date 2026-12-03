//! `Workflow`: runs a workflow script (`agent()`, `parallel()`, `pipeline()`, `phase()`) in the
//! background. Every `agent()` is a subagent of the session that called, so it inherits its
//! budget, its depth and its limits; the end of the run is told like a background agent's.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tmrw_repl::{AgentRunner, StopSignal};

use crate::task::{
    AgentDef, Background, CALLER, Caller, Finished, SubagentRun, SubagentRunner, brief_call,
    error_report, finish_report,
};
use crate::{Tool, parse_input};

const DESCRIPTION: &str = "Run a multi-step workflow script in the background. The script is plain JavaScript that starts with `export const meta = { name, description, phases }` and calls `agent({ description, prompt, subagent_type? })` (each call is a subagent that returns its report), `parallel([...])`, `pipeline(initial, ...steps)` and `phase(title, body)`; `args` is its input. It has no file system, no network, no clock and no randomness. The agents it starts share this session's budget. You are notified when the run ends, with the script's return value.";

/// Pause between two tries to take a place among the running subagents.
const WAIT: Duration = Duration::from_millis(250);

pub struct Workflow {
    background: Arc<Background>,
    runner: Arc<dyn SubagentRunner>,
    agents: Vec<AgentDef>,
}

#[derive(Deserialize)]
struct Input {
    /// The source of the script, or the path of a file that holds it.
    script: String,
    #[serde(default)]
    args: Option<Value>,
}

impl Workflow {
    pub fn new(
        background: Arc<Background>,
        runner: Arc<dyn SubagentRunner>,
        agents: Vec<AgentDef>,
    ) -> Self {
        Self {
            background,
            runner,
            agents,
        }
    }

    fn source(script: &str) -> Result<String, String> {
        if script.contains("export const meta") {
            return Ok(script.to_owned());
        }
        std::fs::read_to_string(script.trim())
            .map_err(|e| format!("`script` is neither a workflow script nor a readable file: {e}"))
    }
}

/// The subagents a run starts, for the session that launched it.
struct Launcher<'a> {
    workflow: &'a Workflow,
    parent: Caller,
}

impl AgentRunner for Launcher<'_> {
    fn agent(&self, options: Value) -> BoxFuture<'_, Result<Value, String>> {
        Box::pin(async move {
            let background = &self.workflow.background;
            if !background.may_launch(self.parent.depth) {
                return Err("Subagent nesting limit reached.".to_owned());
            }
            let (agent, description, prompt) = brief_call(&self.workflow.agents, options)?;
            let slot = loop {
                match background.acquire() {
                    Ok(slot) => break slot,
                    Err(_) => tokio::time::sleep(WAIT).await,
                }
            };
            let started = self
                .workflow
                .runner
                .start(SubagentRun {
                    agent,
                    description,
                    prompt,
                    parent: self.parent.clone(),
                })
                .await?;
            let report = started.report.await;
            drop(slot);
            report
                .map(|report| json!(finish_report(report)))
                .map_err(error_report)
        })
    }

    fn phase(&self, _title: String) {}
}

impl Tool for Workflow {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: true,
            name: "Workflow".into(),
            description: DESCRIPTION.into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "script": {
                        "description": "The workflow script, or the path of the file that holds it.",
                        "type": "string"
                    },
                    "args": {
                        "description": "The value the script reads as `args`.",
                        "type": "object"
                    }
                },
                "required": ["script"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Workflow", input)?;
            let script = tmrw_repl::Workflow::parse(&Self::source(&input.script)?)?;
            let parent = CALLER.try_with(Caller::clone).unwrap_or_default();
            let session = parent.session.to_string();
            let name = script.meta().name.clone();
            let id = format!(
                "workflow-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis())
            );
            self.background.launch(&session);
            let this = Self {
                background: self.background.clone(),
                runner: self.runner.clone(),
                agents: self.agents.clone(),
            };
            let args = input.args.unwrap_or_else(|| json!({}));
            let task = id.clone();
            tokio::spawn(async move {
                let halt = this.background.halt();
                let stop = StopSignal::new();
                let launcher = Launcher {
                    workflow: &this,
                    parent,
                };
                let outcome = tokio::select! {
                    run = script.run(&args, &launcher, &stop) => match run {
                        Ok(output) => match output.error() {
                            Some(error) => Err(error.to_owned()),
                            None => Ok(output.result().unwrap_or(output.stdout()).to_owned()),
                        },
                        Err(error) => Err(error),
                    },
                    () = halt.halted() => {
                        stop.stop();
                        Err("Stopped by the user.".to_owned())
                    }
                };
                this.background
                    .finish(&session, Finished::agent(task, name, outcome));
            });
            Ok(format!(
                "Workflow launched in the background (task {id}). You will be notified when it \
                 ends; do not poll."
            ))
        })
    }
}

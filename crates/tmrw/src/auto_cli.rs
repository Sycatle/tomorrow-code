//! `tmrw auto`: runs a prompt in a loop of `-p` turns, resuming the same session, until a
//! condition holds, the budget is spent, the quota reaches a threshold or the iterations run out.

use std::process::Stdio;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::cli::AutoArgs;

/// Why the loop stopped.
#[derive(Debug, PartialEq)]
pub enum Stop {
    /// `--until` exited 0.
    Reached,
    /// `--budget` is spent.
    Budget,
    /// The quota window passed `--quota-threshold`.
    Quota,
    /// `--max-iterations` runs are done.
    Iterations,
    /// A run ended in error.
    Failed,
}

/// What one run of `-p` reported.
#[derive(Default)]
struct Run {
    session_id: Option<String>,
    cost_usd: f64,
    utilization: Option<f64>,
    is_error: bool,
}

pub struct Auto<'a> {
    args: &'a AutoArgs,
    session_id: Option<String>,
    spent: f64,
}

impl<'a> Auto<'a> {
    pub fn new(args: &'a AutoArgs) -> Self {
        Self {
            args,
            session_id: None,
            spent: 0.0,
        }
    }

    /// Loops until a stop condition.
    ///
    /// # Errors
    /// A run cannot be started or its output read.
    pub async fn run(&mut self) -> std::io::Result<Stop> {
        let mut iteration = 0;
        loop {
            if self.args.max_iterations.is_some_and(|max| iteration >= max) {
                return Ok(Stop::Iterations);
            }
            iteration += 1;
            let run = self.iterate(iteration).await?;
            self.spent += run.cost_usd;
            self.session_id = run.session_id.or(self.session_id.take());
            eprintln!(
                "auto: iteration {iteration}, ${:.4} spent",
                self.spent
            );
            if run.is_error {
                return Ok(Stop::Failed);
            }
            if self.until_holds().await? {
                return Ok(Stop::Reached);
            }
            if self.args.budget.is_some_and(|budget| self.spent >= budget) {
                return Ok(Stop::Budget);
            }
            if let (Some(threshold), Some(used)) = (self.args.quota_threshold, run.utilization)
                && used * 100.0 >= threshold
            {
                return Ok(Stop::Quota);
            }
        }
    }

    async fn until_holds(&self) -> std::io::Result<bool> {
        let Some(condition) = &self.args.until else {
            return Ok(false);
        };
        let status = Command::new("sh")
            .args(["-c", condition])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await?;
        Ok(status.success())
    }

    async fn iterate(&self, iteration: u32) -> std::io::Result<Run> {
        let mut command = Command::new(std::env::current_exe()?);
        command.args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            &self.args.permission_mode,
        ]);
        if let Some(model) = &self.args.model {
            command.args(["--model", model]);
        }
        if let Some(budget) = self.args.budget {
            let left = (budget - self.spent).max(0.0001);
            command.args(["--max-budget-usd", &left.to_string()]);
        }
        if let Some(id) = &self.session_id {
            command.args(["--resume", id]);
        }
        let prompt = if iteration == 1 {
            self.args.prompt.clone()
        } else {
            match &self.args.until {
                Some(until) => format!(
                    "Keep going on the task. It is done when this command exits 0: {until}"
                ),
                None => "Keep going on the task.".to_owned(),
            }
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(prompt.as_bytes()).await?;
        }
        let mut run = Run {
            is_error: true,
            ..Run::default()
        };
        let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
        while let Some(line) = lines.next_line().await? {
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match event["type"].as_str() {
                Some("rate_limit_event") => {
                    run.utilization = event["rate_limit_info"]["utilization"].as_f64();
                }
                Some("result") => {
                    run.is_error = event["is_error"].as_bool().unwrap_or(true);
                    run.cost_usd = event["total_cost_usd"].as_f64().unwrap_or(0.0);
                    run.session_id = event["session_id"].as_str().map(str::to_owned);
                }
                _ => {}
            }
        }
        child.wait().await?;
        Ok(run)
    }
}

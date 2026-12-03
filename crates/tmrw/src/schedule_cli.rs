//! `tmrw schedule add/list/rm/run`: the routines of the project, kept in its tasks file that the
//! daemon hosts (decision D1). A routine is a new background session for each run.

use std::io::Write;
use std::path::Path;
use std::process::Command;

use clap::{Args, Subcommand};
use jiff::tz::TimeZone;
use serde_json::json;
use tmrw_config::Dirs;
use tmrw_schedule::{Jitter, Scheduler};

use crate::daemon::protocol;
use crate::remote::Ssh;

#[derive(Debug, Args)]
pub struct ScheduleArgs {
    /// Act on the daemon of this host (see `tmrw remote add`) instead of this machine
    #[arg(long)]
    host: Option<String>,
    /// The project folder on the host (default: its home)
    #[arg(long, requires = "host")]
    project: Option<String>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Add a routine: a cron expression (5 fields, local time) and its prompt
    Add {
        /// The cron expression, e.g. "0 9 * * 1-5"
        cron: String,
        /// The prompt of each run
        #[arg(required = true, num_args = 1..)]
        prompt: Vec<String>,
        /// Run once, then forget it
        #[arg(long)]
        once: bool,
    },
    /// List the routines of this project
    List,
    /// Remove a routine
    Rm {
        /// Its id
        id: String,
    },
    /// Run a routine now, as a background session
    Run {
        /// Its id
        id: String,
    },
}

impl ScheduleArgs {
    /// Returns the exit code.
    pub async fn run(
        &self,
        dirs: &Dirs,
        project: &Path,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> i32 {
        if let Some(host) = &self.host {
            return match self.remote(dirs, host).await {
                Ok(text) => {
                    let _ = write!(out, "{text}");
                    0
                }
                Err(message) => {
                    let _ = writeln!(err, "tmrw schedule: {message}");
                    1
                }
            };
        }
        let mut scheduler = Scheduler::new("cli", project, TimeZone::system(), Jitter::default());
        match self.act(&mut scheduler, out) {
            Ok(()) => 0,
            Err(message) => {
                let _ = writeln!(err, "tmrw schedule: {message}");
                1
            }
        }
    }

    /// The call to the daemon of `host` that this action stands for, and its answer as text.
    async fn remote(&self, dirs: &Dirs, host: &str) -> Result<String, String> {
        let root = self.project.clone().unwrap_or_else(|| "~".to_owned());
        let mut params = json!({ "root": root });
        match &self.action {
            Action::Add { cron, prompt, once } => {
                params["op"] = "add".into();
                params["cron"] = cron.as_str().into();
                params["prompt"] = prompt.join(" ").into();
                params["recurring"] = (!once).into();
            }
            Action::List => params["op"] = "list".into(),
            Action::Rm { id } => {
                params["op"] = "rm".into();
                params["id"] = id.as_str().into();
            }
            Action::Run { id } => {
                params["op"] = "run".into();
                params["id"] = id.as_str().into();
            }
        }
        let mut client = Ssh::from_config(dirs)
            .client(host)
            .map_err(|error| error.to_string())?;
        let answer = client
            .call(protocol::ROUTINE, params)
            .await
            .map_err(|error| error.to_string())?;
        let mut text = String::new();
        if let Some(jobs) = answer.as_array() {
            for job in jobs {
                let kind = if job["recurring"] == true {
                    "recurring"
                } else {
                    "once"
                };
                let first = job["prompt"].as_str().unwrap_or_default().lines().next();
                text.push_str(&format!(
                    "{}\t{}\t{kind}\t{}\n",
                    job["id"].as_str().unwrap_or_default(),
                    job["cron"].as_str().unwrap_or_default(),
                    first.unwrap_or_default()
                ));
            }
        } else if let Some(id) = answer["id"].as_str() {
            text = format!("{id} {}\n", answer["cron"].as_str().unwrap_or_default());
        }
        Ok(text)
    }

    fn act(&self, scheduler: &mut Scheduler, out: &mut dyn Write) -> Result<(), String> {
        let refuse = |refusal: tmrw_schedule::Refusal| refusal.message();
        match &self.action {
            Action::Add { cron, prompt, once } => {
                let job = scheduler
                    .create(cron, &prompt.join(" "), !once, true)
                    .map_err(refuse)?;
                let _ = writeln!(out, "{} {}", job.id(), job.cron().human());
            }
            Action::List => {
                for job in scheduler.list().map_err(refuse)? {
                    let kind = if job.recurring() { "recurring" } else { "once" };
                    let _ = writeln!(
                        out,
                        "{}\t{}\t{kind}\t{}",
                        job.id(),
                        job.cron().human(),
                        job.prompt().lines().next().unwrap_or_default()
                    );
                }
            }
            Action::Rm { id } => scheduler.delete(id).map_err(refuse)?,
            Action::Run { id } => {
                let jobs = scheduler.list().map_err(refuse)?;
                let job = jobs
                    .iter()
                    .find(|job| job.id() == id)
                    .ok_or_else(|| format!("no routine {id}"))?;
                let exe = std::env::current_exe().map_err(|error| error.to_string())?;
                let status = Command::new(exe)
                    .args(["--bg", job.prompt()])
                    .status()
                    .map_err(|error| error.to_string())?;
                if !status.success() {
                    return Err(format!("the session did not start ({status})"));
                }
            }
        }
        Ok(())
    }
}

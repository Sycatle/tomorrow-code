//! `tmrw serve --stdio`: the core's protocol ([`tmrw_core::rpc`]) on stdin and stdout, one JSON
//! message per line. The session starts as in `-p`; the client drives it with `command` requests
//! and reads its `event` notifications.

use std::sync::Arc;

use clap::Args;
use tmrw_core::rpc::Rpc;
use tmrw_provider::Provider;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::headless::Env;
use crate::options::RunOptions;
use crate::session::{Audience, Harness, SessionPlan, Started, Startup};

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Speak the protocol on stdin and stdout
    #[arg(long, conflicts_with = "http", required_unless_present = "http")]
    stdio: bool,
    /// Serve the HTTP API (`/api/v1`) of the daemon on 127.0.0.1 in the foreground, with its token
    #[arg(long)]
    http: bool,
}

impl ServeArgs {
    pub fn http(&self) -> bool {
        self.http
    }
}

/// Runs the session until the client closes stdin; returns the exit code.
pub async fn run(options: &RunOptions, mut env: Env, provider: Arc<dyn Provider>) -> i32 {
    env.trust = crate::trust::Folder::new(&env.cwd, &env.vars).headless();
    let plan = match SessionPlan::resolve(options, &env) {
        Ok(plan) => plan,
        Err(message) => return fail(&message),
    };
    let started = Harness::start(
        options,
        env,
        plan,
        provider,
        Audience::Headless,
        Startup::Settled,
    )
    .await;
    let Started {
        harness,
        connection,
        ..
    } = match started {
        Ok(started) => started,
        Err(failure) => return fail(&failure.message),
    };
    let (commands, mut events) = (connection.commands, connection.events);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    let mut rpc = Rpc::new();
    let code = loop {
        let line = tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let received = rpc.receive(&line);
                    if let Some(command) = received.command
                        && commands.send(command).await.is_err()
                    {
                        break 1;
                    }
                    received.reply
                }
                _ => break 0,
            },
            event = events.recv() => match event {
                Some(event) => Some(Rpc::notification(&event)),
                None => break 0,
            },
            _ = tokio::signal::ctrl_c() => break 130,
        };
        if let Some(line) = line
            && (out.write_all(line.as_bytes()).await.is_err()
                || out.write_all(b"\n").await.is_err()
                || out.flush().await.is_err())
        {
            break 1;
        }
    };
    harness.shutdown(crate::session::Ending::Other).await;
    code
}

fn fail(message: &str) -> i32 {
    eprintln!("Error: {message}");
    1
}

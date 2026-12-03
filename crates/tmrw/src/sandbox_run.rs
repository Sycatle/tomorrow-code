//! `tmrw sandbox <cmd>`: one command in the sandbox, as `codex sandbox`.

use std::path::PathBuf;

use tmrw_sandbox::{Config, Sandbox};

use crate::cli::SandboxArgs;

/// Runs the command in the mode asked for and returns its exit code.
pub async fn run(args: &SandboxArgs) -> Result<u8, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let script = args
        .command
        .iter()
        .map(|word| format!("'{}'", word.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ");
    if args.mode == crate::cli::SandboxRun::DangerFullAccess {
        let status = tokio::process::Command::new("bash")
            .args(["-c", &script])
            .status()
            .await
            .map_err(|error| error.to_string())?;
        return Ok(status.code().unwrap_or(1) as u8);
    }
    let roots: Vec<PathBuf> = args.add_dir.iter().map(|dir| cwd.join(dir)).collect();
    let mut config = Config::new(cwd, std::sync::Arc::new(Closed))
        .and_then(|config| config.write_roots(&roots))
        .map_err(|error| error.to_string())?;
    if args.mode == crate::cli::SandboxRun::ReadOnly {
        config = config.read_only();
    }
    if args.network {
        config = config.open_network();
    }
    let sandbox = Sandbox::new(config).map_err(|unavailable| unavailable.0)?;
    let (mut command, run) = sandbox
        .wrap(&script)
        .await
        .map_err(|error| error.to_string())?;
    let status = command.status().await.map_err(|error| error.to_string())?;
    for blocked in run.finish() {
        eprintln!("blocked: {}:{}", blocked.host, blocked.port);
    }
    Ok(status.code().unwrap_or(1) as u8)
}

/// The gate `Config::new` needs; `--network` replaces it.
struct Closed;

impl tmrw_sandbox::Gate for Closed {
    fn check<'a>(&'a self, host: &'a str, port: u16) -> tmrw_sandbox::Checking<'a> {
        Box::pin(std::future::ready(tmrw_sandbox::Verdict::Deny(format!(
            "{host}:{port}: the network is closed (use --network)"
        ))))
    }
}

use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use tmrw::accounts;
use tmrw::cli::{Cli, Command};
use tmrw::headless::{self, Env};
use tmrw_provider::{AccountRegistry, AnthropicConfig, AnthropicProvider};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    // The sandbox runs this binary inside itself, as its helper.
    if let Some(code) = tmrw_sandbox::run_helper() {
        return ExitCode::from(code);
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // Claude Code exits 1 on a usage error where clap exits 2; help and version stay 0.
            let code = u8::from(error.use_stderr());
            let _ = error.print();
            return ExitCode::from(code);
        }
    };
    match cli.command {
        Some(Command::Login {
            api_key,
            provider: _,
            account: Some(name),
        }) => login_account(&name, api_key).await,
        Some(Command::Login {
            api_key,
            provider: _,
            account: None,
        }) => login(api_key).await,
        Some(Command::Auth(command)) => {
            let code = accounts::run(
                command,
                &accounts::Paths::from_env(),
                &mut io::stdout(),
                &mut io::stderr(),
            )
            .await;
            ExitCode::from(code as u8)
        }
        Some(Command::Bench(args)) => tmrw::bench::run(*args),
        Some(Command::Mcp(command)) => {
            let settings = tmrw_mcp::Settings::new(
                std::env::current_dir().unwrap_or_default(),
                std::env::vars().collect(),
            );
            let code = tmrw_mcp::run(
                command.into_command(),
                settings,
                &mut io::stdout(),
                &mut io::stderr(),
            )
            .await
            .unwrap_or(1);
            ExitCode::from(code as u8)
        }
        None if cli.print => {
            let stdin = match cli.prompt {
                None if !io::stdin().is_terminal() => {
                    let mut input = String::new();
                    io::stdin().read_to_string(&mut input).ok().map(|_| input)
                }
                _ => None,
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            let plan =
                match accounts::plan(cli.account.as_deref(), &cwd, &accounts::Paths::from_env()) {
                    Ok(plan) => plan,
                    Err(message) => {
                        eprintln!("Error: {message}");
                        return ExitCode::FAILURE;
                    }
                };
            let env = Env {
                cwd,
                journal: tmrw_config::journal_path(),
                stdin,
                vars: std::env::vars().collect(),
                account: plan.as_ref().map(|plan| plan.chain[0].name.clone()),
            };
            let provider = AnthropicProvider::with_config(AnthropicConfig {
                accounts: plan,
                ..AnthropicConfig::default()
            });
            let code = headless::run(
                &cli,
                env,
                Arc::new(provider),
                &mut io::stdout(),
                &mut io::stderr(),
            )
            .await;
            ExitCode::from(code as u8)
        }
        None => {
            println!("tmrw {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
    }
}

async fn login(api_key: bool) -> ExitCode {
    let result = if api_key {
        // Explicit opt-in to per-token API billing; the key is read from stdin.
        tmrw_provider::login_api_key(|| {
            eprint!("Anthropic API key: ");
            io::stderr().flush()?;
            let mut key = String::new();
            io::stdin().read_line(&mut key)?;
            Ok(key)
        })
    } else {
        tmrw_provider::login(|url| {
            println!("Open this URL in your browser and authorize access:\n\n{url}\n");
            print!("Paste the code shown by the browser: ");
            io::stdout().flush()?;
            let mut code = String::new();
            io::stdin().read_line(&mut code)?;
            Ok(code)
        })
        .await
    };
    match result {
        Ok(()) => {
            println!("Logged in.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Login failed: {}", error.message);
            ExitCode::FAILURE
        }
    }
}

/// `tmrw login --account <name>`: the login becomes a named account with tokens of its own.
async fn login_account(name: &str, api_key: bool) -> ExitCode {
    let registry = AccountRegistry::new(tmrw_config::accounts_path());
    let accounts_dir = tmrw_config::accounts_dir();
    let result = if api_key {
        tmrw_provider::login_account_api_key(&registry, &accounts_dir, name, || {
            eprint!("Anthropic API key: ");
            io::stderr().flush()?;
            let mut key = String::new();
            io::stdin().read_line(&mut key)?;
            Ok(key)
        })
        .await
    } else {
        tmrw_provider::login_account_default(&registry, &accounts_dir, name, |url| {
            println!("Open this URL in your browser and authorize access:\n\n{url}\n");
            print!("Paste the code shown by the browser: ");
            io::stdout().flush()?;
            let mut code = String::new();
            io::stdin().read_line(&mut code)?;
            Ok(code)
        })
        .await
    };
    match result {
        Ok(account) => {
            println!("Logged in as account '{}'.", account.name);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Login failed: {}", error.message);
            ExitCode::FAILURE
        }
    }
}

use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use tmrw::accounts;
use tmrw::cli::{Cli, Command, LoginProvider};
use tmrw::headless::{self, Env};
use tmrw_provider::{
    AccountRegistry, AnthropicConfig, AnthropicProvider, OPENAI, OpenAiConfig, OpenAiProvider,
    Provider,
};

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
        // The ChatGPT sign-in flow is not implemented: a ChatGPT login is imported from Codex CLI,
        // and an API key is stored in an account of its own.
        Some(Command::Login {
            provider: LoginProvider::Openai,
            api_key,
            account,
        }) if !api_key || account.is_none() => {
            eprintln!(
                "Login failed: tmrw cannot sign in to ChatGPT yet. Import the login of Codex CLI \
                 with `tmrw auth import --source codex`, or store an API key with \
                 `tmrw login --provider openai --api-key --account <name>`."
            );
            ExitCode::FAILURE
        }
        Some(Command::Login {
            api_key,
            provider,
            account: Some(name),
        }) => login_account(provider, &name, api_key).await,
        Some(Command::Login {
            api_key,
            account: None,
            ..
        }) => login(api_key).await,
        Some(Command::Auth(args)) => {
            let code = accounts::run(
                args,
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
            // The model decides the provider, unless `--provider` says otherwise.
            let provider = cli.provider.map_or_else(
                || {
                    tmrw_provider::route(
                        &cli.model.clone().unwrap_or_else(tmrw_config::default_model),
                    )
                },
                LoginProvider::name,
            );
            let plan = match accounts::plan(
                provider,
                cli.account.as_deref(),
                &cwd,
                &accounts::Paths::from_env(),
            ) {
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
            let provider: Arc<dyn Provider> = match provider == OPENAI {
                true => Arc::new(OpenAiProvider::with_config(OpenAiConfig {
                    accounts: plan,
                    ..OpenAiConfig::default()
                })),
                false => Arc::new(AnthropicProvider::with_config(AnthropicConfig {
                    accounts: plan,
                    ..AnthropicConfig::default()
                })),
            };
            let code =
                headless::run(&cli, env, provider, &mut io::stdout(), &mut io::stderr()).await;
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
async fn login_account(provider: LoginProvider, name: &str, api_key: bool) -> ExitCode {
    let registry = AccountRegistry::new(tmrw_config::accounts_path());
    let accounts_dir = tmrw_config::accounts_dir();
    let result = if api_key {
        tmrw_provider::login_account_api_key_for(
            &registry,
            provider.name(),
            &accounts_dir,
            name,
            || {
                eprint!("{} API key: ", provider.name());
                io::stderr().flush()?;
                let mut key = String::new();
                io::stdin().read_line(&mut key)?;
                Ok(key)
            },
        )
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

use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use tmrw::accounts;
use tmrw::cli::{Cli, Command, LoginProvider};
use tmrw::headless::{self, Env};
use tmrw_provider::{
    AccountRegistry, AnthropicConfig, AnthropicProvider, COMPAT, CompatConfig, CompatProvider,
    GEMINI, GeminiConfig, GeminiProvider, OPENAI, OpenAiConfig, OpenAiProvider, Provider,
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
        // The ChatGPT and Google sign-in flows are not implemented: such a login is imported from
        // Codex CLI or Gemini CLI, and an API key is stored in an account of its own.
        Some(Command::Login {
            provider: provider @ (LoginProvider::Openai | LoginProvider::Gemini),
            api_key,
            account,
        }) if !api_key || account.is_none() => {
            let (service, cli, source) = match provider {
                LoginProvider::Gemini => ("Google", "Gemini CLI", "gemini-cli"),
                _ => ("ChatGPT", "Codex CLI", "codex"),
            };
            eprintln!(
                "Login failed: tmrw cannot sign in to {service} yet. Import the login of {cli} \
                 with `tmrw auth import --source {source}`, or store an API key with \
                 `tmrw login --provider {} --api-key --account <name>`.",
                provider.name(),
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
            let model = cli.model_name();
            // The model decides the provider, unless `--provider` says otherwise.
            let provider = cli
                .provider
                .map_or_else(|| tmrw_provider::route(&model), LoginProvider::name);
            let mut local = false;
            let (plan, provider): (_, Arc<dyn Provider>) = match provider {
                COMPAT => {
                    let compat = match compat(&cwd, &model) {
                        Ok((compat, is_local)) => {
                            local = is_local;
                            compat
                        }
                        Err(message) => {
                            eprintln!("Error: {message}");
                            return ExitCode::FAILURE;
                        }
                    };
                    warn_about_ollama(&compat, &model).await;
                    (None, Arc::new(compat))
                }
                name => {
                    let plan = match accounts::plan(
                        name,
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
                    let account = plan.as_ref().map(|plan| plan.chain[0].name.clone());
                    let provider: Arc<dyn Provider> = match name {
                        OPENAI => Arc::new(OpenAiProvider::with_config(OpenAiConfig {
                            accounts: plan,
                            ..OpenAiConfig::default()
                        })),
                        GEMINI => Arc::new(GeminiProvider::with_config(GeminiConfig {
                            accounts: plan,
                            ..GeminiConfig::default()
                        })),
                        _ => Arc::new(AnthropicProvider::with_config(AnthropicConfig {
                            accounts: plan,
                            ..AnthropicConfig::default()
                        })),
                    };
                    (account, provider)
                }
            };
            let env = Env {
                cwd,
                journal: tmrw_config::journal_path(),
                stdin,
                vars: std::env::vars().collect(),
                account: plan,
                local,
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

/// The provider of the named endpoints: the presets, overridden by those of `tmrw.jsonc`. `local`
/// tells whether the endpoint of `model` is a local server.
fn compat(cwd: &std::path::Path, model: &str) -> Result<(CompatProvider, bool), String> {
    let endpoints =
        tmrw_provider::endpoints(&tmrw_config::endpoints(cwd, &tmrw_config::config_dir())?)?;
    let local = tmrw_provider::split_endpoint(model)
        .and_then(|(name, _)| endpoints.iter().find(|endpoint| endpoint.name == name))
        .is_some_and(|endpoint| endpoint.local);
    let provider = CompatProvider::with_config(CompatConfig {
        endpoints,
        env: std::env::vars().collect(),
    });
    Ok((provider, local))
}

/// What Ollama says about the model, when it answers: a model without tool support cannot work as
/// an agent, and the default context of Ollama is much smaller than what the model holds.
async fn warn_about_ollama(provider: &CompatProvider, model: &str) {
    let Some(probed) = provider.probe(model).await else {
        return;
    };
    if probed.tools == Some(false) {
        eprintln!("Warning: {model} does not report tool support: it cannot call the tools.");
    }
    if !probed.num_ctx_set {
        eprintln!(
            "Warning: {model} sets no num_ctx: Ollama serves it with its default context \
             (4096 tokens unless OLLAMA_CONTEXT_LENGTH is set), which a coding session fills quickly."
        );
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

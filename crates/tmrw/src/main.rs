use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use clap::Parser;
use tmrw::accounts;
use tmrw::cli::{Cli, Command, InputFormat, LoginProvider, SessionCommand};
use tmrw::debug_log::{DebugFilter, DebugLog};
use tmrw::headless::{self, Env, Stdin};
use tmrw::interactive;
use tmrw::login::LoginSettings;
use tmrw::options::{Discovery, RunOptions};
use tmrw::session::Preflight;
use tmrw::{doctor, model_settings, settings};
use tmrw_config::{Probe, Schema, SettingsStore};
use tmrw_provider::{
    ANTHROPIC, AccountRegistry, AnthropicConfig, AnthropicProvider, COMPAT, CompatConfig,
    CompatProvider, FallbackProvider, GEMINI, GeminiConfig, GeminiProvider, OPENAI, OpenAiConfig,
    OpenAiProvider, Provider, RetryPolicy, RetryProvider,
};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Past this size at startup, `tmrw.log` becomes `tmrw.log.1`: two files at most.
const LOG_LIMIT: u64 = 8 << 20;

fn main() -> ExitCode {
    tmrw_provider::set_version(env!("TMRW_VERSION"));
    // The guardian of a background session's terminal: no runtime, no thread.
    if let Some(code) = tmrw::daemon::guard::run_if_requested() {
        return ExitCode::from(code);
    }
    // The sandbox runs this binary inside itself, as its helper: before any thread starts.
    if let Some(code) = tmrw_sandbox::run_helper() {
        return ExitCode::from(code);
    }
    // Sessions, tools and subagents spread over a few workers (the `workers` setting, which is the
    // cores from 2 to 4 unless set); heavy CPU goes to the blocking pool, so that one busy session
    // never stalls the others.
    let cwd = std::env::current_dir().unwrap_or_default();
    let workers =
        settings::startup_tuning(&cwd, tmrw_config::Dirs::from_env().ok().as_ref()).workers();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .expect("the tokio runtime starts");
    end_subagents_on_panic();
    runtime.spawn(end_subagents_on_signal());
    let code = runtime.block_on(run());
    // Before the runtime drops the runs still going: their ends are journaled, then the process
    // exits.
    tmrw_core::end_live_subagents(EXIT_JOURNAL_WAIT);
    code
}

/// How long the process waits, as it exits, for the journal to record the subagents it stops.
const EXIT_JOURNAL_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
/// How long a run has to end on its own after SIGTERM or SIGINT, once its subagents are journaled.
const SIGNAL_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// A panic of the main thread ends the process: the subagents still running are journaled first.
fn end_subagents_on_panic() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() == Some("main") {
            tmrw_core::end_live_subagents(EXIT_JOURNAL_WAIT);
        }
        previous(info);
    }));
}

/// SIGTERM and SIGINT journal the subagents still running, then leave the run its own way out;
/// one that does not take it is ended after [`SIGNAL_GRACE`].
async fn end_subagents_on_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut terminate), Ok(mut interrupt)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return;
    };
    let code = tokio::select! {
        _ = terminate.recv() => 128 + 15,
        _ = interrupt.recv() => 128 + 2,
    };
    let _ = tokio::task::spawn_blocking(|| tmrw_core::end_live_subagents(EXIT_JOURNAL_WAIT)).await;
    tokio::time::sleep(SIGNAL_GRACE).await;
    std::process::exit(code);
}

async fn run() -> ExitCode {
    let mut cli =
        match Cli::try_parse_from(tmrw::wrapper::argv_without_claude_path(std::env::args_os())) {
            Ok(cli) => cli,
            Err(error) => {
                // Claude Code exits 1 on a usage error where clap exits 2; help and version stay 0.
                let code = u8::from(error.use_stderr());
                let _ = error.print();
                return ExitCode::from(code);
            }
        };
    if cli.no_alt_screen {
        tmrw_tui::disable_alternate_screen();
    }
    init_logging();
    start_debug(&cli);
    if let Some(problem) =
        tmrw_provider::proxy_problem(io::stdin().is_terminal() || io::stdout().is_terminal())
    {
        eprintln!("Error: {problem}");
        return ExitCode::FAILURE;
    }
    match cli.command.take() {
        Some(Command::Logout { provider }) => match tmrw_provider::logout_native(provider.name()) {
            Ok(()) => {
                println!("Logged out of {}.", provider.name());
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Logout failed: {}", error.message);
                ExitCode::FAILURE
            }
        },
        Some(Command::Login {
            provider: LoginProvider::Openai,
            api_key: false,
            account: None,
            device_auth: true,
        }) => login_device().await,
        Some(Command::Login {
            device_auth: true, ..
        }) => {
            eprintln!(
                "Login failed: --device-auth is the ChatGPT login without an account name: `tmrw login --provider openai --device-auth`."
            );
            ExitCode::FAILURE
        }
        // The ChatGPT and Google logins are native and experimental, like the Gemini CLI one.
        Some(Command::Login {
            provider: provider @ (LoginProvider::Openai | LoginProvider::Gemini),
            api_key: false,
            account,
            ..
        }) => login_native(provider, account.as_deref()).await,
        Some(Command::Login {
            provider: provider @ (LoginProvider::Openai | LoginProvider::Gemini),
            api_key: true,
            account: None,
            ..
        }) => {
            eprintln!(
                "Login failed: an API key of {} is stored in a named account: \
                 `tmrw login --provider {0} --api-key --account <name>`.",
                provider.name(),
            );
            ExitCode::FAILURE
        }
        // `forceLoginMethod` is about the Claude login.
        Some(Command::Login {
            api_key,
            provider: LoginProvider::Anthropic,
            ..
        }) if login_refused(api_key) => ExitCode::FAILURE,
        Some(Command::Login {
            api_key,
            provider,
            account: Some(name),
            ..
        }) => login_account(provider, &name, api_key).await,
        Some(Command::Login {
            api_key,
            account: None,
            ..
        }) => login(api_key).await,
        Some(Command::Auth(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = accounts::run(
                args,
                &accounts::Paths::from_env(&dirs),
                &mut io::stdout(),
                &mut io::stderr(),
            )
            .await;
            ExitCode::from(code as u8)
        }
        Some(Command::Bench(args)) => tmrw::bench::run(*args),
        Some(Command::TeammatePane { journal, agent }) => {
            match tmrw::teammate_panes::follow(&journal, &agent, &mut io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Some(Command::Skill(tmrw::cli::SkillCommand::Eval(args))) => {
            tmrw::bench::skill_eval::run(*args)
        }
        Some(Command::Mcp(tmrw::cli::McpCommand::Serve {
            transport,
            port,
            result_format,
            debug,
            verbose,
        })) => {
            let args: Vec<String> = std::env::args().skip(1).collect();
            if transport == tmrw::cli::ServeTransport::Http
                && !tmrw::mcp_serve::transport_placed(&args)
            {
                eprintln!("{}", tmrw::mcp_serve::MISPLACED_TRANSPORT);
                return ExitCode::FAILURE;
            }
            let vars = tmrw_config::Env::from_process().into_vars();
            let serve = tmrw::mcp_serve::Serve {
                transport,
                port,
                result_format,
                verbose: verbose || debug,
            };
            match serve
                .run(std::env::current_dir().unwrap_or_default(), vars)
                .await
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("mcp serve: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Mcp(command)) => {
            let Some(command) = command.into_command() else {
                return ExitCode::FAILURE;
            };
            let settings = tmrw_mcp::Settings::new(
                std::env::current_dir().unwrap_or_default(),
                tmrw_config::Env::from_process().into_vars(),
            );
            let code = tmrw_mcp::run(command, settings, &mut io::stdout(), &mut io::stderr())
                .await
                .unwrap_or(1);
            ExitCode::from(code as u8)
        }
        Some(Command::Plugin(command)) => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let vars = tmrw_config::Env::from_process().into_vars();
            let Some(home) = tmrw::session::PluginHome::from_env(&cwd, &vars) else {
                eprintln!("✘ Neither HOME nor CLAUDE_CONFIG_DIR is set");
                return ExitCode::FAILURE;
            };
            let code = home.run(command, &mut io::stdout(), &mut io::stderr());
            ExitCode::from(code as u8)
        }
        Some(Command::Config(command)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            let machine = Probe::new(dirs.data()).full();
            let store =
                SettingsStore::open(Schema::builtin(), &cwd, dirs.config()).with_machine(machine);
            let store = match tmrw::projects::SessionGroup::of(dirs.data(), &cwd) {
                Some(group) => match group.folder() {
                    Some(folder) => store.in_group(folder),
                    None => store,
                },
                None => store,
            };
            let lang = store.lang(|var| std::env::var(var).ok());
            let code = settings::run(command, &store, lang, &mut io::stdout(), &mut io::stderr());
            ExitCode::from(code as u8)
        }
        Some(Command::Install { target }) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            ExitCode::from(
                tmrw::update::install(
                    target.as_deref(),
                    &dirs,
                    &mut io::stdout(),
                    &mut io::stderr(),
                )
                .await as u8,
            )
        }
        Some(Command::Update) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            ExitCode::from(
                tmrw::update::update(&dirs, &mut io::stdout(), &mut io::stderr()).await as u8,
            )
        }
        Some(Command::Uninstall { purge }) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code =
                tmrw::daemon::uninstall_leftovers(&dirs, &mut io::stdout(), &mut io::stderr());
            if code != 0 {
                return ExitCode::from(code as u8);
            }
            ExitCode::from(tmrw::update::uninstall(
                purge,
                &dirs,
                &mut io::stdout(),
                &mut io::stderr(),
            ) as u8)
        }
        Some(Command::Policy(tmrw::cli::PolicyCommand::Check {
            rules,
            pretty,
            command,
        })) => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let home = tmrw_config::Env::from_process().into_vars().remove("HOME");
            match tmrw::policy_check::run(&rules, &cwd, home.as_deref(), &command, pretty) {
                Ok(out) => {
                    println!("{out}");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Acp) => acp(cli, false).await,
        Some(Command::AppServer) => acp(cli, true).await,
        Some(Command::Models) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            let settings = model_settings::ModelSettings::read(&cwd, dirs.config());
            let default = Cli::parse_from(["tmrw"])
                .model_name_or(settings.default_model(), settings.oss_provider());
            match settings.list(&default, &mut io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Some(Command::Doctor { args }) if args.first().is_some_and(|word| word == "prompt") => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let vars = tmrw_config::Env::from_process().into_vars();
            let var = |name: &str| vars.get(name).filter(|value| !value.is_empty());
            let home = var("HOME").map(std::path::PathBuf::from);
            let claude_dir = var("CLAUDE_CONFIG_DIR")
                .map(std::path::PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(".claude")));
            let audit = tmrw::prompt_audit::PromptAudit::new(
                &cwd,
                home,
                claude_dir,
                args.get(1).map(String::as_str),
            );
            cli.print = true;
            cli.prompt = Some(audit.prompt());
            cli.tools = Some(
                tmrw::prompt_audit::TOOLS
                    .iter()
                    .map(|tool| (*tool).to_owned())
                    .collect(),
            );
            session(cli).await
        }
        Some(Command::Doctor { .. }) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            let code = doctor::run(&cwd, &dirs, &mut io::stdout(), &mut io::stderr());
            ExitCode::from(code as u8)
        }
        Some(Command::Export {
            session,
            format,
            output,
        }) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let exported = tmrw_store::Journal::open(dirs.journal())
                .map_err(|error| error.to_string())
                .and_then(|journal| {
                    journal
                        .export_session(&session)
                        .map_err(|error| error.to_string())
                })
                .and_then(|file| file.ok_or_else(|| format!("no session {session}")))
                .map(|file| match format {
                    tmrw::cli::ExportFormat::Jsonl => file.to_jsonl(),
                    tmrw::cli::ExportFormat::Md => file.to_markdown(),
                })
                .and_then(|text| match output {
                    Some(path) => std::fs::write(path, text).map_err(|error| error.to_string()),
                    None => {
                        print!("{text}");
                        Ok(())
                    }
                });
            match exported {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Import {
            session: Some(path),
            ..
        }) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let imported = std::fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|text| tmrw_store::SessionFile::from_jsonl(&text))
                .and_then(|file| {
                    let journal = tmrw_store::Journal::open(dirs.journal())
                        .map_err(|error| error.to_string())?;
                    let new = journal
                        .import_session(&file)
                        .map_err(|error| error.to_string())?;
                    Ok((file.id, new))
                });
            match imported {
                Ok((id, new)) => {
                    println!(
                        "{} {id}",
                        if new {
                            "Imported as"
                        } else {
                            "Already imported as"
                        }
                    );
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("Error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Import {
            sources, dry_run, ..
        }) => {
            let cwd = std::env::current_dir().unwrap_or_default();
            let vars = tmrw_config::Env::from_process().into_vars();
            let Some(importer) = tmrw::import::Importer::new(&cwd, &vars) else {
                eprintln!("Error: HOME is not set");
                return ExitCode::FAILURE;
            };
            let args = sources
                .iter()
                .map(|source| format!("{source:?}").to_lowercase())
                .chain(dry_run.then(|| "--dry-run".to_owned()))
                .collect::<Vec<_>>()
                .join(" ");
            let (text, failed) = importer.command(&args);
            print!("{text}");
            ExitCode::from(u8::from(failed))
        }
        Some(Command::Audit(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = args.run(&dirs.journal(), &mut io::stdout(), &mut io::stderr());
            ExitCode::from(code as u8)
        }
        Some(Command::Apply(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            let code = match &args.host {
                Some(host) => {
                    let ssh = tmrw::remote::Ssh::from_config(&dirs);
                    args.run_remote(&ssh, host, &cwd, &mut io::stdout(), &mut io::stderr())
                        .await
                }
                None => args.run(&cwd, &dirs.journal(), &mut io::stdout(), &mut io::stderr()),
            };
            ExitCode::from(code as u8)
        }
        Some(Command::Trigger(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            ExitCode::from(args.run(&dirs, &cwd, &mut io::stderr()).await as u8)
        }
        Some(Command::Schedule(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            ExitCode::from(
                args.run(&dirs, &cwd, &mut io::stdout(), &mut io::stderr())
                    .await as u8,
            )
        }
        Some(Command::Queue(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let directory = tmrw::peers::PeerHost::directory(&dirs);
            ExitCode::from(args.run(&directory, &mut io::stderr()).await as u8)
        }
        Some(Command::Daemon(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = tmrw::daemon::run(args, &dirs, &mut io::stdout(), &mut io::stderr()).await;
            ExitCode::from(code as u8)
        }
        Some(Command::Project(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = args.run(&dirs, &mut io::stdout(), &mut io::stderr());
            ExitCode::from(code as u8)
        }
        Some(Command::Group(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = args.run(&dirs, &mut io::stdout(), &mut io::stderr());
            ExitCode::from(code as u8)
        }
        Some(Command::Remote(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = args.run(&dirs, &mut io::stdout(), &mut io::stderr()).await;
            ExitCode::from(code as u8)
        }
        Some(Command::Teleport(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = tmrw::teleport::run(
                &dirs,
                tmrw::teleport::Way::Send,
                Some(&args.host),
                args.session.as_deref(),
                &mut io::stdout(),
                &mut io::stderr(),
            )
            .await;
            ExitCode::from(code as u8)
        }
        Some(Command::Worker(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = args.run(&dirs, &mut io::stdout(), &mut io::stderr()).await;
            ExitCode::from(code as u8)
        }
        Some(Command::Api {
            command: tmrw::cli::ApiCommand::Openapi,
        }) => {
            println!("{}", tmrw_web::openapi());
            ExitCode::SUCCESS
        }
        Some(Command::Docs {
            command: tmrw::cli::DocsCommand::Reference { out },
        }) => {
            let written = std::fs::create_dir_all(&out).and_then(|()| {
                tmrw::reference::pages()
                    .into_iter()
                    .try_for_each(|(name, page)| std::fs::write(out.join(name), page))
            });
            match written {
                Ok(()) => {
                    println!("Wrote the reference to {}", out.display());
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("tmrw docs reference: {}: {error}", out.display());
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Web(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            if args.pairs() {
                let paths = tmrw::daemon::DaemonPaths::from_dirs(&dirs, None);
                if let Err(error) = tmrw::daemon::ensure(&paths, false).await {
                    eprintln!("tmrw web: cannot start the daemon: {error}");
                    return ExitCode::FAILURE;
                }
            }
            let code = args
                .run(dirs.data(), &mut io::stdout(), &mut io::stderr())
                .await;
            ExitCode::from(code as u8)
        }
        Some(Command::Github(args)) => {
            let project = std::env::current_dir().unwrap_or_default();
            let code = args.run(&project, &mut io::stdout(), &mut io::stderr());
            ExitCode::from(code as u8)
        }
        Some(Command::Pr(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = args.run(&dirs.journal(), &mut io::stderr());
            ExitCode::from(code as u8)
        }
        Some(Command::Desktop(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = args.run(&dirs, &mut io::stdout(), &mut io::stderr()).await;
            ExitCode::from(code as u8)
        }
        Some(Command::Attach(args)) => {
            daemon_command(|dirs, paths| async move {
                let paths = paths.over(&dirs, args.remote.as_deref());
                tmrw::daemon::attach::run(&paths, args, &mut io::stdout(), &mut io::stderr()).await
            })
            .await
        }
        Some(Command::Logs(args)) => {
            daemon_command(|_, paths| async move {
                tmrw::daemon::sessions::logs(&paths, args, &mut io::stdout(), &mut io::stderr())
                    .await
            })
            .await
        }
        Some(Command::Stop(args)) => {
            daemon_command(|_, paths| async move {
                tmrw::daemon::sessions::stop(&paths, args, &mut io::stdout(), &mut io::stderr())
                    .await
            })
            .await
        }
        Some(Command::Rm(args)) => {
            daemon_command(|_, paths| async move {
                tmrw::daemon::sessions::remove(&paths, args, &mut io::stdout(), &mut io::stderr())
                    .await
            })
            .await
        }
        Some(Command::Batch(args)) => {
            daemon_command(|_, paths| async move {
                tmrw::daemon::batch::run(&paths, args, &mut io::stdout(), &mut io::stderr()).await
            })
            .await
        }
        Some(Command::Workflow(args)) if args.bg => {
            daemon_command(|_, paths| async move {
                tmrw::daemon::sessions::spawn_command(
                    &paths,
                    &format!("workflow {}", args.script),
                    args.foreground(),
                    &mut io::stdout(),
                    &mut io::stderr(),
                )
                .await
            })
            .await
        }
        Some(Command::Workflow(args)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let code = args.run(&dirs, &mut io::stdout(), &mut io::stderr()).await;
            ExitCode::from(code as u8)
        }
        Some(Command::Respawn(args)) => {
            daemon_command(|_, paths| async move {
                tmrw::daemon::sessions::respawn(&paths, args, &mut io::stdout(), &mut io::stderr())
                    .await
            })
            .await
        }
        Some(Command::Agents(args)) => {
            daemon_command(|dirs, paths| async move {
                let paths = paths.over(&dirs, args.remote.as_deref());
                tmrw::daemon::sessions::agents(&paths, &dirs, args, &mut io::stdout()).await
            })
            .await
        }
        Some(Command::Sandbox(args)) => match tmrw::sandbox_run::run(&args).await {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                eprintln!("Error: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Serve(args)) if args.http() => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            ExitCode::from(tmrw::daemon::serve_http(&dirs, &mut io::stderr()).await as u8)
        }
        Some(Command::Serve(_)) => serve(cli).await,
        Some(Command::Exec(args)) => session(cli.exec(args)).await,
        Some(Command::Debug(command)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            match tmrw::debug::Debug::new(cwd, dirs).run(&command, &mut io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(
            command @ (Command::Session(_) | Command::Archive { .. } | Command::Unarchive { .. }),
        ) => {
            let command = match command {
                Command::Session(command) => command,
                Command::Archive { session } => SessionCommand::Archive { session },
                Command::Unarchive { session } => SessionCommand::Unarchive { session },
                _ => return ExitCode::FAILURE,
            };
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            match tmrw::session_cli::run(&command, &cwd, &dirs.journal(), &mut io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Db(command)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            match tmrw::session_cli::run_db(&command, &dirs.journal(), &mut io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(command @ (Command::Usage(_) | Command::Stats(_))) => {
            let (Command::Usage(args) | Command::Stats(args)) = &command else {
                return ExitCode::FAILURE;
            };
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let stats_only = matches!(command, Command::Stats(_));
            match tmrw::usage_cli::run(args, stats_only, &dirs.journal(), &mut io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Agent(command)) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let cwd = std::env::current_dir().unwrap_or_default();
            let catalogue = tmrw::agent_cli::AgentCatalogue::new(cwd, dirs.config());
            match catalogue.run(&command, &mut io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::AutoMode(command)) => {
            let Some(settings) = tmrw::auto_mode_cli::AutoModeSettings::new() else {
                eprintln!("Error: no home directory");
                return ExitCode::FAILURE;
            };
            match settings.run(&command, &mut io::stdout()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("Error: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Some(Command::Auto(args)) => match tmrw::auto_cli::Auto::new(&args).run().await {
            Ok(stop) => {
                eprintln!("auto: stopped ({stop:?})");
                if stop == tmrw::auto_cli::Stop::Failed {
                    ExitCode::FAILURE
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(error) => {
                eprintln!("Error: {error}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Run(args)) => session(cli.run(args)).await,
        Some(Command::Review(args)) => session(cli.review(&args)).await,
        Some(Command::Resume(args)) => session(cli.resume_with(args)).await,
        Some(Command::Fork(args)) => session(cli.fork_with(args)).await,
        Some(Command::Completion { shell }) => match Cli::completion(shell, &mut io::stdout()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
        None if cli.desktop => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let args = tmrw::desktop::DesktopArgs::default();
            let code = args.run(&dirs, &mut io::stdout(), &mut io::stderr()).await;
            ExitCode::from(code as u8)
        }
        None if cli.bg => {
            daemon_command(|_, paths| async move {
                tmrw::daemon::sessions::background(
                    &cli,
                    &paths,
                    &mut io::stdout(),
                    &mut io::stderr(),
                )
                .await
            })
            .await
        }
        None if cli.host.as_deref().is_some_and(|host| host != tmrw::projects::LOCAL) => {
            daemon_command(|dirs, paths| async move {
                tmrw::daemon::sessions::on_host(
                    &cli,
                    &dirs,
                    &paths,
                    &mut io::stdout(),
                    &mut io::stderr(),
                )
                .await
            })
            .await
        }
        None => session(cli).await,
    }
}

/// Runs a command of the daemon's sessions with the folders of tmrw and the daemon's paths.
async fn daemon_command<F, Fut>(command: F) -> ExitCode
where
    F: FnOnce(tmrw_config::Dirs, tmrw::daemon::DaemonPaths) -> Fut,
    Fut: std::future::Future<Output = i32>,
{
    let Some(dirs) = dirs() else {
        return ExitCode::FAILURE;
    };
    let paths = tmrw::daemon::DaemonPaths::from_dirs(&dirs, None);
    ExitCode::from(command(dirs, paths).await as u8)
}

/// A session: `-p`, or the terminal client.
async fn session(cli: Cli) -> ExitCode {
    if let Some(id) = cli.teleport.as_deref() {
        if cli.resume.is_some() || cli.continue_session || cli.session_id.is_some() {
            eprintln!(
                "Error: --teleport cannot be combined with --resume, --continue, or --session-id"
            );
            return ExitCode::FAILURE;
        }
        let Some(dirs) = dirs() else {
            return ExitCode::FAILURE;
        };
        let code = tmrw::teleport::run(
            &dirs,
            tmrw::teleport::Way::Bring,
            cli.remote.as_deref(),
            Some(id),
            &mut io::stdout(),
            &mut io::stderr(),
        )
        .await;
        return ExitCode::from(code as u8);
    }
    if let Some(id) = cli.resume.as_deref().filter(|id| !id.is_empty())
        && let Some(dirs) = tmrw_config::Dirs::from_env().ok()
    {
        if let Some(message) = tmrw::teleport::frozen(&dirs, id) {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
        let paths = tmrw::daemon::DaemonPaths::from_dirs(&dirs, None);
        if let Some(message) = tmrw::daemon::sessions::running_in_background(&paths, id).await {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    }
    // `-C/--cd`: the session starts there, as if launched in it.
    if let Some(dir) = &cli.cd
        && let Err(error) = std::env::set_current_dir(dir)
    {
        eprintln!("Error: cannot change to {}: {error}", dir.display());
        return ExitCode::FAILURE;
    }
    // `-w/--worktree [name]`: the session works in a git worktree of its own, `--tmux` in a tmux
    // session opened there.
    let Some(name) = cli.worktree.clone() else {
        return session_here(cli).await;
    };
    let launch = std::env::current_dir().unwrap_or_default();
    let worktree = match tmrw::session::LaunchWorktree::open(&launch, &name).await {
        Ok(worktree) => worktree,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(mode) = cli
        .tmux
        .as_deref()
        .filter(|mode| !matches!(*mode, "" | "classic"))
    {
        eprintln!("Error: --tmux takes no value or `classic`, not `{mode}`");
        return ExitCode::FAILURE;
    }
    if cli.tmux.is_some() {
        return in_tmux(&worktree, cli.worktree.as_deref(), cli.tmux.as_deref());
    }
    if let Err(error) = std::env::set_current_dir(worktree.path()) {
        eprintln!(
            "Error: cannot change to {}: {error}",
            worktree.path().display()
        );
        return ExitCode::FAILURE;
    }
    let code = session_here(cli).await;
    eprintln!("{}", worktree.close().await);
    code
}

/// `--tmux`: tmrw runs again in the worktree, in a new tmux session (a new window when already in
/// tmux), with the same arguments but `-C`, `--tmux` and the worktree's, which names it.
fn in_tmux(
    worktree: &tmrw::session::LaunchWorktree,
    given: Option<&str>,
    mode: Option<&str>,
) -> ExitCode {
    let mut args = Vec::new();
    let mut words = std::env::args().skip(1).peekable();
    while let Some(word) = words.next() {
        let value = match word.as_str() {
            "--tmux" => mode,
            "-w" | "--worktree" => given,
            "-C" | "--cd" => {
                words.next();
                continue;
            }
            _ if word.starts_with("--tmux=")
                || word.starts_with("--worktree=")
                || word.starts_with("--cd=")
                || (word.starts_with("-w") || word.starts_with("-C"))
                    && !word.starts_with("--") =>
            {
                continue;
            }
            _ => {
                args.push(word);
                continue;
            }
        };
        if let Some(value) = value.filter(|value| !value.is_empty())
            && words.peek().is_some_and(|next| next == value)
        {
            words.next();
        }
    }
    args.push(format!("--worktree={}", worktree.name()));
    let exe = std::env::current_exe().unwrap_or_else(|_| "tmrw".into());
    let session = format!("worktree-{}", worktree.name()).replace(['.', ':', '/'], "_");
    let mut tmux = std::process::Command::new("tmux");
    match std::env::var_os("TMUX").is_some() {
        true => tmux.args(["new-window", "-n", &session]),
        // In iTerm2 `--tmux` opens native panes (tmux control mode); `--tmux=classic` keeps plain tmux.
        false
            if mode != Some("classic")
                && std::env::var("TERM_PROGRAM").is_ok_and(|term| term == "iTerm.app") =>
        {
            tmux.args(["-CC", "new-session", "-s", &session])
        }
        false => tmux.args(["new-session", "-s", &session]),
    };
    tmux.arg("-c").arg(worktree.path()).arg(exe).args(args);
    match tmux.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("Error: cannot run tmux: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `tmrw acp`: the sessions of this process, opened by an ACP client on stdio.
async fn acp(cli: Cli, json_rpc: bool) -> ExitCode {
    let options = match RunOptions::from_cli(cli) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let (env, provider, _) = match wire(&options, None) {
        Ok(wired) => wired,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let launch = Arc::new(tmrw::acp::agent::Local::new(options, env, provider));
    let served = match json_rpc {
        true => tmrw::app_server::AppServer::serve(launch, tmrw::app_server::StdioTransport::new())
            .await
            .map_err(|error| error.to_string()),
        false => tmrw::acp::agent::serve(launch)
            .await
            .map_err(|error| error.to_string()),
    };
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn session_here(cli: Cli) -> ExitCode {
    let options = match RunOptions::from_cli(cli) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    // `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` needs bubblewrap, and makes tmrw non-dumpable.
    match tmrw_sandbox::EnvScrub::process().isolate_process() {
        Ok(None) => {}
        Ok(Some(warning)) => eprintln!("Warning: {warning}"),
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    }
    if !options.print() && (!io::stdin().is_terminal() || !io::stdout().is_terminal()) {
        eprintln!(
            "Error: the interactive mode needs a terminal. Use -p to run a prompt without one."
        );
        return ExitCode::FAILURE;
    }
    if !options.print()
        && let Ok(dirs) = tmrw_config::Dirs::from_env()
    {
        let offer = tmrw::daemon::ServiceOffer::new(&dirs);
        if offer.pending()
            && let Err(error) = offer.ask(&mut io::stdin().lock(), &mut io::stdout())
        {
            eprintln!("Error: {error}");
        }
    }
    // A text prompt is read whole before anything else is set up, as it always was: the process
    // holds little while it waits for it. A `stream-json` client writes as the turns go, so its
    // lines are read when the run asks.
    let stdin = match options.prompt() {
        None if options.print() && !io::stdin().is_terminal() => match options.input_format() {
            InputFormat::Text => {
                let mut input = String::new();
                io::stdin()
                    .read_to_string(&mut input)
                    .ok()
                    .map(|_| Stdin::from(input))
            }
            InputFormat::StreamJson => Some(Stdin::new(tokio::io::stdin())),
        },
        _ => None,
    };
    let (mut env, provider, preflight) = match wire(&options, stdin) {
        Ok(wired) => wired,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    // `--no-session-persistence`: the session writes a journal of its own in a private temporary
    // directory, which the screen pages through as usual and which is gone when the run ends.
    let _ephemeral = match options.persists() {
        true => None,
        false => match tempfile::Builder::new().prefix("tmrw-session-").tempdir() {
            Ok(dir) => {
                let copy = dir.path().join("journal.db");
                // `-r`, `-c` and `--from-pr` read the sessions already on disk: the temporary
                // journal starts as a copy of the durable one, which stays untouched.
                if !matches!(options.session(), tmrw::options::SessionChoice::New(_))
                    && let Err(error) = tmrw_store::copy_journal(&env.journal, &copy)
                {
                    eprintln!("Error: cannot copy the journal to resume from: {error}");
                    return ExitCode::FAILURE;
                }
                env.journal = copy;
                Some(dir)
            }
            Err(error) => {
                eprintln!("Error: cannot create the session's temporary journal: {error}");
                return ExitCode::FAILURE;
            }
        },
    };
    if !options.print() {
        return ExitCode::from(interactive::run(&options, env, provider, preflight).await as u8);
    }
    // `-p` has nothing to show before it, so it waits for the answer, as it always did.
    for warning in preflight.await {
        eprintln!("Warning: {warning}");
    }
    let code = headless::run(
        &options,
        env,
        provider,
        &mut io::stdout(),
        &mut io::stderr(),
    )
    .await;
    ExitCode::from(code as u8)
}

/// The provider the model asks for, the environment of a session in this process, and what the
/// provider has to say about the model once asked (which may take a while: no client waits for it
/// unless it has nothing else to do).
fn wire(
    options: &RunOptions,
    stdin: Option<Stdin>,
) -> Result<(Env, Arc<dyn Provider>, Preflight), String> {
    let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
    let cwd = std::env::current_dir().unwrap_or_default();
    for warning in tmrw_config::Config::load(&cwd, dirs.config()).warnings() {
        eprintln!("Warning: {warning}");
    }
    let model = options.model().to_owned();
    let fallbacks = options.fallback_models().to_vec();
    let vars = tmrw_config::Env::from_process().into_vars();
    // The model decides the provider, unless `--provider` says otherwise.
    let provider = options
        .provider()
        .map_or_else(|| tmrw_provider::route(&model), LoginProvider::name);
    let mut local = false;
    // `--bare` (`CLAUDE_CODE_SIMPLE`): no probe of the provider in the background. The logins stay
    // read: tmrw never takes `ANTHROPIC_API_KEY` by itself, and reads no keychain.
    let bare = options.discovery(&vars) == Discovery::Bare;
    let mut preflight: Preflight = Box::pin(async { Vec::new() });
    let (account, provider): (_, Arc<dyn Provider>) = match provider {
        COMPAT => {
            let (compat, is_local) = compat(&cwd, dirs.config(), &model)?;
            local = is_local;
            let compat = Arc::new(compat);
            if !bare {
                preflight = Box::pin(ollama_warnings(compat.clone(), model));
            }
            (None, compat)
        }
        name => {
            let plan = accounts::plan(
                name,
                options.account(),
                &cwd,
                &accounts::Paths::from_env(&dirs),
            )?;
            // `apiKeyHelper` serves Anthropic only without named accounts; the provider still
            // prefers a login it finds (docs/internal/decisions.md).
            let helper = (name == ANTHROPIC && plan.is_none())
                .then(|| LoginSettings::load(&vars).helper())
                .flatten();
            let account = plan.as_ref().map(|plan| plan.chain[0].name.clone());
            let lang = SettingsStore::open(Schema::builtin(), &cwd, dirs.config())
                .lang(|var| std::env::var(var).ok());
            let holder: Arc<dyn tmrw_provider::TokenHolder> =
                Arc::new(tmrw::remote::PushedHolder::new(lang));
            let provider: Arc<dyn Provider> = match name {
                OPENAI => Arc::new(OpenAiProvider::with_config(OpenAiConfig {
                    accounts: plan,
                    holder: Some(holder),
                    ..OpenAiConfig::default()
                })),
                GEMINI => Arc::new(GeminiProvider::with_config(GeminiConfig {
                    accounts: plan,
                    holder: Some(holder),
                    ..GeminiConfig::default()
                })),
                _ => Arc::new(AnthropicProvider::with_config(AnthropicConfig {
                    accounts: plan,
                    api_key_helper: helper,
                    holder: Some(holder),
                    ..AnthropicConfig::default()
                })),
            };
            (account, provider)
        }
    };
    let provider: Arc<dyn Provider> = match fallbacks.is_empty() {
        true => provider,
        false => Arc::new(FallbackProvider::new(provider, fallbacks)),
    };
    let retry = RetryPolicy::from_vars(|name| vars.get(name).cloned());
    let provider: Arc<dyn Provider> = match retry.is_off() {
        true => provider,
        false => Arc::new(RetryProvider::new(provider, retry)),
    };
    let provider = model_settings::ModelSettings::read(&cwd, dirs.config()).wrap(provider);
    let env = Env {
        cwd,
        journal: dirs.journal(),
        stdin,
        vars,
        account,
        local,
        trust: Default::default(),
        host: None,
        sdk_mcp: None,
    };
    Ok((env, provider, preflight))
}

/// The provider of the named endpoints: the presets, overridden by those of `tmrw.jsonc`. `local`
/// tells whether the endpoint of `model` is a local server.
/// Sends `tracing` to `tmrw.log` in the state directory, never to the terminal, whose streams
/// belong to the output. `TMRW_LOG` takes a target filter (`warn`, `tmrw_provider=debug`), `info`
/// otherwise. A log that cannot be opened is skipped: it must never stop a run. Beside it, the
/// debug log of `--debug`, `--debug-file` and `/debug`, off until one turns it on.
fn init_logging() {
    let filter = std::env::var("TMRW_LOG")
        .ok()
        .and_then(|spec| spec.parse::<Targets>().ok())
        .unwrap_or_else(|| Targets::new().with_default(LevelFilter::INFO));
    let dirs = tmrw_config::Dirs::from_env().ok();
    let file = dirs.as_ref().and_then(|dirs| {
        let dir = dirs.state();
        let path = dir.join("tmrw.log");
        if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > LOG_LIMIT) {
            let _ = std::fs::rename(&path, dir.join("tmrw.log.1"));
        }
        std::fs::create_dir_all(dir)
            .and_then(|()| OpenOptions::new().create(true).append(true).open(&path))
            .ok()
    });
    let (debug_filter, handle) = tracing_subscriber::reload::Layer::new(DebugLog::off());
    let sink = tmrw::debug_log::Sink::default();
    let debug = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer({
            let sink = sink.clone();
            move || sink.clone()
        })
        .with_filter(debug_filter);
    tracing_subscriber::registry()
        .with(debug)
        .with(file.map(|file| {
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(Mutex::new(file))
                .with_filter(filter)
        }))
        .init();
    DebugLog::install(handle, sink, dirs.map(|dirs| dirs.state().join("debug")));
}

/// `--debug [filter]` and `--debug-file <path>` turn the debug log on from the start.
fn start_debug(cli: &Cli) {
    if cli.debug.is_none() && cli.debug_file.is_none() {
        return;
    }
    let Some(log) = DebugLog::get() else {
        return;
    };
    let filter = DebugFilter::parse(cli.debug.as_deref().unwrap_or_default());
    if let Err(error) = log.enable(filter, cli.debug_file.as_deref()) {
        eprintln!("Warning: the debug log is off: {error}");
    }
}

/// The directories of tmrw; without one, says why on stderr.
fn dirs() -> Option<tmrw_config::Dirs> {
    tmrw_config::Dirs::from_env()
        .inspect_err(|error| eprintln!("Error: {error}"))
        .ok()
}

fn compat(
    cwd: &std::path::Path,
    config_dir: &std::path::Path,
    model: &str,
) -> Result<(CompatProvider, bool), String> {
    let configured = tmrw_config::Config::load(cwd, config_dir)
        .endpoints()
        .map_err(ToString::to_string)?;
    let endpoints = tmrw_provider::endpoints(&configured)?;
    let local = tmrw_provider::split_endpoint(model)
        .and_then(|(name, _)| endpoints.iter().find(|endpoint| endpoint.name == name))
        .is_some_and(|endpoint| endpoint.local);
    let provider = CompatProvider::with_config(CompatConfig {
        endpoints,
        env: tmrw_config::Env::from_process().into_vars(),
    });
    Ok((provider, local))
}

/// What Ollama says about the model, when it answers: a model without tool support cannot work as
/// an agent, and the default context of Ollama is much smaller than what the model holds.
async fn ollama_warnings(provider: Arc<CompatProvider>, model: String) -> Vec<String> {
    let Some(probed) = provider.probe(&model).await else {
        return Vec::new();
    };
    let mut warnings = Vec::new();
    if probed.tools == Some(false) {
        warnings.push(format!(
            "{model} does not report tool support: it cannot call the tools."
        ));
    }
    if !probed.num_ctx_set {
        warnings.push(format!(
            "{model} sets no num_ctx: Ollama serves it with its default context \
             (4096 tokens unless OLLAMA_CONTEXT_LENGTH is set), which a coding session fills quickly."
        ));
    }
    warnings
}

/// Whether `forceLoginMethod` forbids this login; says why on stderr.
fn login_refused(api_key: bool) -> bool {
    let refusal =
        LoginSettings::load(&tmrw_config::Env::from_process().into_vars()).refusal(api_key);
    if let Some(reason) = refusal {
        eprintln!("Login failed: {reason}.");
    }
    refusal.is_some()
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
/// The ChatGPT or Google login: the browser comes back to this machine, or the user pastes the code.
async fn login_native(provider: LoginProvider, account: Option<&str>) -> ExitCode {
    let paste = |url: &str| {
        println!("Open this URL in your browser and authorize access:\n\n{url}\n");
        println!(
            "Waiting for the browser; if it cannot reach this machine, paste the code or the address it shows:"
        );
        let mut code = String::new();
        io::stdin().read_line(&mut code)?;
        Ok(code)
    };
    let result = match account {
        None => tmrw_provider::login_native(provider.name(), paste).await,
        Some(name) => {
            let Some(dirs) = dirs() else {
                return ExitCode::FAILURE;
            };
            let registry = AccountRegistry::new(dirs.accounts_registry());
            tmrw_provider::login_account_native(
                &registry,
                provider.name(),
                &dirs.accounts_dir(),
                name,
                paste,
            )
            .await
            .map(|_| ())
        }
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

/// `tmrw login --provider openai --device-auth`: the code is typed on a page, on any machine.
async fn login_device() -> ExitCode {
    let announce = |page: &str, code: &str| {
        println!(
            "Open {page} on any device and enter this code:\n\n  {code}\n\nWaiting for approval..."
        );
    };
    match tmrw_provider::login_device_chatgpt(announce).await {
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

async fn login_account(provider: LoginProvider, name: &str, api_key: bool) -> ExitCode {
    let Some(dirs) = dirs() else {
        return ExitCode::FAILURE;
    };
    let registry = AccountRegistry::new(dirs.accounts_registry());
    let accounts_dir = dirs.accounts_dir();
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

/// `tmrw serve --stdio`: the session of `-p`, driven by the core's protocol.
async fn serve(cli: Cli) -> ExitCode {
    let options = match RunOptions::from_cli(cli) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    let (env, provider, preflight) = match wire(&options, None) {
        Ok(wired) => wired,
        Err(message) => {
            eprintln!("Error: {message}");
            return ExitCode::FAILURE;
        }
    };
    drop(preflight);
    ExitCode::from(tmrw::serve::run(&options, env, provider).await as u8)
}

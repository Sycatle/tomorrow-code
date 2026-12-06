//! `tmrw` with no `-p`: the full-screen terminal client.
//!
//! The session is wired by the same [`Harness`] as `tmrw -p`; this module only gives the screen
//! its header and its first lines (the resumed past, the warnings, the instructions loaded) and
//! hands the channels to `tmrw-tui`. A permission that would ask is put to the user in a dialog;
//! what the user allows for good goes to the project's `.tmrw/tmrw.local.jsonc`. A call that asks
//! to leave the sandbox is put to the user alone, with no rule to save.
//!
//! The screen does not wait for what is slow. The MCP servers connect in the background
//! ([`Startup::Immediate`]) and the status line says which ones are still connecting; a server
//! that fails, and what the provider's preflight finds, come as notices when they are known.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use std::time::Duration;

use tmrw_config::{FirstRun, Probe, Report, Schema, SettingsStore};
use tmrw_provider::{AuthStore, Message, Provider};
use tmrw_tui::{
    App, CodeModeAnswer, Cycle, FileIndex, Header, Level, PermissionControl, TrustAnswer, Update,
};
use tokio::sync::{mpsc, watch};

use crate::login::{LoginSettings, ScreenLogin};
use crate::options::RunOptions;
use crate::session::code_mode;
use crate::session::{
    Audience, Connection, Cycled, Ending, Env, Harness, Interface, Permissions, Preflight,
    Progress, SessionInfo, SessionPlan, Started, Startup,
};
use crate::settings;
use crate::trust::{Folder, Opening};

/// How long the screen waits, once the session is up, for the machine to be read; a slow
/// `nvidia-smi` makes it go on without the profile.
const MACHINE_WAIT: Duration = Duration::from_millis(300);

/// What the dialog and Shift+Tab do to the permissions of the running session.
struct Controls(Permissions);

impl PermissionControl for Controls {
    fn remember(&self, rule: &str, scope: tmrw_core::RuleScope) -> Result<(), String> {
        self.0.remember(rule, scope)
    }

    fn cycle_mode(&self) -> Cycle {
        match self.0.cycle_mode() {
            Cycled::To(mode) => Cycle::To(mode.name().to_owned()),
            Cycled::Skipped { mode, why } => Cycle::Skipped {
                mode: mode.name().to_owned(),
                why,
            },
            Cycled::Consent => Cycle::Consent,
        }
    }

    fn accept_auto(&self) -> Result<String, String> {
        let saved = self.0.accept_auto();
        saved.map(|()| self.mode())
    }

    fn set_fast(&self, on: bool) {
        self.0.set_fast(on);
    }

    fn mode(&self) -> String {
        self.0.mode().name().to_owned()
    }

    fn restore_mode(&self, name: &str) -> String {
        use clap::ValueEnum;
        if let Ok(mode) = crate::cli::PermissionMode::from_str(name, false) {
            self.0.restore(mode);
        }
        self.mode()
    }

    fn may_attach(&self, path: &std::path::Path) -> bool {
        self.0.may_attach(path)
    }
}

/// Runs the terminal client until the user quits and returns the exit code. `preflight` is what
/// the provider can tell about the model once it has been asked: it is awaited beside the screen.
pub async fn run(
    options: &RunOptions,
    mut env: Env,
    provider: Arc<dyn Provider>,
    preflight: Preflight,
) -> i32 {
    // Before anything of the folder runs, the person trusts it, or what it changed (#71).
    let trust_warning = match Folder::new(&env.cwd, &env.vars).open() {
        Opening::Trusted(trust) => {
            env.trust = trust;
            None
        }
        Opening::Ask(question) => {
            match tmrw_tui::ask_trust(&question.prompt(), tmrw_tui::Theme::default()).await {
                Ok(TrustAnswer::Quit) => return 1,
                Ok(answer) => {
                    let (trust, warning) = question.answer(answer == TrustAnswer::Yes);
                    env.trust = trust;
                    warning
                }
                Err(error) => {
                    eprintln!("Error: the terminal failed: {error}");
                    return 1;
                }
            }
        }
    };
    // Code Mode asked for and its caveats never accepted: the person is asked once, as in Claude
    // Code; a No starts the session without it.
    if code_mode::requested(&env.vars) {
        let caveats = tmrw_config::Dirs::from_env()
            .ok()
            .map(|dirs| code_mode::Caveats::new(dirs.data()));
        if !caveats.as_ref().is_some_and(code_mode::Caveats::accepted) {
            match tmrw_tui::ask_code_mode(tmrw_tui::Theme::default()).await {
                Ok(CodeModeAnswer::Quit) => return 1,
                Ok(CodeModeAnswer::TurnOn) => {
                    if let Some(Err(error)) = caveats.as_ref().map(code_mode::Caveats::accept) {
                        eprintln!("Warning: Code Mode: the choice was not saved: {error}");
                    }
                }
                Ok(CodeModeAnswer::StartWithout) => {
                    env.vars.remove(code_mode::VAR);
                }
                Err(error) => {
                    eprintln!("Error: the terminal failed: {error}");
                    return 1;
                }
            }
        }
    }
    // `-r` without a session of the journal opens the list to pick one from.
    let (plan, search) = match SessionPlan::resolve_or_pick(options, &env) {
        Ok(planned) => planned,
        Err(message) => {
            eprintln!("Error: {message}");
            return 1;
        }
    };
    let past = plan.past();
    // Without a place for the user's files, there are no settings, no welcome and no machine
    // profile: `/config` says it is not available.
    let dirs = tmrw_config::Dirs::from_env().ok();
    let cwd = env.cwd.clone();
    // The machine is read while the session starts, so that the screen does not wait for it.
    let machine = dirs.as_ref().map(|dirs| {
        let probe = Probe::new(dirs.data());
        tokio::task::spawn_blocking(move || probe.full())
    });
    // The repository tmrw is launched in joins the projects, off the way of the screen.
    let launched = dirs.as_ref().map(|dirs| {
        let registry = crate::projects::RegistryFile::of_machine(dirs.data());
        let launched = cwd.clone();
        tokio::task::spawn_blocking(move || registry.add_launched(&launched))
    });
    // The look of the screen (theme, keys, status line) is read from the same files as `/config`.
    let own = dirs
        .as_ref()
        .map(|dirs| SettingsStore::open(Schema::builtin(), &cwd, dirs.config()));
    let interface = match options.discovery(&env.vars).customizes() {
        true => Interface::load(&env.vars, &cwd, own.as_ref(), &env.trust),
        false => Interface::plain(&env.vars),
    };
    let login_settings = LoginSettings::load(&env.vars);
    let started = Harness::start(
        options,
        env,
        plan,
        provider,
        Audience::Terminal,
        Startup::Immediate,
    )
    .await;
    let Started {
        harness,
        connection: Connection { commands, events },
        info,
        warnings,
        progress,
    } = match started {
        Ok(started) => started,
        Err(failure) => {
            failure
                .warnings
                .iter()
                .for_each(|warning| eprintln!("Warning: {warning}"));
            eprintln!("Error: {}", failure.message);
            return 1;
        }
    };
    let (events, inbound) = crate::peers::publish_session(
        tmrw_core::SessionId(info.id.clone()),
        PathBuf::from(&info.cwd),
        harness.journal().to_owned(),
        info.permission_mode.name(),
        &commands,
        events,
    );
    let (events, commands) = match tmrw_config::Dirs::from_env() {
        Ok(dirs) => {
            let paths = crate::daemon::DaemonPaths::from_dirs(&dirs, None);
            crate::daemon::control::Control::start(
                paths.socket().to_owned(),
                info.id.clone(),
                PathBuf::from(&info.cwd),
            )
            .relay(tmrw_core::SessionId(info.id.clone()), events, commands)
        }
        Err(_) => (events, commands),
    };
    let events = match interface
        .presence_command
        .as_deref()
        .and_then(|command| crate::presence::Presence::start(command, Path::new(&info.cwd)))
    {
        Some(presence) => presence.relay(events),
        None => events,
    };
    let (events, commands) = match crate::otel::Otel::from_env(&info.id, &info.model) {
        Some(otel) => otel.relay(events, commands),
        None => (events, commands),
    };
    let _schedule = crate::schedule_host::ScheduleHost::start(
        harness.schedule(),
        commands.clone(),
        PathBuf::from(&info.cwd),
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude")),
    );
    harness.tell_background_hooks(options.verbose() || interface.verbose);
    let notices = crate::session::notices::Notices::new(interface.lang);
    let mut app = opening_screen(&info, &past, warnings, &notices)
        .with_control(Arc::new(Controls(harness.permissions())))
        .with_inbound(inbound)
        .with_host(harness.host())
        .with_wakeups(Arc::new(crate::schedule_host::NextWakeup(
            harness.schedule(),
        )))
        .with_accounting(Arc::new(crate::daemon::quota::Footing::new(
            options.account().map(str::to_owned),
            Some(info.id.clone()),
        )))
        .with_files(FileIndex::start(PathBuf::from(&info.cwd)))
        .with_lang(interface.lang)
        .with_theme(interface.theme)
        .with_theme_choice(&interface.theme_name, interface.theme_dirs.clone())
        .with_verbose(options.verbose() || interface.verbose)
        .with_notif_channel(interface.notif_channel)
        .with_vim(interface.vim, interface.hide_vim_indicator)
        .with_thinking_summaries(interface.thinking_summaries)
        .with_spinner(interface.spinner.clone())
        .with_scroll_speed(interface.scroll_speed)
        .with_voice(interface.voice.clone())
        .with_keymap(interface.keymap)
        .with_away_recap(interface.away_recap)
        .with_prompt_suggestion(interface.prompt_suggestion)
        .with_waiting_on({
            let status = harness.hook_status();
            Arc::new(move || status.current())
        })
        .with_shell(harness.shell())
        .with_commands(harness.commands())
        .with_agent_colors(&info.agent_colors);
    // What the host learns after the start: the servers, the preflight, the outcome of `/login`.
    let (updates, news) = mpsc::unbounded_channel();
    let store = AuthStore::new(AuthStore::default_path());
    app = app
        .with_login(Arc::new(
            ScreenLogin::new(login_settings, store, updates.clone())
                .with_success(harness.auth_success()),
        ))
        .with_mcp(harness.mcp(updates.clone()));
    if let Some(search) = &search {
        app = app.with_session_picker(search);
    }
    for warning in notices.warnings(
        interface
            .warnings
            .into_iter()
            .chain(trust_warning)
            .collect(),
    ) {
        app.notice(Level::Warning, warning);
    }
    if let Some(added) = launched
        && let Ok(Ok(Ok(true))) = tokio::time::timeout(MACHINE_WAIT, added).await
    {
        app.notice(Level::Info, notices.project_added());
    }
    if let Some(command) = interface.status_command {
        app = app.with_status_command(command);
    }
    if let Some(dirs) = &dirs {
        // A transient daemon without the service: a line over the input offers it.
        let offer = crate::daemon::ServiceOffer::new(dirs);
        if offer.pending() {
            app = app.with_service_offer(Arc::new(offer));
        }
        let lang = interface.lang;
        let machine = match machine {
            Some(read) => tokio::time::timeout(MACHINE_WAIT, read).await.ok(),
            None => None,
        }
        .and_then(Result::ok);
        let store = SettingsStore::open(Schema::builtin(), &cwd, dirs.config());
        let store = match &machine {
            Some(machine) => store.with_machine(machine.clone()),
            None => store,
        };
        app = app.with_settings(Arc::new(store), lang);
        if let Some(machine) = &machine {
            let tuning = settings::tuning_for(&cwd, dirs.config(), machine);
            let first = FirstRun::new(dirs.data());
            let due = first.is_due();
            app = welcome(app, &Report::new(machine, &tuning, lang), &first);
            // The first launch also offers the setups of the other agents and the login.
            let vars = tmrw_config::Env::from_process().into_vars();
            if due && let Some(importer) = crate::import::Importer::new(&cwd, &vars) {
                let login =
                    !crate::accounts::anthropic_found(&crate::accounts::Paths::from_env(dirs))
                        && std::env::var_os("ANTHROPIC_API_KEY").is_none();
                app =
                    app.with_onboarding(Arc::new(crate::import::FirstLaunch::new(importer, login)));
            }
        }
    }
    let reporter = tokio::spawn(report(progress, preflight, updates, notices));
    let result = tmrw_tui::run(
        app,
        commands,
        events,
        news,
        info.first_prompt(options.prompt()),
    )
    .await;
    reporter.abort();
    if let Some(error) = harness.journal_error() {
        eprintln!("Warning: the journal stopped recording: {error}");
    }
    harness.shutdown(Ending::PromptInputExit).await;
    match result {
        Ok(leaving) => {
            hand_over(&leaving, options.prompt()).await;
            0
        }
        Err(error) => {
            eprintln!("Error: the terminal failed: {error}");
            1
        }
    }
}

/// What becomes of the session when the screen closes: `/background`, and leaving with work in
/// flight when the daemon runs, hand it to a worker that resumes it from the journal; `/stop`
/// ends the worker that runs it.
async fn hand_over(leaving: &tmrw_tui::Leaving, prompt: Option<&str>) {
    use tmrw_tui::Exit;
    let in_worker = std::env::var_os("TMRW_JOB_ID").is_some();
    let paths = tmrw_config::Dirs::from_env()
        .ok()
        .map(|dirs| crate::daemon::DaemonPaths::from_dirs(&dirs, None));
    let mut attached = false;
    match (leaving.exit, &paths) {
        (Exit::Stop, Some(paths)) => {
            crate::daemon::sessions::stop_own(paths, &leaving.session).await;
        }
        (Exit::Teleport, Some(_)) => {
            if let (Some(host), Ok(dirs)) = (&leaving.teleport, tmrw_config::Dirs::from_env()) {
                crate::teleport::run(
                    &dirs,
                    crate::teleport::Way::Send,
                    Some(host),
                    Some(&leaving.session),
                    &mut std::io::stderr(),
                    &mut std::io::stderr(),
                )
                .await;
            }
        }
        (Exit::Background, Some(paths)) => {
            match crate::daemon::sessions::hand_off(
                paths,
                &leaving.session,
                prompt,
                true,
                leaving.turn,
            )
            .await
            {
                Ok(done) => attached = done,
                Err(message) => {
                    eprintln!("Error: ended instead of moving to the background: {message}")
                }
            }
            if attached {
                eprintln!(
                    "Bash commands that were running were killed and marked interrupted; wakeups were not re-armed."
                );
            }
        }
        (Exit::Closed, Some(paths)) if leaving.working && !in_worker => {
            attached = crate::daemon::sessions::hand_off(
                paths,
                &leaving.session,
                prompt,
                false,
                leaving.turn,
            )
            .await
            .unwrap_or(false);
        }
        _ => {}
    }
    if let Some(line) = leaving.closing(attached) {
        println!("\n{line}");
    }
}

/// Warns of a disk that is low for the journal, and on the first launch puts the welcome screen
/// up: the machine and the configuration it gets. The welcome is noted as seen when it is shown.
fn welcome(mut app: App, report: &Report<'_>, first: &FirstRun) -> App {
    if let Some(alert) = report.disk_alert() {
        app.notice(Level::Warning, alert);
    }
    if first.is_due() {
        app = app.with_welcome(report);
        if let Err(error) = first.done() {
            app.notice(
                Level::Warning,
                format!("Cannot note that the welcome was shown: {error}"),
            );
        }
    }
    app
}

fn opening_screen(
    info: &SessionInfo,
    past: &[Message],
    warnings: Vec<String>,
    notices: &crate::session::notices::Notices,
) -> App {
    let mut app = App::new(Header {
        model: info.model.clone(),
        session_id: info.id.clone(),
        permission_mode: info.permission_mode.name().to_owned(),
        cwd: info.cwd.clone(),
        effort: info.effort,
    });
    if !past.is_empty() {
        app.replay(past);
        app.notice(Level::Info, format!("Resumed session {}", info.id));
    }
    for warning in notices.warnings(warnings) {
        app.notice(Level::Warning, warning);
    }
    if !info.instructions.is_empty() {
        app.notice(Level::Info, notices.instructions(info.instructions.len()));
    }
    app
}

/// Tells the screen what the background work finds, until the screen goes away.
async fn report(
    mut progress: watch::Receiver<Progress>,
    preflight: Preflight,
    updates: mpsc::UnboundedSender<Update>,
    notices: crate::session::notices::Notices,
) {
    let warn = async {
        for warning in preflight.await {
            let _ = updates.send(Update::Notice(Level::Warning, warning));
        }
    };
    let follow = async {
        let mut told = HashSet::new();
        loop {
            let now = progress.borrow_and_update().clone();
            let _ = updates.send(Update::Status(status(&now)));
            for (name, why) in &now.failed {
                if told.insert(name.clone()) {
                    let text = notices.server_failed(name, why);
                    let _ = updates.send(Update::Notice(Level::Warning, text));
                }
            }
            for clash in &now.clashes {
                if told.insert(clash.clone()) {
                    let _ = updates.send(Update::Notice(Level::Warning, clash.clone()));
                }
            }
            if progress.changed().await.is_err() {
                return;
            }
        }
    };
    tokio::join!(warn, follow);
}

/// What the status line says while servers connect or are brought back.
fn status(progress: &Progress) -> Option<String> {
    let mut parts = Vec::new();
    if !progress.connecting.is_empty() {
        parts.push(format!("connecting {}", progress.connecting.join(", ")));
    }
    parts.extend(
        progress
            .restarting
            .iter()
            .map(|(name, attempt)| format!("restarting {name} (attempt {attempt})")),
    );
    (!parts.is_empty()).then(|| format!("MCP: {}", parts.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_names_the_servers_that_connect_and_goes_when_none_does() {
        let mut progress = Progress::default();
        assert_eq!(status(&progress), None);

        progress.connecting = vec!["docs".into(), "git".into()];
        assert_eq!(
            status(&progress).as_deref(),
            Some("MCP: connecting docs, git")
        );

        progress.connecting = vec!["docs".into()];
        progress.restarting = vec![("git".into(), 3)];
        assert_eq!(
            status(&progress).as_deref(),
            Some("MCP: connecting docs, restarting git (attempt 3)")
        );

        progress.connecting.clear();
        progress.restarting.clear();
        progress.failed = vec![("docs".into(), "timeout".into())];
        assert_eq!(
            status(&progress),
            None,
            "a failure is a notice, not a status"
        );
    }

    #[tokio::test]
    async fn a_failed_server_is_told_once_and_the_preflight_is_awaited() {
        let (sender, progress) = watch::channel(Progress {
            connecting: vec!["docs".into()],
            ..Progress::default()
        });
        let (updates, mut news) = mpsc::unbounded_channel();
        let preflight: Preflight = Box::pin(async { vec!["no num_ctx".to_owned()] });
        let reporter = tokio::spawn(report(
            progress,
            preflight,
            updates,
            crate::session::notices::Notices::new(tmrw_config::Lang::En),
        ));

        let failed = Progress {
            failed: vec![("docs".into(), "timeout".into())],
            ..Progress::default()
        };
        sender.send(failed.clone()).unwrap();
        // Same failure again, with the list changed in another way: it is not told twice.
        sender.send_modify(|progress| progress.failed.push(("git".into(), "exit 1".into())));
        drop(sender);
        reporter.await.unwrap();

        let mut notices = Vec::new();
        while let Ok(update) = news.try_recv() {
            if let Update::Notice(_, text) = update {
                notices.push(text);
            }
        }
        assert_eq!(notices.iter().filter(|n| n.contains("docs")).count(), 1);
        assert!(notices.iter().any(|n| n == "no num_ctx"), "{notices:?}");
    }
}

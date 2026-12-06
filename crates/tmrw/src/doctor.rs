//! `tmrw doctor`, `/doctor` and `/checkup`: the profile of the machine, what the settings that
//! are `auto` come to on it, the logins found, the files of settings read, and what is wrong.
//! Nothing is written but the answer to the offer of the service. The exit code is 1 when something is wrong.

use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;
use tmrw_config::{Config, Dirs, Lang, Machine, Probe, Report, Schema, SettingsStore, Tuning};

use crate::{accounts, settings};

/// Reads the machine, the logins and the settings, and tells them; returns the exit code.
pub fn run(cwd: &Path, dirs: &Dirs, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let vars = tmrw_config::Env::from_process().into_vars();
    let (text, problems) = Checkup::new(cwd, dirs.clone(), &vars).report();
    if let Err(error) = write!(out, "{text}") {
        let _ = writeln!(err, "Error: cannot write: {error}");
        return 1;
    }
    let offer = crate::daemon::ServiceOffer::new(dirs);
    if std::io::stdin().is_terminal()
        && offer.pending()
        && let Err(error) = offer.ask(&mut std::io::stdin().lock(), out)
    {
        let _ = writeln!(err, "Error: {error}");
    }
    i32::from(problems)
}

/// What a checkup reads: the folder it is run from and the directories of tmrw and Claude Code.
#[derive(Debug, Clone)]
pub struct Checkup {
    cwd: PathBuf,
    dirs: Dirs,
    home: Option<PathBuf>,
    /// `~/.claude`, or `CLAUDE_CONFIG_DIR`.
    claude_dir: Option<PathBuf>,
    /// `~/.claude.json`, or the one in `CLAUDE_CONFIG_DIR`.
    claude_json: Option<PathBuf>,
    api_key: bool,
    lang: Lang,
    /// The variables set that change what tmrw does, as `NAME=value`.
    variables: Vec<String>,
}

impl Checkup {
    pub fn new(cwd: &Path, dirs: Dirs, vars: &HashMap<String, String>) -> Self {
        let var = |name: &str| vars.get(name).filter(|value| !value.is_empty());
        let home = var("HOME").map(PathBuf::from);
        let config_dir = var("CLAUDE_CONFIG_DIR").map(PathBuf::from);
        let lang = SettingsStore::open(Schema::builtin(), cwd, dirs.config())
            .lang(|name| vars.get(name).cloned());
        Self {
            cwd: cwd.to_path_buf(),
            claude_dir: config_dir
                .clone()
                .or_else(|| home.as_ref().map(|home| home.join(".claude"))),
            claude_json: config_dir
                .map(|dir| dir.join(".claude.json"))
                .or_else(|| home.as_ref().map(|home| home.join(".claude.json"))),
            home,
            dirs,
            api_key: var("ANTHROPIC_API_KEY").is_some(),
            lang,
            variables: tmrw_config::Env::new(vars.clone())
                .active()
                .into_iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect(),
        }
    }

    /// The audit of the instruction files that `/doctor prompt-audit [target]` gives the model.
    pub fn prompt_audit(&self, target: &str) -> crate::prompt_audit::PromptAudit {
        crate::prompt_audit::PromptAudit::new(
            &self.cwd,
            self.home.clone(),
            self.claude_dir.clone(),
            Some(target),
        )
    }

    /// The report, and whether it shows a problem.
    pub fn report(&self) -> (String, bool) {
        let lang = self.lang;
        let machine = Probe::new(self.dirs.data()).full();
        let tuning = settings::tuning_for(&self.cwd, self.dirs.config(), &machine);
        let report = Report::new(&machine, &tuning, lang);
        let mut text = String::new();
        for section in report
            .sections()
            .iter()
            .filter(|section| !section.is_alert())
        {
            push(&mut text, section.title(), section.lines());
        }
        let mut problems = report.problems();
        let endpoints = Config::load(&self.cwd, self.dirs.config())
            .endpoints()
            .is_ok_and(|endpoints| !endpoints.is_empty());
        let (auth, auth_problems) = accounts::checkup(
            &accounts::Paths::from_env(&self.dirs),
            self.api_key,
            endpoints,
        );
        push(&mut text, lang.pick("Authentification", "Auth"), &auth);
        problems.extend(auth_problems);
        let (files, file_problems) = self.files();
        push(&mut text, "Configuration", &files);
        if !self.variables.is_empty() {
            push(
                &mut text,
                lang.pick("Variables d'environnement", "Environment variables"),
                &self.variables,
            );
        }
        problems.extend(file_problems);
        let (daemon, daemon_problems) = crate::daemon::health(
            &crate::daemon::Service::new(&self.dirs),
            &crate::daemon::DaemonPaths::from_dirs(&self.dirs, None),
        );
        push(&mut text, "Daemon", &daemon);
        problems.extend(daemon_problems);
        let automatic = crate::update::automatic(&self.dirs);
        push(
            &mut text,
            lang.pick("Mises à jour", "Updates"),
            &[
                if automatic {
                    lang.pick(
                        "automatiques, par le daemon installé",
                        "automatic, by the installed daemon",
                    )
                } else {
                    lang.pick(
                        "figées (autoUpdates ou DISABLE_AUTOUPDATER)",
                        "frozen (autoUpdates or DISABLE_AUTOUPDATER)",
                    )
                }
                .to_owned(),
                crate::daemon::UpdateStatus::read(self.dirs.data()).detail(),
            ],
        );
        push(&mut text, "Worktrees", &self.worktrees());
        if !problems.is_empty() {
            push(&mut text, lang.pick("Problèmes", "Problems"), &problems);
        }
        (text, !problems.is_empty())
    }

    /// The warm pool of worktrees of the repository: size, places taken and what they weigh.
    fn worktrees(&self) -> Vec<String> {
        let root = tmrw_config::project_root(&self.cwd, self.home.as_deref());
        let settings = tmrw_worktree::WorktreeSettings::load(&root, self.home.as_deref());
        let service = tmrw_worktree::Worktrees::new(tmrw_hooks::Hooks::default(), settings.clone());
        if settings.pool.is_none() {
            service.auto_pool(std::thread::available_parallelism().map_or(1, usize::from));
        }
        // On a thread of its own: the report is also made from within a runtime (`tmrw doctor`, `/doctor`).
        let slots = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()?;
                    Some(runtime.block_on(service.slots(&root)))
                })
                .join()
                .ok()
                .flatten()
        });
        let Some(slots) = slots else {
            return vec!["Pool: unknown".to_owned()];
        };
        if slots.is_empty() {
            return vec!["Pool: none".to_owned()];
        }
        let taken = slots.iter().filter(|slot| slot.taken).count();
        let bytes: u64 = slots.iter().map(|slot| slot.bytes).sum();
        vec![format!(
            "Pool: {} places, {taken} taken, {:.1} GiB (limit {} GiB)",
            slots.len(),
            bytes as f64 / f64::from(1_u32 << 30),
            settings.pool_disk_gb
        )]
    }

    /// The files of settings, of MCP servers and of plugins found, each told valid or not, and
    /// what the settings of tmrw say is wrong.
    fn files(&self) -> (Vec<String>, Vec<String>) {
        let root = tmrw_config::project_root(&self.cwd, self.home.as_deref());
        let mut candidates = Vec::new();
        if let Some(dir) = &self.claude_dir {
            candidates.extend([
                dir.join("settings.json"),
                dir.join("plugins").join("installed_plugins.json"),
                dir.join("plugins").join("known_marketplaces.json"),
            ]);
        }
        candidates.extend(self.claude_json.clone());
        candidates.extend([
            self.dirs.config().join("tmrw.jsonc"),
            root.join(".claude").join("settings.json"),
            root.join(".claude").join("settings.local.json"),
            root.join(".tmrw").join("tmrw.jsonc"),
            root.join(".tmrw").join("tmrw.local.jsonc"),
            root.join(".mcp.json"),
        ]);
        let mut lines = Vec::new();
        let mut problems = Vec::new();
        for path in candidates {
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    lines.push(format!("{}: unreadable", path.display()));
                    problems.push(format!("{} cannot be read: {error}", path.display()));
                    continue;
                }
            };
            let json = match path.extension().is_some_and(|ext| ext == "jsonc") {
                true => tmrw_config::jsonc_to_json(&text),
                false => text,
            };
            let why = match serde_json::from_str::<Value>(&json) {
                Ok(Value::Object(_)) => None,
                Ok(_) => Some("is not a JSON object".to_owned()),
                Err(error) => Some(format!("is not valid JSON: {error}")),
            };
            match why {
                None => lines.push(format!("{}: ok", path.display())),
                Some(why) => {
                    lines.push(format!("{}: invalid", path.display()));
                    problems.push(format!("{} {why}", path.display()));
                }
            }
        }
        if lines.is_empty() {
            lines.push(
                self.lang
                    .pick("Aucun fichier de réglages", "No settings file found")
                    .to_owned(),
            );
        }
        let config = Config::load(&self.cwd, self.dirs.config());
        problems.extend(config.warnings().iter().cloned());
        let errors = [
            config.account().err().map(ToString::to_string),
            config.endpoints().err().map(ToString::to_string),
            config.tool_output().err().map(ToString::to_string),
            config.context().err().map(ToString::to_string),
        ];
        for error in errors.into_iter().flatten() {
            if !problems.contains(&error) {
                problems.push(error);
            }
        }
        (lines, problems)
    }
}

/// Appends a section: its title, then its lines indented.
fn push(text: &mut String, title: &str, lines: &[String]) {
    text.push_str(title);
    text.push('\n');
    for line in lines {
        text.push_str("  ");
        text.push_str(line);
        text.push('\n');
    }
}

/// Writes the report of `machine`; returns 1 when it shows problems.
pub fn tell(
    machine: &Machine,
    tuning: &Tuning,
    lang: Lang,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let report = Report::new(machine, tuning, lang);
    if let Err(error) = write!(out, "{}", report.render()) {
        let _ = writeln!(err, "Error: cannot write: {error}");
        return 1;
    }
    i32::from(!report.problems().is_empty())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tmrw_config::{Disk, Gpu, Memory, Role, Tool};

    use super::*;

    fn fake() -> Machine {
        Machine::new(
            12,
            Some(Memory::new(32_100, 20_000)),
            Some(Gpu::new("RTX 4070", Some(12_288))),
            Some(Disk::new(PathBuf::from("/srv/tmrw"), 1_000_000, 80_000)),
            vec![
                Tool::found("git", Role::Required, Some("2.45.1".into())),
                Tool::found("bwrap", Role::Required, Some("0.9.0".into())),
                Tool::missing("rg", Role::Optional),
                Tool::found("ollama", Role::Optional, Some("0.3.12".into())),
            ],
        )
    }

    #[test]
    fn a_healthy_machine_is_told_in_full_and_exits_zero() {
        let machine = fake();
        let tuning = Tuning::automatic(&machine);
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let code = tell(&machine, &tuning, Lang::En, &mut out, &mut err);

        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 0, "{text}");
        assert!(err.is_empty());
        let expected = "\
Detected machine
  CPU: 12 cores
  Memory: 31.3 GiB of which 19.5 GiB available
  GPU: RTX 4070, 12.0 GiB VRAM
  Data disk (/srv/tmrw): 78.1 GiB free of 976.6 GiB
  git: 2.45.1
  bwrap: 0.9.0
  rg: missing
  ollama: 0.3.12
Resolved values
  Concurrent subagents: 16
  Worker threads: 4
  Memory reserve: 3.1 GiB
  Recommended local model: qwen2.5-coder:7b
  Disk alert: 5.0 GiB
";
        assert_eq!(text, expected);
    }

    #[test]
    fn a_missing_sandbox_and_a_full_disk_are_problems_and_exit_one() {
        let machine = Machine::new(
            4,
            Some(Memory::new(8_000, 6_000)),
            None,
            Some(Disk::new(PathBuf::from("/srv/tmrw"), 100_000, 200)),
            vec![
                Tool::found("git", Role::Required, None),
                Tool::missing("bwrap", Role::Required),
            ],
        );
        let tuning = Tuning::automatic(&machine);
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let code = tell(&machine, &tuning, Lang::Fr, &mut out, &mut err);

        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 1);
        let problems = text.split("Problèmes\n").nth(1).expect("a section");
        assert!(problems.contains("bwrap est introuvable"), "{problems}");
        assert!(problems.contains("Disque presque plein : 200 Mo libres"));
        assert!(text.contains("git: présent"), "{text}");
    }
}

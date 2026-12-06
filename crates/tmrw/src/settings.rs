//! `tmrw config`: reads and writes the settings of the schema of `tmrw-config`, which holds the
//! checks. This module only turns commands into calls and the answers into lines.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use tmrw_config::{
    Dirs, Effective, Lang, Machine, Origin, Probe, Schema, Scope, SettingsError, SettingsStore,
    Tuning,
};

use crate::cli::ConfigCommand;

/// What the `auto` settings come to on `machine`, with the values the files set by hand. Files
/// that cannot be read leave everything to the machine: whoever reads those settings says why.
pub fn tuning_for(cwd: &Path, config_dir: &Path, machine: &Machine) -> Tuning {
    SettingsStore::open(Schema::builtin(), cwd, config_dir)
        .tuning(machine)
        .unwrap_or_else(|_| Tuning::automatic(machine))
}

/// The tuning at the start of the process, from the files of `dirs` when there are some. It reads
/// no process: the light profile of the machine.
pub fn startup_tuning(cwd: &Path, dirs: Option<&Dirs>) -> Tuning {
    let machine = Probe::new(dirs.map_or(Path::new(""), Dirs::data)).light();
    match dirs {
        Some(dirs) => tuning_for(cwd, dirs.config(), &machine),
        None => Tuning::automatic(&machine),
    }
}

/// The budget of a session with its subagents, in dollars: `budget` of the objective, else of
/// the project, else `group` (the budget of its group), else of the user. Files that cannot be
/// read set none.
pub fn session_budget(
    cwd: &Path,
    config_dir: &Path,
    objective: Option<&str>,
    group: Option<f64>,
) -> Option<f64> {
    let effective = SettingsStore::open(Schema::builtin(), cwd, config_dir)
        .get("budget", objective)
        .ok();
    let own = effective.as_ref().is_some_and(|effective| {
        matches!(
            effective.decided_by(),
            Some(Scope::Project | Scope::Objective(_))
        )
    });
    match group {
        Some(group) if !own => Some(group),
        _ => effective?.value()?.as_f64(),
    }
}

/// How many subagents a session lets run at once, for the files that its variables point to.
pub fn subagent_limit(cwd: &Path, vars: &HashMap<String, String>) -> usize {
    startup_tuning(cwd, Dirs::from_vars(vars).ok().as_ref()).subagents()
}

/// `bashOutputMaxChars` of Claude Code's settings, the first that sets it: the project's local
/// file, the project's, the user's; else `BASH_MAX_OUTPUT_LENGTH`, the value of `env_length`.
/// `0` keeps the default; the value is held between [`tmrw_tools::MIN_OUTPUT_CHARS`] and
/// [`tmrw_tools::MAX_OUTPUT_CHARS`], as Claude Code does.
pub fn bash_output_chars(
    cwd: &Path,
    config_dir: Option<&Path>,
    env_length: Option<&str>,
) -> Option<usize> {
    let files = [
        Some(cwd.join(".claude").join("settings.local.json")),
        Some(cwd.join(".claude").join("settings.json")),
        config_dir.map(|dir| dir.join("settings.json")),
    ];
    let set = files
        .into_iter()
        .flatten()
        .find_map(|file| {
            let text = std::fs::read_to_string(file).ok()?;
            let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
            settings.get("bashOutputMaxChars")?.as_u64()
        })
        .or_else(|| env_length?.trim().parse().ok())?;
    let chars = usize::try_from(set).unwrap_or(usize::MAX);
    (chars > 0).then(|| chars.clamp(tmrw_tools::MIN_OUTPUT_CHARS, tmrw_tools::MAX_OUTPUT_CHARS))
}

/// `shell_environment_policy` of the user's settings file; a repository cannot set it, since
/// its `set` would put variables in every command.
pub fn shell_environment_policy(config_dir: Option<&Path>) -> Option<tmrw_tools::EnvPolicy> {
    let text = std::fs::read_to_string(config_dir?.join("settings.json")).ok()?;
    let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
    tmrw_tools::EnvPolicy::from_settings(settings.get("shell_environment_policy")?)
}

/// Codex's `sandbox_mode` and `sandbox_workspace_write` of the user's settings file, as
/// `(read_only, writable_roots, network_access)`; the file of a repository cannot widen the sandbox.
pub fn codex_sandbox(config_dir: Option<&Path>) -> (bool, Vec<std::path::PathBuf>, bool) {
    let settings = config_dir
        .and_then(|dir| std::fs::read_to_string(dir.join("settings.json")).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .unwrap_or_default();
    let block = settings.get("sandbox_workspace_write");
    let roots = block
        .and_then(|block| block.get("writable_roots"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|root| root.as_str().map(std::path::PathBuf::from))
        .filter(|root| root.is_absolute())
        .collect();
    let network = block
        .and_then(|block| block.get("network_access"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let read_only = settings
        .get("sandbox_mode")
        .and_then(serde_json::Value::as_str)
        == Some("read-only");
    (read_only, roots, network)
}

/// `exclude_tmpdir_env_var` and `exclude_slash_tmp` of Codex's `sandbox_workspace_write`, in the
/// user's settings file.
pub fn codex_temporary_exclusions(config_dir: Option<&Path>) -> (bool, bool) {
    let block = config_dir
        .and_then(|dir| std::fs::read_to_string(dir.join("settings.json")).ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|settings| settings.get("sandbox_workspace_write").cloned());
    let flag = |name: &str| {
        block
            .as_ref()
            .and_then(|block| block.get(name))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    (flag("exclude_tmpdir_env_var"), flag("exclude_slash_tmp"))
}

/// Whether Bash reports the files a command changed (`bashEditDiffEnabled`), as Claude Code
/// decides: `CLAUDE_CODE_BASH_EDIT_DIFF` (`env_value`) first; then `false` in any settings file
/// turns it off; only the user's file can turn it on; off otherwise.
pub fn bash_edit_diff(cwd: &Path, config_dir: Option<&Path>, env_value: Option<&str>) -> bool {
    match env_value
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("1" | "true" | "yes" | "on") => return true,
        Some("0" | "false" | "no" | "off") => return false,
        _ => {}
    }
    let set = |file: Option<std::path::PathBuf>| {
        let text = std::fs::read_to_string(file?).ok()?;
        let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
        settings.get("bashEditDiffEnabled")?.as_bool()
    };
    let user = set(config_dir.map(|dir| dir.join("settings.json")));
    let project = [
        cwd.join(".claude").join("settings.local.json"),
        cwd.join(".claude").join("settings.json"),
    ]
    .into_iter()
    .any(|file| set(Some(file)) == Some(false));
    user == Some(true) && !project
}

/// Runs `command` on the files of `store`; returns the exit code.
pub fn run(
    command: ConfigCommand,
    store: &SettingsStore,
    lang: Lang,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let result = match command {
        ConfigCommand::List { objective } => list(store, lang, objective.as_deref(), out),
        ConfigCommand::Get { key, objective } => get(store, &key, objective.as_deref(), out),
        ConfigCommand::Set { key, value, scope } => set(store, &key, &value, &scope, out),
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            let _ = writeln!(err, "Error: {message}");
            1
        }
    }
}

fn list(
    store: &SettingsStore,
    lang: Lang,
    objective: Option<&str>,
    out: &mut impl Write,
) -> Result<(), String> {
    for (group, settings) in store.list(objective).map_err(|error| error.to_string())? {
        write_line(out, group.name(lang))?;
        for effective in settings {
            let setting = effective.setting();
            write_line(
                out,
                &format!(
                    "  {} = {}  [{}]  {}",
                    setting.key(),
                    effective.shown(),
                    origin(&effective, None),
                    setting.label(lang),
                ),
            )?;
        }
    }
    Ok(())
}

fn get(
    store: &SettingsStore,
    key: &str,
    objective: Option<&str>,
    out: &mut impl Write,
) -> Result<(), String> {
    let effective = store
        .get(key, objective)
        .map_err(|error| error.to_string())?;
    write_line(
        out,
        &format!(
            "{key} = {}  [{}]",
            effective.shown(),
            origin(&effective, Some(store))
        ),
    )
}

fn set(
    store: &SettingsStore,
    key: &str,
    value: &str,
    scope: &Scope,
    out: &mut impl Write,
) -> Result<(), String> {
    store
        .set(key, value, scope)
        .map_err(|error: SettingsError| error.to_string())?;
    write_line(
        out,
        &format!("{key} set in {scope}: {}", store.file_of(scope).display()),
    )?;
    // A more specific scope may still decide what applies.
    let objective = match scope {
        Scope::Objective(id) => Some(id.as_str()),
        _ => None,
    };
    let effective = store
        .get(key, objective)
        .map_err(|error| error.to_string())?;
    if effective.decided_by() != Some(scope) {
        write_line(
            out,
            &format!(
                "Note: {key} = {} is in effect here: {}",
                effective.shown(),
                origin(&effective, Some(store))
            ),
        )?;
    }
    Ok(())
}

/// Where a value comes from: `default`, or the scopes, with their files when `store` is given.
fn origin(effective: &Effective, store: Option<&SettingsStore>) -> String {
    match effective.origin() {
        Origin::Default => "default".to_owned(),
        Origin::Scopes(scopes) => scopes
            .iter()
            .map(|scope| match store {
                Some(store) => format!("{scope}: {}", store.file_of(scope).display()),
                None => scope.to_string(),
            })
            .collect::<Vec<_>>()
            .join(" + "),
    }
}

fn write_line(out: &mut impl Write, line: &str) -> Result<(), String> {
    writeln!(out, "{line}").map_err(|error| format!("cannot write: {error}"))
}

#[cfg(test)]
mod tests {
    use tmrw_config::Schema;

    use super::*;

    struct Setup {
        user: tempfile::TempDir,
        project: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                user: tempfile::tempdir().unwrap(),
                project: tempfile::tempdir().unwrap(),
            }
        }

        fn run(&self, command: ConfigCommand) -> (i32, String, String) {
            let store =
                SettingsStore::open(Schema::builtin(), self.project.path(), self.user.path());
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run(command, &store, Lang::En, &mut out, &mut err);
            (
                code,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        }
    }

    #[test]
    fn the_budget_of_the_group_comes_between_the_user_and_the_project() {
        let setup = Setup::new();
        let budget = || {
            session_budget(setup.project.path(), setup.user.path(), None, Some(2.0))
        };
        assert_eq!(budget(), Some(2.0), "the group without any file");
        setup.run(set("budget", "1", "user"));
        assert_eq!(budget(), Some(2.0), "the group wins over the user");
        setup.run(set("budget", "3", "project"));
        assert_eq!(budget(), Some(3.0), "the project wins over the group");
    }

    fn set(key: &str, value: &str, scope: &str) -> ConfigCommand {
        ConfigCommand::Set {
            key: key.into(),
            value: value.into(),
            scope: scope.parse().unwrap(),
        }
    }

    fn get(key: &str) -> ConfigCommand {
        ConfigCommand::Get {
            key: key.into(),
            objective: None,
        }
    }

    #[test]
    fn a_value_set_is_read_back_with_its_provenance() {
        let setup = Setup::new();

        let (code, out, _) = setup.run(get("account"));
        assert_eq!(
            (code, out.as_str()),
            (0, "account = (not set)  [default]\n")
        );

        let (code, out, _) = setup.run(set("account", "max", "user"));
        assert_eq!(code, 0);
        assert!(out.starts_with("account set in user: "), "{out}");
        assert!(!out.contains("Note"), "{out}");

        let (_, out, _) = setup.run(get("account"));
        assert!(out.starts_with("account = max  [user: "), "{out}");

        // The project overrides the user; setting the user's again says so.
        setup.run(set("account", "ultra", "project"));
        let (_, out, _) = setup.run(get("account"));
        assert!(out.starts_with("account = ultra  [project: "), "{out}");
        let (_, out, _) = setup.run(set("account", "pro", "user"));
        assert!(
            out.contains("Note: account = ultra is in effect here: project: "),
            "{out}"
        );
    }

    #[test]
    fn an_invalid_set_fails_with_the_reason_and_writes_nothing() {
        let setup = Setup::new();

        let (code, out, err) = setup.run(set("account", "", "user"));
        assert_eq!((code, out.as_str()), (1, ""));
        assert!(
            err.starts_with("Error: `account`: expected a text"),
            "{err}"
        );

        let (code, _, err) = setup.run(set("nope", "1", "user"));
        assert_eq!(code, 1);
        assert!(err.contains("not a setting"), "{err}");

        let (code, _, err) = setup.run(set("account", "x", "objective:o1"));
        assert_eq!(code, 1);
        assert!(
            err.contains("cannot be set in the scope objective:o1"),
            "{err}"
        );

        assert!(!setup.user.path().join("tmrw.jsonc").exists());
    }

    #[test]
    fn the_list_shows_the_groups_the_values_and_the_labels() {
        let setup = Setup::new();
        setup.run(set("account", "max", "user"));

        let (code, out, _) = setup.run(ConfigCommand::List { objective: None });

        assert_eq!(code, 0);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "Accounts");
        assert_eq!(lines[1], "  account = max  [user]  Default account");
        assert_eq!(lines[2], "Models and endpoints");
        assert_eq!(
            lines[3],
            "  endpoints = (not set)  [default]  Compatible endpoints"
        );
        assert_eq!(lines[4], "  router.mode = shadow  [default]  Router");
        assert_eq!(
            lines[5],
            "  local_model = auto  [default]  Recommended local model"
        );
        assert_eq!(
            lines[6],
            "  alwaysThinkingEnabled = true  [default]  Thinking"
        );
        assert_eq!(lines[7], "  fastMode = false  [default]  Fast mode");
        assert_eq!(lines[8], "Context");
        assert!(lines[9].starts_with("  context = "), "{out}");
        assert_eq!(lines[10], "Agents and parallelism");
        assert!(
            out.contains("  workers = auto  [default]  Worker threads"),
            "{out}"
        );
    }

    #[test]
    fn an_auto_setting_shows_its_resolved_value_beside_auto() {
        let setup = Setup::new();
        let machine = tmrw_config::Machine::new(
            8,
            Some(tmrw_config::Memory::new(16_000, 9_000)),
            None,
            None,
            vec![],
        );
        let store = SettingsStore::open(Schema::builtin(), setup.project.path(), setup.user.path())
            .with_machine(machine);
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let code = run(get("subagents"), &store, Lang::En, &mut out, &mut err);
        assert_eq!(code, 0);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "subagents = auto (7)  [default]\n"
        );

        run(
            set("subagents", "3", "user"),
            &store,
            Lang::En,
            &mut Vec::new(),
            &mut err,
        );
        let mut out = Vec::new();
        run(get("subagents"), &store, Lang::En, &mut out, &mut err);
        assert!(
            String::from_utf8(out)
                .unwrap()
                .starts_with("subagents = 3  [user: ")
        );
    }

    #[test]
    fn the_tuning_of_a_session_follows_the_files_of_its_variables() {
        let setup = Setup::new();
        let vars = std::collections::HashMap::from([
            (
                "XDG_CONFIG_HOME".to_owned(),
                setup.user.path().display().to_string(),
            ),
            (
                "XDG_DATA_HOME".to_owned(),
                setup.user.path().display().to_string(),
            ),
            (
                "XDG_STATE_HOME".to_owned(),
                setup.user.path().display().to_string(),
            ),
        ]);
        let config = setup.user.path().join("tmrw");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("tmrw.jsonc"), r#"{ "subagents": 3 }"#).unwrap();

        assert_eq!(subagent_limit(setup.project.path(), &vars), 3);
        assert!(subagent_limit(setup.project.path(), &std::collections::HashMap::new()) >= 1);
    }

    #[test]
    fn the_edit_diff_is_turned_on_by_the_user_or_the_variable_and_off_by_any_file() {
        let (project, user) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let write = |dir: &Path, value: bool| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(
                dir.join("settings.json"),
                format!(r#"{{ "bashEditDiffEnabled": {value} }}"#),
            )
            .unwrap();
        };
        let on = |var: Option<&str>| bash_edit_diff(project.path(), Some(user.path()), var);
        assert!(!on(None), "off by default");
        assert!(on(Some("1")));
        write(&project.path().join(".claude"), true);
        assert!(!on(None), "the project's settings cannot turn it on");
        write(user.path(), true);
        assert!(on(None));
        write(&project.path().join(".claude"), false);
        assert!(!on(None), "a false anywhere turns it off");
        assert!(on(Some("true")), "the variable comes first");
        assert!(!on(Some("0")));
    }
}

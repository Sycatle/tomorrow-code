//! `tmrw config`: reads and writes the settings of the schema of `tmrw-config`, which holds the
//! checks. This module only turns commands into calls and the answers into lines.

use std::io::Write;

use tmrw_config::{Effective, Lang, Origin, Scope, SettingsError, SettingsStore};

use crate::cli::ConfigCommand;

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
    }
}

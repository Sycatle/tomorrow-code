//! `tmrw policy check`: what the `.rules` files of execpolicy say of a command.

use std::path::{Path, PathBuf};

use tmrw_policy::ExecRules;

use crate::trust::PROJECT_RULES;

/// The JSON of `codex execpolicy check` for `command`. Without `files`, the rules are those of
/// `~/.codex/rules` and of the project, trusted or not: the person asks for them.
///
/// # Errors
/// A message for the user: a rules file that cannot be read or is not valid.
pub fn run(
    files: &[PathBuf],
    cwd: &Path,
    home: Option<&str>,
    command: &[String],
    pretty: bool,
) -> Result<String, String> {
    let files = if files.is_empty() {
        let mut found = home
            .map(|home| ExecRules::files_in(&Path::new(home).join(".codex/rules")))
            .unwrap_or_default();
        found.extend(ExecRules::files_in(&cwd.join(PROJECT_RULES)));
        found
    } else {
        files.to_vec()
    };
    let mut rules = ExecRules::default();
    for file in &files {
        rules.read(file)?;
    }
    let out = rules.check(command);
    let text = if pretty {
        serde_json::to_string_pretty(&out)
    } else {
        serde_json::to_string(&out)
    };
    text.map_err(|error| error.to_string())
}

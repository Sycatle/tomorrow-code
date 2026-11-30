//! The allow rules a person adds while a call waits for them: the rule that stands for a call, and
//! the `.tmrw/tmrw.local.jsonc` of the project that keeps it, with the rule format of Claude Code.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// Longest summary of a call shown to the person asked.
const SUMMARY_CHARS: usize = 300;
/// Commands whose first word runs another command: a prefix rule on them would allow anything.
const WRAPPERS: [&str; 11] = [
    "sh", "bash", "zsh", "eval", "exec", "sudo", "env", "xargs", "nohup", "time", "watch",
];
/// Programs whose second word is the command that matters: `git log`, not `git`.
const SUBCOMMANDS: [&str; 16] = [
    "git",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "cargo",
    "go",
    "docker",
    "kubectl",
    "make",
    "gh",
    "uv",
    "pip",
    "brew",
    "systemctl",
    "just",
];
const FILE_TOOLS: [&str; 7] = [
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "MultiEdit",
    "Glob",
    "Grep",
];

/// The call in a line, for the person who is asked about it.
pub(super) fn summarize(tool: &str, input: &Value) -> String {
    let text = [
        "command",
        "file_path",
        "notebook_path",
        "path",
        "url",
        "query",
        "skill",
        "pattern",
    ]
    .iter()
    .find_map(|key| input.get(key).and_then(Value::as_str))
    .map_or_else(
        || {
            if input.is_null() {
                tool.to_owned()
            } else {
                input.to_string()
            }
        },
        str::to_owned,
    );
    text.chars().take(SUMMARY_CHARS).collect()
}

/// The allow rule that lets the same calls run without asking again, if one can be told without
/// allowing more than the call is: a command prefix, a host, a tool. `None` for a compound
/// command, a program that runs others, and a file outside the working directory.
pub(super) fn rule_for(tool: &str, input: &Value, cwd: &Path) -> Option<String> {
    match tool {
        "Bash" => bash_rule(input.get("command")?.as_str()?),
        "WebFetch" => Some(format!(
            "WebFetch(domain:{})",
            host(input.get("url")?.as_str()?)?
        )),
        tool if FILE_TOOLS.contains(&tool) => {
            let path = ["file_path", "notebook_path", "path"]
                .iter()
                .find_map(|key| input.get(key).and_then(Value::as_str));
            let inside = path.is_none_or(|path| inside(cwd, path));
            inside.then(|| tool.to_owned())
        }
        tool => Some(tool.to_owned()),
    }
}

fn bash_rule(command: &str) -> Option<String> {
    let command = command.trim();
    if command.chars().any(|ch| "&|;$`()<>\\\n*\"'".contains(ch)) {
        return None;
    }
    let mut words = command.split_whitespace();
    let program = words.next()?;
    if WRAPPERS.contains(&program) || program.contains(['/', '=']) {
        return None;
    }
    // `git:*` would allow every subcommand: such a program needs the one that matters.
    let prefix = if SUBCOMMANDS.contains(&program) {
        let sub = words.next().filter(|sub| !sub.starts_with('-'))?;
        format!("{program} {sub}")
    } else {
        program.to_owned()
    };
    Some(format!("Bash({prefix}:*)"))
}

/// The host of a URL, without scheme, credentials, port and path.
fn host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    (!host.is_empty()).then_some(host)
}

fn inside(cwd: &Path, path: &str) -> bool {
    let path = cwd.join(path);
    path.starts_with(cwd)
        && !path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
}

/// What `.gitignore` gets for the personal file, which is not for the repository.
const IGNORED: &str = ".tmrw/tmrw.local.jsonc";

/// The `.tmrw/tmrw.local.jsonc` of a project: the personal file of tmrw, never `.claude/` (ADR
/// 0019).
#[derive(Debug, Clone)]
pub(super) struct LocalSettings {
    cwd: PathBuf,
    path: PathBuf,
}

impl LocalSettings {
    pub(super) fn of(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_path_buf(),
            path: cwd.join(IGNORED),
        }
    }

    /// Adds `rule` to `permissions.allow`, keeping the rest of the file as it is (its comments
    /// are not kept). A file that is not a JSON object is left alone. The first write of a
    /// project that is a git repository also adds the file to its `.gitignore`.
    ///
    /// # Errors
    /// A message for the person: the file cannot be read, understood or written.
    pub(super) fn allow(&self, rule: &str) -> Result<(), String> {
        let shown = self.path.display();
        let (mut settings, existed) = match std::fs::read_to_string(&self.path) {
            Ok(text) => (
                serde_json::from_str::<Value>(&tmrw_config::jsonc_to_json(&text)).map_err(
                    |error| format!("{shown} is not valid JSONC ({error}); left as it is"),
                )?,
                true,
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (json!({}), false),
            Err(error) => return Err(format!("cannot read {shown}: {error}")),
        };
        let allow = settings
            .as_object_mut()
            .map(|root| root.entry("permissions").or_insert_with(|| json!({})))
            .and_then(Value::as_object_mut)
            .map(|permissions| permissions.entry("allow").or_insert_with(|| json!([])))
            .and_then(Value::as_array_mut)
            .ok_or_else(|| format!("{shown} does not hold `permissions.allow` as a list"))?;
        if allow.iter().any(|entry| entry == rule) {
            return Ok(());
        }
        allow.push(json!(rule));
        let mut text =
            serde_json::to_string_pretty(&settings).map_err(|error| error.to_string())?;
        text.push('\n');
        replace(&self.path, &text).map_err(|error| format!("cannot write {shown}: {error}"))?;
        if !existed {
            self.ignore()
                .map_err(|error| format!("cannot update .gitignore: {error}"))?;
        }
        Ok(())
    }

    /// Adds the file to the `.gitignore` of the working directory, when a git repository holds it
    /// and the file is not already named there.
    fn ignore(&self) -> std::io::Result<()> {
        if !self.cwd.ancestors().any(|dir| dir.join(".git").exists()) {
            return Ok(());
        }
        let path = self.cwd.join(".gitignore");
        let (mut text, existed) = match std::fs::read_to_string(&path) {
            Ok(text) => (text, true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (String::new(), false),
            Err(error) => return Err(error),
        };
        if text
            .lines()
            .any(|line| matches!(line.trim(), IGNORED | "/.tmrw/tmrw.local.jsonc"))
        {
            return Ok(());
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(IGNORED);
        text.push('\n');
        replace(&path, &text)?;
        if !existed {
            // A file the repository shares is not private like the temporary file it came from.
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
        }
        Ok(())
    }
}

/// Through a file of the same directory, renamed over the old one: a failure leaves the file as
/// it was.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, text.as_bytes())?;
    if let Ok(existing) = std::fs::metadata(path) {
        file.as_file().set_permissions(existing.permissions())?;
    }
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/work/app";

    fn rule(tool: &str, input: Value) -> Option<String> {
        rule_for(tool, &input, Path::new(CWD))
    }

    #[test]
    fn a_simple_command_gets_a_prefix_rule_and_a_compound_one_gets_none() {
        let bash = |command: &str| rule("Bash", json!({ "command": command }));
        assert_eq!(bash("ls -la"), Some("Bash(ls:*)".into()));
        assert_eq!(bash("git log --oneline"), Some("Bash(git log:*)".into()));
        assert_eq!(bash("git -C x log"), None);
        assert_eq!(bash("git"), None);
        assert_eq!(bash("cargo test -p a"), Some("Bash(cargo test:*)".into()));
        assert_eq!(bash("ls && rm -rf x"), None);
        assert_eq!(bash("cat $(whoami)"), None);
        assert_eq!(bash("echo 'a'"), None);
        assert_eq!(bash("sudo ls"), None);
        assert_eq!(bash("./run.sh"), None);
        assert_eq!(bash("FOO=1 make"), None);
    }

    #[test]
    fn a_file_tool_is_ruled_by_its_name_inside_the_working_directory_only() {
        let inside = json!({ "file_path": "src/a.rs" });
        assert_eq!(rule("Edit", inside), Some("Edit".into()));
        assert_eq!(
            rule("Write", json!({ "file_path": "/work/app/b.txt" })),
            Some("Write".into())
        );
        assert_eq!(rule("Write", json!({ "file_path": "/etc/passwd" })), None);
        assert_eq!(rule("Edit", json!({ "file_path": "../x" })), None);
    }

    #[test]
    fn a_fetch_is_ruled_by_its_host_and_any_other_tool_by_its_name() {
        assert_eq!(
            rule(
                "WebFetch",
                json!({ "url": "https://user@docs.rs:8080/a?b=1" })
            ),
            Some("WebFetch(domain:docs.rs)".into())
        );
        assert_eq!(rule("WebFetch", json!({ "url": "" })), None);
        assert_eq!(
            rule("mcp__git__status", json!({})),
            Some("mcp__git__status".into())
        );
    }

    #[test]
    fn a_call_is_summed_up_by_what_it_acts_on() {
        assert_eq!(
            summarize("Bash", &json!({ "command": "ls", "description": "d" })),
            "ls"
        );
        assert_eq!(summarize("Edit", &json!({ "file_path": "/a" })), "/a");
        assert_eq!(
            summarize("TodoWrite", &json!({ "todos": [] })),
            "{\"todos\":[]}"
        );
        assert_eq!(summarize("Task", &Value::Null), "Task");
        let long = "x".repeat(1_000);
        assert_eq!(summarize("Bash", &json!({ "command": long })).len(), 300);
    }

    #[test]
    fn the_rule_joins_the_settings_without_touching_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".tmrw/tmrw.local.jsonc");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            r#"{ "model": "opus", /* mine */ "permissions": { "deny": ["Bash(rm:*)"], "allow": ["Read"], }, "env": { "A": "1" } }"#,
        )
        .unwrap();
        let settings = LocalSettings::of(dir.path());

        settings.allow("Bash(git log:*)").unwrap();
        settings.allow("Bash(git log:*)").unwrap();

        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({
                "model": "opus",
                "permissions": { "deny": ["Bash(rm:*)"], "allow": ["Read", "Bash(git log:*)"] },
                "env": { "A": "1" },
            })
        );
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.find("model") < text.find("permissions"), "{text}");
        assert!(text.ends_with("}\n"));
    }

    #[test]
    fn a_missing_file_is_created_with_the_rule_and_a_broken_one_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".tmrw/tmrw.local.jsonc");
        let settings = LocalSettings::of(dir.path());

        settings.allow("Edit").unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved, json!({ "permissions": { "allow": ["Edit"] } }));
        assert!(!dir.path().join(".claude").exists(), "never `.claude/`");

        for broken in ["{ nope", "[]", r#"{ "permissions": { "allow": "Edit" } }"#] {
            std::fs::write(&file, broken).unwrap();
            assert!(settings.allow("Write").is_err(), "{broken}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
        }
    }

    #[test]
    fn the_first_write_in_a_git_repository_ignores_the_file_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let ignore = dir.path().join(".gitignore");
        std::fs::write(&ignore, "target").unwrap();
        let settings = LocalSettings::of(dir.path());

        settings.allow("Edit").unwrap();
        settings.allow("Write").unwrap();

        assert_eq!(
            std::fs::read_to_string(&ignore).unwrap(),
            "target\n.tmrw/tmrw.local.jsonc\n"
        );

        // Already named: left as it is.
        let named = tempfile::tempdir().unwrap();
        std::fs::create_dir(named.path().join(".git")).unwrap();
        std::fs::write(named.path().join(".gitignore"), "/.tmrw/tmrw.local.jsonc\n").unwrap();
        LocalSettings::of(named.path()).allow("Edit").unwrap();
        assert_eq!(
            std::fs::read_to_string(named.path().join(".gitignore")).unwrap(),
            "/.tmrw/tmrw.local.jsonc\n"
        );
    }

    #[test]
    fn outside_a_git_repository_no_gitignore_is_made() {
        let dir = tempfile::tempdir().unwrap();
        LocalSettings::of(dir.path()).allow("Edit").unwrap();
        assert!(!dir.path().join(".gitignore").exists());
    }
}

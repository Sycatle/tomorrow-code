//! The allow rules a person adds while a call waits for them: the rule that stands for a call, and
//! the `.claude/settings.local.json` of the project that keeps it, in the format of Claude Code.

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

/// The `.claude/settings.local.json` of a project.
#[derive(Debug, Clone)]
pub(super) struct LocalSettings {
    path: PathBuf,
}

impl LocalSettings {
    pub(super) fn of(cwd: &Path) -> Self {
        Self {
            path: cwd.join(".claude").join("settings.local.json"),
        }
    }

    /// Adds `rule` to `permissions.allow`, keeping the rest of the file as it is. A file that is
    /// not a JSON object is left alone.
    ///
    /// # Errors
    /// A message for the person: the file cannot be read, understood or written.
    pub(super) fn allow(&self, rule: &str) -> Result<(), String> {
        let shown = self.path.display();
        let mut settings = match std::fs::read_to_string(&self.path) {
            Ok(json) => serde_json::from_str::<Value>(&json)
                .map_err(|error| format!("{shown} is not valid JSON ({error}); left as it is"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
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
        self.write(&settings)
            .map_err(|error| format!("cannot write {shown}: {error}"))
    }

    /// Through a file of the same directory, renamed over the old one: a failure leaves the
    /// settings as they were.
    fn write(&self, settings: &Value) -> std::io::Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut text = serde_json::to_string_pretty(settings).map_err(std::io::Error::other)?;
        text.push('\n');
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        if let Ok(existing) = std::fs::metadata(&self.path) {
            file.as_file().set_permissions(existing.permissions())?;
        }
        file.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }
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
        let file = dir.path().join(".claude/settings.local.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            r#"{ "model": "opus", "permissions": { "deny": ["Bash(rm:*)"], "allow": ["Read"] }, "env": { "A": "1" } }"#,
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
        let file = dir.path().join(".claude/settings.local.json");
        let settings = LocalSettings::of(dir.path());

        settings.allow("Edit").unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved, json!({ "permissions": { "allow": ["Edit"] } }));

        for broken in ["{ nope", "[]", r#"{ "permissions": { "allow": "Edit" } }"#] {
            std::fs::write(&file, broken).unwrap();
            assert!(settings.allow("Write").is_err(), "{broken}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
        }
    }
}

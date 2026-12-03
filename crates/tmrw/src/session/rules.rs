//! The allow rules a person adds while a call waits for them: the rule that stands for a call, and
//! the file of tmrw that keeps it (`.tmrw/tmrw.local.jsonc` of the project, or the user's
//! `tmrw.jsonc`), with the rule format of Claude Code.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tmrw_config::Document;

/// Longest summary of a call shown to the person asked.
const SUMMARY_CHARS: usize = 300;
/// Commands whose first word runs another command: no rule is offered for them.
const WRAPPERS: [&str; 11] = [
    "sh", "bash", "zsh", "eval", "exec", "sudo", "env", "xargs", "nohup", "time", "watch",
];
/// Programs a prefix rule may allow whatever their arguments: they inspect, they neither run
/// another program nor write a file the arguments name. Any other program gets a rule for the
/// exact command, so that `find -exec`, `timeout`, `nice`, `ssh` or `python` allow nothing more
/// than what the person saw.
const SAFE_PREFIXES: [&str; 23] = [
    "ls", "cat", "head", "tail", "wc", "pwd", "echo", "grep", "which", "whoami", "stat", "du",
    "df", "diff", "basename", "dirname", "realpath", "uname", "id", "true", "false", "printf",
    "nproc",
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
const READ_TOOLS: [&str; 3] = ["Read", "Glob", "Grep"];
/// The tools that change one file, which a rule names by its path (`Edit(path)` covers them all).
const EDIT_TOOLS: [&str; 4] = ["Edit", "Write", "NotebookEdit", "MultiEdit"];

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
/// allowing more than the call is: a command prefix for a program known to be safe and the exact
/// command for any other, a host, a file, a tool. `None` for a compound command, a program that
/// runs others, a patch, and a file outside the working directory.
pub fn rule_for(tool: &str, input: &Value, cwd: &Path) -> Option<String> {
    match tool {
        "Bash" => bash_rule(input.get("command")?.as_str()?),
        // The same command prefix, for monitors only.
        "Monitor" => bash_rule(input.get("command")?.as_str()?)
            .map(|rule| rule.replacen("Bash(", "Monitor(", 1)),
        "WebFetch" => Some(format!(
            "WebFetch(domain:{})",
            host(input.get("url")?.as_str()?)?
        )),
        tool if EDIT_TOOLS.contains(&tool) => {
            let path = ["file_path", "notebook_path"]
                .iter()
                .find_map(|key| input.get(key).and_then(Value::as_str))?;
            edit_rule(cwd, path)
        }
        tool if READ_TOOLS.contains(&tool) => {
            let path = ["file_path", "path"]
                .iter()
                .find_map(|key| input.get(key).and_then(Value::as_str));
            let inside = path.is_none_or(|path| inside(cwd, path));
            inside.then(|| tool.to_owned())
        }
        // A patch names several files, and a rule per path cannot tell which.
        "apply_patch" => None,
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
    if SUBCOMMANDS.contains(&program) {
        return Some(match words.next().filter(|sub| !sub.starts_with('-')) {
            Some(sub) => format!("Bash({program} {sub}:*)"),
            None => format!("Bash({command})"),
        });
    }
    // The arguments of any other program may run more than what was asked about.
    Some(match SAFE_PREFIXES.contains(&program) {
        true => format!("Bash({program}:*)"),
        false => format!("Bash({command})"),
    })
}

/// `Edit(//path)`: the file only, inside the working directory. `Edit` covers `Write`,
/// `NotebookEdit` and `MultiEdit` alike. `None` when the path holds what a rule would read as a
/// pattern.
fn edit_rule(cwd: &Path, path: &str) -> Option<String> {
    if !inside(cwd, path) {
        return None;
    }
    let absolute = cwd.join(path);
    let text = absolute.to_str()?;
    if text.contains(['*', '?', '[', ']', '{', '}', '(', ')', '\\', '!']) {
        return None;
    }
    Some(format!("Edit(/{text})"))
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

/// A settings file of tmrw that keeps the allow rules a person gives, never one of `.claude/`
/// (ADR 0019).
#[derive(Debug, Clone)]
pub(super) struct RuleFile {
    path: PathBuf,
    kind: RuleFileKind,
}

#[derive(Debug, Clone)]
enum RuleFileKind {
    /// `.tmrw/tmrw.local.jsonc` of the project in this folder: kept out of git, and replaced
    /// rather than followed when it is a link, since a cloned repository may bring one.
    Local { cwd: PathBuf },
    /// The user's `tmrw.jsonc`: a link (dotfiles) is followed, the user made it.
    User,
    /// `.tmrw/tmrw.jsonc` of the project: the file the team shares.
    Project,
}

impl RuleFile {
    /// The shared file of the project rooted at `cwd`.
    pub(super) fn project(cwd: &Path) -> Self {
        Self {
            path: cwd.join(".tmrw/tmrw.jsonc"),
            kind: RuleFileKind::Project,
        }
    }

    /// The personal file of the project rooted at `cwd`.
    pub(super) fn local(cwd: &Path) -> Self {
        Self {
            path: cwd.join(IGNORED),
            kind: RuleFileKind::Local {
                cwd: cwd.to_path_buf(),
            },
        }
    }

    /// The `tmrw.jsonc` of the user's folder of tmrw (`~/.config/tmrw`).
    pub(super) fn user(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join("tmrw.jsonc"),
            kind: RuleFileKind::User,
        }
    }

    /// Adds `rule` to `permissions.allow`, keeping the rest of the file as it is, comments
    /// included (those inside the list are not kept). A file that is not a JSON object is left
    /// alone. The local file is also added to the `.gitignore` of a project that is a git
    /// repository, each time since it may have been removed there; a failure of that does not
    /// fail the saving of the rule.
    ///
    /// # Errors
    /// A message for the person: the file cannot be read, understood or written, or it is the
    /// local file and git tracks it, so that a rule written there would go to the repository.
    pub(super) fn allow(&self, rule: &str) -> Result<(), String> {
        self.add("allow", rule)
    }

    /// The path of the file.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// [`Self::allow`] for the list `key` of `permissions`: `allow`, `ask` or `deny`.
    pub(super) fn add(&self, key: &str, rule: &str) -> Result<(), String> {
        self.edit(key, |list| {
            let new = !list.iter().any(|entry| entry == rule);
            if new {
                list.push(json!(rule));
            }
            new
        })
    }

    /// Takes `rule` out of the list `key` of `permissions`; whether it was there.
    pub(super) fn remove(&self, key: &str, rule: &str) -> Result<bool, String> {
        let mut found = false;
        self.edit(key, |list| {
            let before = list.len();
            list.retain(|entry| entry != rule);
            found = list.len() != before;
            found
        })?;
        Ok(found)
    }

    /// Changes the list `key` of `permissions` with `change`, which says whether it changed it;
    /// writes the file only then.
    fn edit(&self, key: &str, change: impl FnOnce(&mut Vec<Value>) -> bool) -> Result<(), String> {
        self.edit_list(["permissions", key], change)
    }

    /// Sets `section.key` to `value`.
    pub(super) fn set(&self, path: [&str; 2], value: Value) -> Result<(), String> {
        self.edit_at(path, |current| {
            Ok((current != Some(&value)).then_some(value))
        })
    }

    /// Changes the list at `path` with `change`, which says whether it changed it.
    pub(super) fn edit_list(
        &self,
        path: [&str; 2],
        change: impl FnOnce(&mut Vec<Value>) -> bool,
    ) -> Result<(), String> {
        let shown = self.path.display().to_string();
        self.edit_at(path, |current| {
            let mut list = match current {
                None => Vec::new(),
                Some(Value::Array(list)) => list.clone(),
                Some(_) => {
                    return Err(format!(
                        "{shown} does not hold `{}.{}` as a list",
                        path[0], path[1]
                    ));
                }
            };
            Ok(change(&mut list).then_some(Value::Array(list)))
        })
    }

    /// Replaces the value at `path` with what `change` gives for the one there, if it gives one;
    /// writes the file only then.
    fn edit_at(
        &self,
        path: [&str; 2],
        change: impl FnOnce(Option<&Value>) -> Result<Option<Value>, String>,
    ) -> Result<(), String> {
        let target = match self.kind {
            RuleFileKind::User => std::fs::canonicalize(&self.path).unwrap_or(self.path.clone()),
            RuleFileKind::Local { .. } | RuleFileKind::Project => self.path.clone(),
        };
        let shown = self.path.display();
        if let RuleFileKind::Local { cwd } = &self.kind
            && tracked(cwd)
        {
            return Err(format!(
                "{shown} is tracked by git, so a rule written there would be shared with the \
                 repository; untrack it (git rm --cached {IGNORED}) to keep rules in it"
            ));
        }
        // A local file that is a link is not read: it is replaced, so that a cloned repository
        // gets neither the content nor the permissions of what it points at copied in.
        let linked = matches!(self.kind, RuleFileKind::Local { .. })
            && std::fs::symlink_metadata(&target).is_ok_and(|meta| meta.file_type().is_symlink());
        let read = match linked {
            true => Err(std::io::ErrorKind::NotFound.into()),
            false => std::fs::read_to_string(&target),
        };
        let text = match read {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("cannot read {shown}: {error}")),
        };
        let json = tmrw_config::jsonc_to_json(&text);
        let settings = match json.trim() {
            "" => json!({}),
            json => serde_json::from_str::<Value>(json)
                .map_err(|error| format!("{shown} is not valid JSONC ({error}); left as it is"))?,
        };
        if !settings.is_object() || settings.get(path[0]).is_some_and(|p| !p.is_object()) {
            return Err(format!("{shown} does not hold `{}` as an object", path[0]));
        }
        if let Some(value) = change(settings.pointer(&format!("/{}/{}", path[0], path[1])))? {
            let mut document = Document::new(text);
            document
                .set(&path, &value)
                .map_err(|error| format!("cannot update {shown}: {error}"))?;
            replace(&target, document.text())
                .map_err(|error| format!("cannot write {shown}: {error}"))?;
        }
        // The rule is saved: the `.gitignore` is a courtesy that may fail on its own.
        if let RuleFileKind::Local { cwd } = &self.kind {
            let _ = ignore(cwd);
        }
        Ok(())
    }
}

/// Whether git tracks the local file of the project in `cwd`. Without git, or outside a
/// repository, it does not.
fn tracked(cwd: &Path) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["ls-files", "--error-unmatch", "--", IGNORED])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Adds the local file to the `.gitignore` of `cwd`, when a git repository holds it and the file
/// is not already named there.
fn ignore(cwd: &Path) -> std::io::Result<()> {
    if !cwd.ancestors().any(|dir| dir.join(".git").exists()) {
        return Ok(());
    }
    let path = cwd.join(".gitignore");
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

/// Through a file of the same directory, renamed over the old one: a failure leaves the file as
/// it was.
fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, text.as_bytes())?;
    if let Ok(existing) = std::fs::symlink_metadata(path).and_then(|meta| match meta.is_symlink() {
        true => Err(std::io::ErrorKind::NotFound.into()),
        false => Ok(meta),
    }) {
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
        assert_eq!(bash("git -C x log"), Some("Bash(git -C x log)".into()));
        assert_eq!(bash("git"), Some("Bash(git)".into()));
        assert_eq!(bash("cargo test -p a"), Some("Bash(cargo test:*)".into()));
        assert_eq!(bash("ls && rm -rf x"), None);
        assert_eq!(bash("cat $(whoami)"), None);
        assert_eq!(bash("echo 'a'"), None);
        assert_eq!(bash("sudo ls"), None);
        assert_eq!(bash("./run.sh"), None);
        assert_eq!(bash("FOO=1 make"), None);
    }

    #[test]
    fn only_a_program_known_to_be_safe_gets_a_prefix_rule_any_other_gets_its_exact_command() {
        let bash = |command: &str| rule("Bash", json!({ "command": command }));
        for command in [
            "timeout 5 rm -rf build",
            "nice -n 5 make",
            "ssh host ls",
            "find . -exec rm {} +",
            "python script.py",
            "rg --pre ./evil x",
            "node -e foo",
        ] {
            assert_eq!(bash(command), Some(format!("Bash({command})")), "{command}");
        }
        assert_eq!(bash("  grep -rn foo src "), Some("Bash(grep:*)".into()));
        assert_eq!(bash("sudo ls"), None);
        assert_eq!(bash("bash -c ls"), None);
    }

    #[test]
    fn an_edit_tool_is_ruled_by_the_path_of_its_file_inside_the_working_directory_only() {
        let inside = json!({ "file_path": "src/a.rs" });
        assert_eq!(
            rule("Edit", inside),
            Some("Edit(//work/app/src/a.rs)".into())
        );
        assert_eq!(
            rule("Write", json!({ "file_path": "/work/app/b.txt" })),
            Some("Edit(//work/app/b.txt)".into())
        );
        assert_eq!(
            rule("NotebookEdit", json!({ "notebook_path": "n.ipynb" })),
            Some("Edit(//work/app/n.ipynb)".into())
        );
        assert_eq!(rule("Write", json!({ "file_path": "/etc/passwd" })), None);
        assert_eq!(rule("Edit", json!({ "file_path": "../x" })), None);
        assert_eq!(rule("Edit", json!({ "file_path": "a/*.rs" })), None);
        assert_eq!(rule("Edit", json!({ "file_path": "a(1).rs" })), None);
        assert_eq!(rule("Edit", json!({})), None);
        assert_eq!(
            rule("apply_patch", json!({ "input": "*** Begin Patch" })),
            None
        );
    }

    #[test]
    fn a_read_tool_is_ruled_by_its_name_inside_the_working_directory_only() {
        assert_eq!(
            rule("Read", json!({ "file_path": "src/a.rs" })),
            Some("Read".into())
        );
        assert_eq!(rule("Grep", json!({ "path": "/etc" })), None);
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
        let settings = RuleFile::local(dir.path());

        settings.allow("Bash(git log:*)").unwrap();
        settings.allow("Bash(git log:*)").unwrap();

        let text = std::fs::read_to_string(&file).unwrap();
        let saved: Value = serde_json::from_str(&tmrw_config::jsonc_to_json(&text)).unwrap();
        assert_eq!(
            saved,
            json!({
                "model": "opus",
                "permissions": { "deny": ["Bash(rm:*)"], "allow": ["Read", "Bash(git log:*)"] },
                "env": { "A": "1" },
            })
        );
        assert!(text.find("model") < text.find("permissions"), "{text}");
        assert!(text.contains("/* mine */"), "the comments stay: {text}");
    }

    #[test]
    fn a_local_file_that_git_tracks_is_left_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()
                .is_ok_and(|output| output.status.success())
        };
        if !git(&["init", "-q"]) {
            eprintln!("skipped: git is not installed");
            return;
        }
        let file = dir.path().join(IGNORED);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{}\n").unwrap();
        let settings = RuleFile::local(dir.path());
        // Not tracked yet: the rule is saved.
        settings.allow("Edit").unwrap();
        assert!(git(&["add", "-f", IGNORED]));

        let refused = settings.allow("Write").unwrap_err();
        assert!(refused.contains("is tracked by git"), "{refused}");
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(!kept.contains("Write"), "{kept}");
    }

    #[test]
    fn the_gitignore_is_seen_to_each_time_and_its_failure_does_not_lose_the_rule() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let settings = RuleFile::local(dir.path());
        settings.allow("Edit").unwrap();
        let ignore = dir.path().join(".gitignore");
        assert!(
            std::fs::read_to_string(&ignore)
                .unwrap()
                .contains("tmrw.local")
        );

        // Removed since: put back by the next rule, and by one that is already there.
        std::fs::remove_file(&ignore).unwrap();
        settings.allow("Edit").unwrap();
        assert!(
            std::fs::read_to_string(&ignore)
                .unwrap()
                .contains("tmrw.local")
        );

        // A `.gitignore` that cannot be written (a directory): the rule is saved all the same.
        std::fs::remove_file(&ignore).unwrap();
        std::fs::create_dir(&ignore).unwrap();
        settings.allow("Write").unwrap();
        let saved = std::fs::read_to_string(dir.path().join(".tmrw/tmrw.local.jsonc")).unwrap();
        assert!(saved.contains("\"Write\""), "{saved}");
    }

    #[test]
    fn a_missing_file_is_created_with_the_rule_and_a_broken_one_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".tmrw/tmrw.local.jsonc");
        let settings = RuleFile::local(dir.path());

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
        let settings = RuleFile::local(dir.path());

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
        RuleFile::local(named.path()).allow("Edit").unwrap();
        assert_eq!(
            std::fs::read_to_string(named.path().join(".gitignore")).unwrap(),
            "/.tmrw/tmrw.local.jsonc\n"
        );
    }

    #[test]
    fn outside_a_git_repository_no_gitignore_is_made() {
        let dir = tempfile::tempdir().unwrap();
        RuleFile::local(dir.path()).allow("Edit").unwrap();
        assert!(!dir.path().join(".gitignore").exists());
    }

    #[test]
    fn a_local_file_that_is_a_link_is_replaced_and_a_user_file_that_is_one_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere.json");
        std::fs::write(&elsewhere, r#"{ "secret": "x" }"#).unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(project.join(".tmrw")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, project.join(IGNORED)).unwrap();

        RuleFile::local(&project).allow("Edit").unwrap();

        let local = std::fs::read_to_string(project.join(IGNORED)).unwrap();
        assert!(!local.contains("secret"), "{local}");
        assert_eq!(
            std::fs::read_to_string(&elsewhere).unwrap(),
            r#"{ "secret": "x" }"#
        );

        let dotfiles = dir.path().join("dotfiles.jsonc");
        std::fs::write(&dotfiles, "{}").unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::os::unix::fs::symlink(&dotfiles, config.join("tmrw.jsonc")).unwrap();

        RuleFile::user(&config).allow("Edit").unwrap();

        assert!(
            std::fs::symlink_metadata(config.join("tmrw.jsonc"))
                .unwrap()
                .is_symlink()
        );
        assert!(std::fs::read_to_string(&dotfiles).unwrap().contains("Edit"));
    }
}

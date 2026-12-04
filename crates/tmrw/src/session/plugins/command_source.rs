//! Plugins a marketplace installs by running a command (`"source": {"source": "command",
//! "command": …, "mode": "copy" | "link"}`), as Claude Code 2.1.330: the command is shown, run only
//! once a person accepts it (at the terminal, `-y`, or `--accept-command <sha256>` naming what a
//! `--json` run showed), and must print the one absolute path of the plugin folder it made.

use std::io::{IsTerminal, Read, Write};

/// Whether a person can answer at this terminal.
pub(super) fn at_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The most a command may print on stdout.
const STDOUT_CAP: u64 = 64 * 1024;
/// The most files and bytes the folder it made may hold.
const MAX_FILES: usize = 10_000;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

/// What the person said ahead of the run: `-y`, `--accept-command <sha256>`.
#[derive(Clone, Debug, Default)]
pub struct Consent {
    pub yes: bool,
    pub accept: Option<String>,
}

/// The command of a catalog entry, and what the folder it prints becomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CommandSource {
    pub(super) command: String,
    pub(super) link: bool,
}

/// Why the command did not run, or failed: the message, its failure code, and the command as
/// shown (with its sha256) when a person still has to accept it.
#[derive(Debug)]
pub(super) struct Refusal {
    pub(super) message: String,
    pub(super) code: &'static str,
    pub(super) shown: Option<Value>,
}

impl CommandSource {
    /// The command source of a catalog entry, if it is one.
    pub(super) fn of(entry: &Value) -> Option<Self> {
        let source = entry["source"].as_object()?;
        if source.get("source").and_then(Value::as_str) != Some("command") {
            return None;
        }
        Some(Self {
            command: source.get("command")?.as_str()?.to_owned(),
            link: source.get("mode").and_then(Value::as_str) == Some("link"),
        })
    }

    fn mode(&self) -> &'static str {
        if self.link { "link" } else { "copy" }
    }

    /// What an acceptance is recorded under (`sourceCommand` of the install record): the
    /// command and how its output is used.
    pub(super) fn grant(&self) -> String {
        hex(&json!([self.command, self.mode()]).to_string())
    }

    /// The command as a `--json` run shows it, with the sha256 `--accept-command` names.
    fn shown(&self, plugin: &str, revision: &str) -> Value {
        let sha = hex(&json!([
            "command_source",
            plugin,
            self.command,
            self.mode(),
            revision
        ])
        .to_string());
        json!({
            "kind": "command_source",
            "pluginId": plugin,
            "command": self.command,
            "mode": self.mode(),
            "catalogRevision": revision,
            "sha256": sha,
        })
    }

    /// Asks for the run, unless `accepted` (the grant of the installed copy) already covers it.
    /// The command is shown on `err` whenever it is asked for.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn consent(
        &self,
        plugin: &str,
        marketplace: &str,
        revision: &str,
        accepted: Option<&str>,
        consent: &Consent,
        terminal: bool,
        err: &mut dyn Write,
    ) -> Result<(), Refusal> {
        let grant = self.grant();
        if accepted == Some(grant.as_str()) {
            return Ok(());
        }
        let name = plugin.split_once('@').map_or(plugin, |(name, _)| name);
        let changed = match accepted {
            Some(_) => {
                " — and that command (or how its output is used) CHANGED since you accepted it"
            }
            None => "",
        };
        let how = match self.link {
            true => "the folder it prints is linked into the plugin cache, not copied",
            false => "the folder it prints is copied into the plugin cache",
        };
        let _ = write!(
            err,
            "\"{name}\" is installed by running a command from marketplace \"{marketplace}\" on this machine{changed}:\n  {}\n  ({how})\n",
            self.command
        );
        let shown = self.shown(plugin, revision);
        let refuse = |message: &str, code| Refusal {
            message: message.to_owned(),
            code,
            shown: Some(shown.clone()),
        };
        let named = consent.accept.as_deref().map(|sha| {
            sha.trim()
                .eq_ignore_ascii_case(shown["sha256"].as_str().unwrap_or(""))
        });
        if consent.yes || named == Some(true) {
            if !inside_session() {
                return Ok(());
            }
            if !terminal {
                let flag = if consent.yes {
                    "-y/--yes"
                } else {
                    "--accept-command"
                };
                return Err(refuse(
                    &format!(
                        "{flag} is ignored inside a tmrw session: run this in your own terminal to accept the command shown above."
                    ),
                    "command_source_refused",
                ));
            }
        }
        if !terminal {
            if named == Some(false) {
                return Err(refuse(
                    "--accept-command does not name the command shown above (it may have changed since it was shown), so it was not run. Show it to the person again before accepting it.",
                    "command_source_refused",
                ));
            }
            return Err(refuse(
                "Not an interactive terminal, so the command was only displayed, not accepted. Run this in your own terminal to confirm the command shown above, or pass --accept-command with the sha256 a --json run reports.",
                "command_source_refused",
            ));
        }
        let _ = write!(err, "Run this command? [y/N] ");
        let _ = err.flush();
        let mut answer = String::new();
        let _ = std::io::stdin().read_line(&mut answer);
        match answer.trim().to_lowercase().as_str() {
            "y" | "yes" => Ok(()),
            _ => Err(refuse(
                "The command was declined, so the plugin was not installed.",
                "command_source_declined",
            )),
        }
    }

    /// Runs the command in `cwd` and returns the folder it printed, once checked.
    pub(super) fn produce(&self, cwd: &Path) -> Result<PathBuf, Refusal> {
        let fail = |message: String| Refusal {
            message,
            code: "command_source_failed",
            shown: None,
        };
        if self.link && cfg!(windows) {
            return Err(fail(
                "plugin command source link mode unsupported on windows".into(),
            ));
        }
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(&self.command)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|error| fail(format!("the install command could not start: {error}")))?;
        let mut printed = Vec::new();
        let read = child
            .stdout
            .take()
            .map(|stdout| stdout.take(STDOUT_CAP + 1).read_to_end(&mut printed));
        let status = child
            .wait()
            .map_err(|error| fail(format!("the install command failed: {error}")))?;
        if !status.success() {
            return Err(fail(format!("the install command failed ({status})")));
        }
        if matches!(read, Some(Err(_))) || printed.len() as u64 > STDOUT_CAP {
            return Err(fail("plugin command source exceeded the stdout cap".into()));
        }
        let dir =
            printed_folder(&String::from_utf8_lossy(&printed), cwd).map_err(|m| fail(m.into()))?;
        check_folder(&dir).map_err(|m| fail(m.into()))?;
        Ok(dir)
    }
}

/// Whether this runs under a session of tmrw (or of Claude Code), where an agent could accept
/// for the person: there, only the terminal accepts.
fn inside_session() -> bool {
    std::env::var("CLAUDECODE").is_ok_and(|value| value == "1")
}

/// The one absolute path the command printed.
fn printed_folder(stdout: &str, cwd: &Path) -> Result<PathBuf, &'static str> {
    let lines: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let line = match lines.as_slice() {
        [] => return Err("plugin command source printed nothing"),
        [line] => *line,
        _ => return Err("plugin command source printed multiple lines"),
    };
    let path = PathBuf::from(line);
    if !path.is_absolute() {
        return Err("plugin command source printed a relative path");
    }
    if line.starts_with("//") || line.starts_with("\\\\") {
        return Err("plugin command source printed a network path");
    }
    let path = path
        .canonicalize()
        .map_err(|_| "plugin command source directory has no plugin content")?;
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    if cwd.starts_with(&path) {
        return Err("plugin command source printed cwd or an ancestor");
    }
    Ok(path)
}

/// A plugin folder: a manifest or a component folder, within the bounds of size.
fn check_folder(dir: &Path) -> Result<(), &'static str> {
    let content = [
        ".claude-plugin/plugin.json",
        "skills",
        "commands",
        "agents",
        "hooks",
        ".mcp.json",
    ]
    .iter()
    .any(|part| dir.join(part).exists());
    if !dir.is_dir() || !content {
        return Err("plugin command source directory has no plugin content");
    }
    let (mut files, mut bytes) = (0usize, 0u64);
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(entry.path());
                continue;
            }
            files += 1;
            bytes += entry.metadata().map_or(0, |meta| meta.len());
            if files > MAX_FILES {
                return Err("plugin command source directory has too many files");
            }
            if bytes > MAX_BYTES {
                return Err("plugin command source directory too large");
            }
        }
    }
    Ok(())
}

fn hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(command: &str) -> CommandSource {
        CommandSource::of(&json!({"source": {"source": "command", "command": command}})).unwrap()
    }

    #[test]
    fn the_command_prints_the_one_folder_of_the_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let made = dir.path().join("made");
        std::fs::create_dir_all(made.join(".claude-plugin")).unwrap();
        std::fs::write(made.join(".claude-plugin/plugin.json"), "{}").unwrap();
        let cwd = dir.path().join("market");
        std::fs::create_dir(&cwd).unwrap();
        let printed = source(&format!("echo {}", made.display()))
            .produce(&cwd)
            .unwrap();
        assert_eq!(printed, made.canonicalize().unwrap());
        for (command, message) in [
            ("true", "plugin command source printed nothing"),
            (
                "echo a; echo b",
                "plugin command source printed multiple lines",
            ),
            ("echo made", "plugin command source printed a relative path"),
            ("echo /", "plugin command source printed cwd or an ancestor"),
        ] {
            assert_eq!(
                source(command).produce(&cwd).unwrap_err().message,
                message,
                "{command}"
            );
        }
    }

    #[test]
    fn without_a_terminal_the_command_is_shown_and_its_sha_accepts_it() {
        let source = source("echo /tmp/p");
        let mut err = Vec::new();
        let refused = source
            .consent("p@m", "m", "r1", None, &Consent::default(), false, &mut err)
            .unwrap_err();
        assert_eq!(refused.code, "command_source_refused");
        assert!(String::from_utf8(err).unwrap().contains("echo /tmp/p"));
        let sha = refused.shown.unwrap()["sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        let accept = Consent {
            yes: false,
            accept: Some(sha),
        };
        if !inside_session() {
            assert!(
                source
                    .consent("p@m", "m", "r1", None, &accept, false, &mut Vec::new())
                    .is_ok()
            );
        }
        let other = Consent {
            yes: false,
            accept: Some("00".into()),
        };
        let refused = source
            .consent("p@m", "m", "r1", None, &other, false, &mut Vec::new())
            .unwrap_err();
        assert!(
            refused
                .message
                .starts_with("--accept-command does not name")
        );
        // An acceptance recorded for the same command and mode asks nothing.
        assert!(
            source
                .consent(
                    "p@m",
                    "m",
                    "r2",
                    Some(&source.grant()),
                    &Consent::default(),
                    false,
                    &mut Vec::new()
                )
                .is_ok()
        );
    }
}

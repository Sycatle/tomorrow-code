//! Claude Code permissions, evaluated the way `claude -p` does (ADR 0005, 0010): `allow`, `ask`
//! and `deny` rules from the user, project and local settings and from the command line, a
//! permission mode, and Bash commands split into the commands they run.
//!
//! A call is refused if any deny rule hits it, then asked about if any ask rule does, then
//! allowed if a rule or the mode allows every part of it. A Bash command has one part per command
//! it runs (`&&`, `||`, `;`, `|`, `&`, newlines, `$()`, backticks, subshells, loop bodies) and one
//! per file it redirects to.
//!
//! A rule that cannot be evaluated is never lenient: a deny or ask rule covers the whole tool,
//! an allow rule covers nothing.

mod bash;
mod matching;
mod path;
mod rule;
mod sandbox;
mod units;
mod web;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub use rule::{Behavior, Source, split_entries};
pub use sandbox::{Run, SandboxSettings};

use rule::Rule;

/// What a call may do when no rule decides, as `--permission-mode` of `claude -p`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Reads inside the working directories only; everything else asks.
    Default,
    /// Also file edits inside the working directories. Bash still asks: only a rule allows it.
    AcceptEdits,
    /// Like `Default`: edits and commands stay blocked until a plan is approved.
    Plan,
    /// What would ask is denied.
    DontAsk,
    /// Everything runs, except what a deny or ask rule names.
    BypassPermissions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Needs a human; a headless run cannot ask and refuses. Holds the reason.
    Ask(String),
    /// Holds the reason.
    Deny(String),
}

#[derive(Debug, Clone)]
pub struct Policy {
    mode: Mode,
    cwd: PathBuf,
    home: Option<PathBuf>,
    /// The working directory and the additional directories, as given and with symlinks resolved.
    directories: Vec<PathBuf>,
    /// Directories whose files may be read, never edited, without asking: what tmrw itself writes
    /// for the model to read.
    read_directories: Vec<PathBuf>,
    rules: Vec<Rule>,
    sandbox: SandboxSettings,
    /// Set by whoever builds the sandbox: the settings turn it on, this says it can run.
    sandbox_available: bool,
    /// A settings file that cannot be read or parsed: nothing runs rather than run unguarded.
    broken: Option<String>,
}

impl Policy {
    pub fn new(mode: Mode, cwd: &Path, home: Option<&Path>) -> Self {
        let mut policy = Self {
            mode,
            cwd: cwd.to_path_buf(),
            home: home.map(Path::to_path_buf),
            directories: Vec::new(),
            read_directories: Vec::new(),
            rules: Vec::new(),
            sandbox: SandboxSettings::default(),
            sandbox_available: false,
            broken: None,
        };
        policy.add_directory(cwd);
        policy
    }

    pub fn add_directory(&mut self, directory: &Path) {
        let directory = path::absolute(
            &directory.to_string_lossy(),
            &self.cwd,
            self.home.as_deref(),
        );
        self.directories.push(path::resolve(&directory));
        self.directories.push(directory);
    }

    /// Lets `Read`, `Grep` and `Glob` open files under `directory` with no approval. A deny rule
    /// still applies.
    pub fn add_read_directory(&mut self, directory: &Path) {
        self.read_directories.push(path::resolve(directory));
        self.read_directories.push(directory.to_path_buf());
    }

    /// Adds command line rules, e.g. the values of `--allowedTools`: each value may hold several
    /// rules separated by commas or spaces outside parentheses.
    pub fn add_rules(&mut self, behavior: Behavior, values: &[String]) {
        let rules = values
            .iter()
            .flat_map(|value| split_entries(value))
            .filter_map(|text| Rule::parse(behavior, Source::Cli, self.cwd.clone(), &text))
            .collect::<Vec<_>>();
        self.rules.extend(rules);
    }

    /// Reads `permissions` from the content of a settings file. `anchor` is what a leading `/` in
    /// a path rule is relative to: the project directory, or `~/.claude` for the user settings.
    pub fn add_settings(
        &mut self,
        source: Source,
        anchor: &Path,
        json: &str,
    ) -> Result<(), String> {
        let settings = serde_json::from_str::<Value>(json).map_err(|error| error.to_string())?;
        if let Some(block) = settings.get("sandbox") {
            self.sandbox
                .merge(source, anchor, self.home.as_deref(), block)?;
        }
        let Some(permissions) = settings.get("permissions") else {
            return Ok(());
        };
        let permissions = permissions
            .as_object()
            .ok_or("`permissions` must be an object")?;
        let strings = |key: &str| -> Result<Vec<&str>, String> {
            let Some(list) = permissions.get(key) else {
                return Ok(Vec::new());
            };
            list.as_array()
                .and_then(|list| list.iter().map(Value::as_str).collect())
                .ok_or(format!("`permissions.{key}` must be a list of strings"))
        };
        let mut rules = Vec::new();
        for (key, behavior) in [
            ("allow", Behavior::Allow),
            ("ask", Behavior::Ask),
            ("deny", Behavior::Deny),
        ] {
            let parsed = strings(key)?
                .into_iter()
                .filter_map(|text| Rule::parse(behavior, source, anchor.to_path_buf(), text));
            rules.extend(parsed);
        }
        let directories = strings("additionalDirectories")?;
        self.rules.extend(rules);
        for directory in directories {
            self.add_directory(Path::new(directory));
        }
        Ok(())
    }

    /// Reads the three settings files of Claude Code: `settings.json` in `config_dir`
    /// (`~/.claude`), then `.claude/settings.json` and `.claude/settings.local.json` of the
    /// working directory. A missing file is skipped; an unreadable or invalid one blocks every
    /// call, since its deny rules cannot be known.
    pub fn load_settings(&mut self, config_dir: &Path) {
        let project = self.cwd.join(".claude");
        let files = [
            (Source::User, config_dir.join("settings.json"), config_dir),
            (
                Source::Project,
                project.join("settings.json"),
                self.cwd.as_path(),
            ),
            (
                Source::Local,
                project.join("settings.local.json"),
                self.cwd.as_path(),
            ),
        ];
        let mut loaded = Vec::new();
        for (source, file, anchor) in files {
            match std::fs::read_to_string(&file) {
                Ok(json) => loaded.push((source, file, anchor.to_path_buf(), json)),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    self.broken = Some(format!("cannot read {}: {error}", file.display()));
                }
            }
        }
        for (source, file, anchor, json) in loaded {
            if let Err(error) = self.add_settings(source, &anchor, &json) {
                self.broken = Some(format!("cannot use {}: {error}", file.display()));
            }
        }
    }

    pub fn check(&self, tool: &str, input: &Value) -> Decision {
        if let Some(broken) = &self.broken {
            return Decision::Deny(format!("{tool} is blocked: {broken}"));
        }
        let units = self.units(tool, input);
        for behavior in [Behavior::Deny, Behavior::Ask] {
            for unit in &units {
                let Some((rule, found)) = self.hit(behavior, unit, input) else {
                    continue;
                };
                let reason = format!(
                    "{tool} {} the rule `{}` from {}{}",
                    match (behavior, found) {
                        (Behavior::Deny, _) => "is denied by",
                        _ => "needs approval from",
                    },
                    rule.text,
                    rule.source.label(),
                    match found {
                        rule::Match::Unevaluable => ", which cannot be evaluated",
                        _ => "",
                    },
                );
                return match behavior {
                    Behavior::Deny => Decision::Deny(reason),
                    _ => self.prompt(reason),
                };
            }
        }
        if tool == "Bash" && self.escape_requested(input) {
            return self.escape_decision();
        }
        for unit in &units {
            if self.allowed_by_rule(unit, input) || self.auto_allowed(tool, input, unit) {
                continue;
            }
            if let Some(reason) = self.needs_approval(tool, unit) {
                return self.prompt(reason);
            }
        }
        Decision::Allow
    }

    fn prompt(&self, reason: String) -> Decision {
        match self.mode {
            Mode::DontAsk => {
                Decision::Deny(format!("{reason}; dontAsk mode denies what would ask"))
            }
            _ => Decision::Ask(reason),
        }
    }
}

#[cfg(test)]
mod tests;

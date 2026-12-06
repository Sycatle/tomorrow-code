//! `/add-dir <path>`: a working directory added while the session runs, as Claude Code 2.1.330
//! adds it for the session: checked with its words, given to the permissions and the MCP
//! servers, its `.claude/skills` loaded, then the `DirectoryAdded` hooks run.

use std::path::{Component, Path, PathBuf};

use tmrw_context::AddedRules;
use tmrw_hooks::{Fire, HookEvent, Hooks};
use tmrw_tools::Skills;

use super::commands::SkillSource;
use super::permissions::Permissions;

/// What `/add-dir` acts on.
#[derive(Clone)]
pub struct DirectoryAdder {
    /// The directory the session started in.
    cwd: PathBuf,
    home: Option<PathBuf>,
    permissions: Permissions,
    skills: Skills,
    source: SkillSource,
    hooks: Hooks,
    /// `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD`: the instruction files of an added
    /// directory go to the model, its rules with `paths:` to the loading on demand.
    instructions: Option<AddedRules>,
}

impl DirectoryAdder {
    pub fn new(
        cwd: PathBuf,
        home: Option<PathBuf>,
        permissions: Permissions,
        skills: Skills,
        source: SkillSource,
        hooks: Hooks,
    ) -> Self {
        Self {
            cwd,
            home,
            permissions,
            skills,
            source,
            hooks,
            instructions: None,
        }
    }

    /// The same adder, telling the model the instruction files of each directory added, and
    /// putting its rules with `paths:` in `rules`.
    pub fn with_instructions(self, rules: Option<AddedRules>) -> Self {
        Self {
            instructions: rules,
            ..self
        }
    }

    /// `/add-dir typed` for the session `session`: what the person is told. `--remember` before
    /// the path, which the terminal's dialog gives, keeps it in the local settings too.
    pub async fn add(&self, typed: &str, session: &str) -> String {
        let typed = typed.trim();
        let (remember, typed) = match typed.strip_prefix("--remember") {
            Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => {
                (true, rest.trim())
            }
            _ => (false, typed),
        };
        let absolute = match self.check(typed) {
            Ok(absolute) => absolute,
            Err((refusal, within)) => {
                // A folder inside a working directory adds nothing but its skills, as in
                // Claude Code.
                if let Some(within) = within
                    && within.join(".claude").join("skills").is_dir()
                {
                    self.source.add_directory(&within, &self.skills);
                }
                return refusal;
            }
        };
        self.permissions.add_directories([absolute.as_path()]);
        self.source.add_directory(&absolute, &self.skills);
        if let Some(rules) = &self.instructions {
            self.tell_instructions(&absolute, session, rules);
        }
        let shown = absolute.display().to_string();
        let fire = Fire::new(HookEvent::DirectoryAdded, session)
            .target("slash_command")
            .field("directory", shown.as_str())
            .field("source", "slash_command");
        let outcome = self.hooks.fire(fire).await;
        let told = outcome
            .system_messages()
            .iter()
            .map(|message| format!("DirectoryAdded hook: {message}"))
            .collect::<Vec<_>>();
        let failed = match outcome.failures() {
            0 => None,
            1 => Some("1 DirectoryAdded hook failed".to_owned()),
            count => Some(format!("{count} DirectoryAdded hooks failed")),
        };
        // As in Claude Code, what the hooks say goes to the model too, with its next call.
        if !told.is_empty() {
            self.hooks.hold(session, told.join("\n"));
        }
        let said = match remember {
            false => format!("Added {shown} as a working directory for this session"),
            true => match self.permissions.remember_directory(&absolute) {
                Ok(()) => {
                    format!("Added {shown} as a working directory and saved to local settings")
                }
                Err(error) => format!(
                    "Added {shown} as a working directory. Couldn't save it to local settings: {error}"
                ),
            },
        };
        std::iter::once(said)
            .chain(told)
            .chain(failed)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Tells the model, with its next call, the instruction files of `dir`, under the headings
    /// of the context message.
    fn tell_instructions(&self, dir: &Path, session: &str, rules: &AddedRules) {
        let sources = tmrw_context::Sources {
            managed: None,
            user_dirs: &[],
            home: self.home.as_deref(),
            cwd: &self.cwd,
            additional: &[],
            excludes: &[],
            memory: None,
            group: None,
        };
        let instructions = tmrw_context::Instructions::of_added(&sources, dir);
        rules.add(&instructions);
        if let Some(text) = instructions.render_files() {
            self.hooks.hold(session, text);
        }
    }

    /// The absolute path of `typed`, or why it cannot be added, in Claude Code's words.
    /// A folder inside a working directory comes back with the refusal.
    fn check(&self, typed: &str) -> Result<PathBuf, (String, Option<PathBuf>)> {
        if typed.is_empty() {
            return Err(("Give a directory path.".to_owned(), None));
        }
        let expanded = match (typed.strip_prefix("~/"), &self.home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ if typed == "~" => self.home.clone().unwrap_or_else(|| PathBuf::from(typed)),
            _ => PathBuf::from(typed),
        };
        let absolute = normalize(&self.cwd.join(expanded));
        match std::fs::metadata(&absolute) {
            Err(_) => return Err((format!("Path {} was not found.", absolute.display()), None)),
            Ok(meta) if !meta.is_dir() => {
                return Err((
                    format!(
                        "{typed} is not a directory. Did you mean to add the parent directory {}?",
                        absolute.parent().unwrap_or(&absolute).display()
                    ),
                    None,
                ));
            }
            Ok(_) => {}
        }
        let roots = self.permissions.working_directories();
        let Some(root) = roots.iter().find(|root| absolute.starts_with(root)) else {
            return Ok(absolute);
        };
        let original = *root == self.cwd;
        let within = (absolute != *root).then(|| absolute.clone());
        let refusal = match (absolute == *root, original) {
            (true, true) => format!("{typed} is already the current working directory."),
            (true, false) => format!("{typed} is already added as a working directory."),
            (false, original) => format!(
                "{typed} is already accessible within {} {}.",
                match original {
                    true => "the current working directory",
                    false => "the additional working directory",
                },
                root.display()
            ),
        };
        Err((refusal, within))
    }
}

/// `path` without its `.` and `..`, as `path.resolve` writes it, links left as they are.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The `additional_directories` of the `system/init` line: the working directories `added`
/// beside the start, but those that only the settings a repository delivers add
/// (`.claude/settings.json`, `.claude/settings.local.json`), as Claude Code leaves them out.
pub fn told_directories(added: &[PathBuf], root: &Path, config_dir: Option<&Path>) -> Vec<String> {
    let delivered = config_dir
        .map(|config_dir| tmrw_policy::SettingsFiles::read(root, config_dir))
        .map(|found| {
            found
                .files()
                .iter()
                .filter(|file| file.source() != tmrw_policy::Source::User)
                .filter_map(|file| serde_json::from_str::<serde_json::Value>(file.json()).ok())
                .flat_map(|json| {
                    json.pointer("/permissions/additionalDirectories")
                        .and_then(serde_json::Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(serde_json::Value::as_str)
                        .map(|dir| normalize(&root.join(dir)))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    added
        .iter()
        .filter(|dir| !delivered.contains(dir))
        .map(|dir| dir.display().to_string())
        .collect()
}

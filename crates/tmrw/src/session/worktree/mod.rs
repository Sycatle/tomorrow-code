//! `EnterWorktree` and `ExitWorktree`, with Claude Code 2.1.330's descriptions, schemas and
//! results: the session moves into a git worktree under `.claude/worktrees/` of the repository,
//! made on a branch of its own or one that already exists, and back. It works there as a
//! subagent of `isolation: "worktree"` does (see [`Permissions::enter_worktree`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tmrw_sandbox::Worktree;
use tmrw_tools::{CALLER, Tool};

use tmrw_worktree::{Request, WorktreeSettings, Worktrees, repository};

use super::agent_worktree::{WORKTREES, git};
use super::permissions::Permissions;

const ENTER: &str = "EnterWorktree";
const EXIT: &str = "ExitWorktree";

const ALREADY_IN: &str = "Already in a worktree session. Pass `path` to switch into another \
existing worktree, or use ExitWorktree to leave this one before creating a new worktree.";

const NOT_IN_A_REPOSITORY: &str = "Cannot create worktree: not in a git repository and no \
WorktreeCreate hooks are configured. Configure WorktreeCreate and WorktreeRemove hooks in \
settings.json for another version-control system.";

const NOW_WORKING: &str = "The session is now working in the worktree. Use ExitWorktree to leave \
mid-session, or exit the session to be prompted.";

const NO_SESSION: &str = "No-op: there is no active EnterWorktree session to exit. This tool only \
operates on worktrees created by EnterWorktree in the current session \u{2014} it will not touch \
worktrees created manually or in a previous session. No filesystem changes were made.";

const FROM_SUBAGENT_ENTER: &str = "EnterWorktree cannot create a worktree from a subagent with a \
cwd override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent \
session's process-wide working directory. To work in a different directory (including a \
worktree), spawn an Agent with `cwd` set to it.";

const FROM_SUBAGENT_EXIT: &str = "ExitWorktree cannot be called from a subagent with a cwd \
override (isolation: \"worktree\" or explicit cwd) \u{2014} it would mutate the parent session's \
process-wide working directory. This agent is already isolated; use Bash with `cd` for directory \
changes within it.";

const CONFIRM: &str = "Confirm with the user, then re-invoke with discard_changes: true \u{2014} \
or use action: \"keep\" to preserve the worktree.";

/// The worktree a conversation entered, and where it came from.
struct Entered {
    /// The root of the main checkout, where git runs to remove it.
    root: PathBuf,
    path: PathBuf,
    branch: Option<String>,
    /// The commit it was made from; `None` for a worktree that was there before.
    base: Option<String>,
    /// Where the conversation was before its first `EnterWorktree`.
    original: PathBuf,
}

/// The worktrees the conversations of the session entered with `EnterWorktree`, by session id.
/// The screen shows the one of the main conversation.
#[derive(Clone)]
pub(crate) struct SessionWorktrees {
    permissions: Permissions,
    service: Worktrees,
    entered: Arc<Mutex<HashMap<String, Entered>>>,
    shown: Arc<Mutex<Option<PathBuf>>>,
    /// Its tasks run in the worktree: they decide whether it can be removed.
    background: Arc<tmrw_tools::Background>,
    dir: Option<super::cd::SessionDir>,
}

fn exit(action: &str, discard_changes: bool) -> ExitInput {
    ExitInput {
        action: action.into(),
        discard_changes,
    }
}

impl SessionWorktrees {
    /// The same worktrees, telling the model of the directory it moves to as `/cd` does.
    pub(crate) fn with_dir(self, dir: super::cd::SessionDir) -> Self {
        Self {
            dir: Some(dir),
            ..self
        }
    }

    pub(crate) fn new(
        permissions: Permissions,
        service: Worktrees,
        background: Arc<tmrw_tools::Background>,
    ) -> Self {
        Self {
            permissions,
            service,
            background,
            entered: Arc::default(),
            shown: Arc::default(),
            dir: None,
        }
    }

    /// Where the main conversation works when it entered a worktree, for the screen.
    pub(crate) fn shown(&self) -> Arc<Mutex<Option<PathBuf>>> {
        self.shown.clone()
    }

    /// `EnterWorktree`, over these worktrees.
    pub(crate) fn enter_tool(&self) -> impl Tool + 'static {
        EnterWorktree(self.clone())
    }

    /// `ExitWorktree`, over these worktrees.
    pub(crate) fn exit_tool(&self) -> impl Tool + 'static {
        ExitWorktree(self.clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entered>> {
        self.entered.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn show(&self, path: Option<PathBuf>) {
        if CALLER.try_with(|caller| caller.depth == 0).unwrap_or(true) {
            *self.shown.lock().unwrap_or_else(PoisonError::into_inner) = path;
        }
    }

    async fn enter(&self, input: EnterInput) -> Result<String, String> {
        self.enter_for(caller_session(), input).await
    }

    async fn enter_for(&self, session: String, input: EnterInput) -> Result<String, String> {
        if from_subagent() {
            return Err(FROM_SUBAGENT_ENTER.into());
        }
        let current = self
            .lock()
            .get(&session)
            .map(|entered| entered.original.clone());
        let launch = self.permissions.launch_dir().to_path_buf();
        let repo = repository(&launch).await;
        let (root, git_dir, path, branch, base, verb) = match (input.name, input.path) {
            (Some(_), Some(_)) => {
                return Err("Pass either `name` or `path`, not both.".into());
            }
            (_, None) if current.is_some() => return Err(ALREADY_IN.into()),
            (name, None) => {
                let name = name.unwrap_or_else(random_name);
                check_name(&name)?;
                let branch = format!("worktree-{}", name.replace('/', "+"));
                let existing = repo
                    .as_ref()
                    .map(|(root, git_dir)| (root, git_dir, root.join(WORKTREES).join(&name)))
                    .filter(|(_, _, path)| path.is_dir());
                match existing {
                    Some((root, git_dir, path)) => {
                        let base = git(&path, &["rev-parse", "HEAD"]).await.ok();
                        (
                            root.clone(),
                            git_dir.clone(),
                            path,
                            Some(branch),
                            base,
                            "Resumed",
                        )
                    }
                    None => {
                        let made = self
                            .service
                            .create(Request {
                                owner: &session,
                                session: &session,
                                launch: &launch,
                                name: &name,
                                branch: &branch,
                                what: "worktree",
                                pooled: false,
                            })
                            .await?;
                        let git_dir = made.git_dir.unwrap_or_else(|| made.path.join(".git"));
                        (
                            made.root,
                            git_dir,
                            made.path,
                            made.branch,
                            made.base,
                            "Created",
                        )
                    }
                }
            }
            (None, Some(given)) => {
                let (root, git_dir) = repo.ok_or_else(|| NOT_IN_A_REPOSITORY.to_owned())?;
                let path = std::fs::canonicalize(launch.join(&given))
                    .map_err(|_| format!("{given} is not a worktree of this repository."))?;
                let listed = git(&root, &["worktree", "list", "--porcelain"]).await?;
                let known = listed
                    .lines()
                    .filter_map(|line| line.strip_prefix("worktree "))
                    .any(|listed| std::fs::canonicalize(listed).is_ok_and(|it| it == path));
                if !known || path == root {
                    return Err(format!(
                        "{given} does not appear in `git worktree list` of this repository: only \
                         an existing worktree can be entered with `path`."
                    ));
                }
                let branch = git(&path, &["branch", "--show-current"])
                    .await
                    .ok()
                    .filter(|branch| !branch.is_empty());
                (root, git_dir, path, branch, None, "Entered")
            }
        };
        let before = self.permissions.current_dir(&session);
        let original = current.unwrap_or_else(|| before.clone());
        if self.lock().contains_key(&session) {
            self.permissions.leave_worktree(&session);
        }
        let sandboxed = Worktree::new(&path, &git_dir).map_err(|error| error.to_string())?;
        self.permissions.enter_worktree(&session, sandboxed)?;
        self.lock().insert(
            session.clone(),
            Entered {
                root,
                path: path.clone(),
                branch: branch.clone(),
                base: base.filter(|_| verb != "Entered"),
                original,
            },
        );
        self.show(Some(path.clone()));
        self.arrived(&before, &path, &session);
        let on_branch = branch
            .map(|branch| format!(" on branch {branch}"))
            .unwrap_or_default();
        Ok(format!(
            "{verb} worktree at {}{on_branch}. {NOW_WORKING}",
            path.display()
        ))
    }

    async fn exit(&self, input: ExitInput) -> Result<String, String> {
        self.exit_for(caller_session(), input).await
    }

    async fn exit_for(&self, session: String, input: ExitInput) -> Result<String, String> {
        if from_subagent() {
            return Err(FROM_SUBAGENT_EXIT.into());
        }
        let remove = match input.action.as_str() {
            "keep" => false,
            "remove" => true,
            other => {
                return Err(format!(
                    "Unknown action \"{other}\": use \"keep\" or \"remove\"."
                ));
            }
        };
        let (path, branch, base, root, original) = {
            let entered = self.lock();
            let Some(entered) = entered.get(&session) else {
                return Err(NO_SESSION.into());
            };
            (
                entered.path.clone(),
                entered.branch.clone(),
                entered.base.clone(),
                entered.root.clone(),
                entered.original.clone(),
            )
        };
        let Some(base) = base.filter(|_| remove) else {
            if remove {
                return Err(format!(
                    "This session is not the owner of the worktree at {} \u{2014} it either \
                     entered a pre-existing worktree via EnterWorktree({{path}}) or resumed into a \
                     checkout whose liveness lock another running Claude Code session still holds \
                     \u{2014} so this tool will not remove it. Use action: \"keep\" to return to \
                     {}. If no other session is using it, remove it yourself with `git worktree \
                     remove`; while a live session's lock is present, git will refuse and name \
                     the owner.",
                    path.display(),
                    original.display()
                ));
            }
            let back = self.leave(&session);
            self.arrived(&path, &back, &session);
            let on_branch = branch
                .map(|branch| format!(" on branch {branch}"))
                .unwrap_or_default();
            return Ok(format!(
                "Exited worktree. Your work is preserved at {}{on_branch}. Session is now back in \
                 {}.",
                path.display(),
                back.display()
            ));
        };
        let running = self.background.running(&session);
        if running > 0 {
            return Err(format!(
                "{running} background task(s) may still be running in this worktree. Wait for \
                 them to finish or stop them, then try again \u{2014} or use action: \"keep\" \
                 to preserve the worktree."
            ));
        }
        let (files, commits) = work(&path, &base).await;
        let work = described(files, commits);
        if !input.discard_changes && !work.is_empty() {
            return Err(format!(
                "Worktree has {}. Removing will discard this work permanently. {CONFIRM}",
                work.join(" and ")
            ));
        }
        let back = self.leave(&session);
        self.arrived(&path, &back, &session);
        let removed = self
            .service
            .remove(&session, &root, &path, branch.as_deref())
            .await;
        if let Err(error) = removed {
            return Ok(format!(
                "Exited worktree but could not remove it. It is kept at {}: {error}. Session is \
                 now back in {}.",
                path.display(),
                back.display()
            ));
        }
        let discarded = match work.is_empty() {
            true => String::new(),
            false => format!(" Discarded {}.", work.join(" and ")),
        };
        Ok(format!(
            "Exited and removed worktree at {}.{discarded} Session is now back in {}.",
            path.display(),
            back.display()
        ))
    }

    /// The model hears of the environment and the instruction files of the directory it works
    /// in from now on, as after `/cd`.
    fn arrived(&self, before: &Path, now: &Path, session: &str) {
        if let Some(dir) = &self.dir {
            dir.arrived(before, now, session);
        }
    }

    /// The person leaves while the conversation is in a worktree: one this session made and
    /// that holds nothing is removed, one that holds work is kept or removed as they answer on
    /// the terminal (kept when there is none to ask). What is told; empty when it was in none.
    pub(crate) async fn farewell(&self, session: &str) -> String {
        let Some((path, base)) = self
            .lock()
            .get(session)
            .map(|entered| (entered.path.clone(), entered.base.clone()))
        else {
            return String::new();
        };
        let Some(base) = base else {
            return format!("Worktree kept at {}", path.display());
        };
        let (files, commits) = work(&path, &base).await;
        let held = described(files, commits);
        let mut discard = false;
        if !held.is_empty() {
            use std::io::{IsTerminal, Write};
            if !std::io::stdin().is_terminal() {
                return format!("Worktree kept at {} ({})", path.display(), held.join(", "));
            }
            eprint!(
                "Worktree {} has {}. Keep it or remove it? [K/r] ",
                path.display(),
                held.join(" and ")
            );
            let _ = std::io::stderr().flush();
            let answer = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line
            })
            .await
            .unwrap_or_default();
            if !answer.trim().to_lowercase().starts_with('r') {
                return format!("Worktree kept at {}", path.display());
            }
            discard = true;
        }
        match self.exit_for(session.into(), exit("remove", discard)).await {
            Ok(told) | Err(told) => told,
        }
    }

    /// `/worktree`: no argument or a name enters a worktree (made when there is none of that
    /// name), `exit` leaves it and keeps it, `remove` leaves it and removes it, `remove
    /// discard` even when it holds work. What the person is told.
    pub(crate) async fn command(&self, args: &str, session: &str) -> String {
        let mut words = args.split_whitespace();
        let result = match (words.next(), words.next()) {
            (Some("exit"), None) => self.exit_for(session.into(), exit("keep", false)).await,
            (Some("remove"), None) => self.exit_for(session.into(), exit("remove", false)).await,
            (Some("remove"), Some("discard")) => {
                self.exit_for(session.into(), exit("remove", true)).await
            }
            (name, None) => {
                let input = EnterInput {
                    name: name.map(str::to_owned),
                    path: None,
                };
                self.enter_for(session.into(), input).await
            }
            _ => {
                Err("Usage: /worktree [name] | /worktree exit | /worktree remove [discard]".into())
            }
        };
        result.unwrap_or_else(|error| error)
    }

    /// The conversation leaves its worktree; where it is back.
    fn leave(&self, session: &str) -> PathBuf {
        let entered = self.lock().remove(session);
        let back = self.permissions.leave_worktree(session);
        self.show(None);
        back.or(entered.map(|entered| entered.original))
            .unwrap_or_else(|| self.permissions.launch_dir().to_path_buf())
    }
}

/// The uncommitted files of the worktree at `path` and the commits made since `base`; when git
/// cannot tell, one of each, so that nothing is removed unasked.
async fn work(path: &Path, base: &str) -> (usize, usize) {
    let status = git(path, &["status", "--porcelain"]).await;
    let range = format!("{base}..HEAD");
    let commits = git(path, &["rev-list", "--count", &range]).await;
    match (status, commits) {
        (Ok(status), Ok(commits)) => (
            status
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count(),
            commits.parse().unwrap_or(1),
        ),
        _ => (1, 1),
    }
}

/// `2 commits` and `1 uncommitted file`, as Claude Code counts the work of a worktree.
fn described(files: usize, commits: usize) -> Vec<String> {
    let plural = |count: usize, one: &str| match count {
        1 => format!("1 {one}"),
        _ => format!("{count} {one}s"),
    };
    let mut work = Vec::new();
    if commits > 0 {
        work.push(plural(commits, "commit"));
    }
    if files > 0 {
        work.push(plural(files, "uncommitted file"));
    }
    work
}

/// `-w/--worktree [name]`: the worktree a session is launched in, as Claude Code 2.1.330 makes
/// it: `.claude/worktrees/<name>` of the repository, on the branch `worktree-<name>` from
/// `origin/HEAD`, else `HEAD`; one already there is resumed. At the end, a worktree the session
/// made and left unchanged is removed with its branch; one with changes is kept.
pub struct LaunchWorktree {
    root: PathBuf,
    path: PathBuf,
    name: String,
    branch: String,
    /// The commit it was made from; `None` when it was there before.
    base: Option<String>,
    service: Worktrees,
}

impl LaunchWorktree {
    /// Makes or resumes the worktree `name` (a random one when empty) of the repository of
    /// `launch`.
    ///
    /// # Errors
    /// Not in a git repository, an invalid name, or git failing.
    pub async fn open(launch: &Path, name: &str) -> Result<Self, String> {
        let (root, _) = repository(launch)
            .await
            .ok_or_else(|| NOT_IN_A_REPOSITORY.to_owned())?;
        let name = match name.trim() {
            "" => random_name(),
            name => name.to_owned(),
        };
        check_name(&name)?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let service = Worktrees::new(
            tmrw_hooks::Hooks::default(),
            WorktreeSettings::load(&root, home.as_deref()),
        );
        let path = root.join(WORKTREES).join(&name);
        let branch = format!("worktree-{}", name.replace('/', "+"));
        let base = match path.is_dir() {
            true => None,
            false => {
                let made = service
                    .create(Request {
                        owner: &name,
                        session: &name,
                        launch,
                        name: &name,
                        branch: &branch,
                        what: "worktree",
                        pooled: false,
                    })
                    .await?;
                made.base
            }
        };
        Ok(Self {
            root,
            path,
            name,
            branch,
            base,
            service,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Removes the worktree and its branch when the session made it and left it unchanged;
    /// what became of it, for the person.
    pub async fn close(self) -> String {
        let Some(base) = &self.base else {
            return format!("Worktree kept at {}", self.path.display());
        };
        let (files, commits) = work(&self.path, base).await;
        if files > 0 || commits > 0 {
            return format!(
                "Worktree kept at {} on branch {} ({})",
                self.path.display(),
                self.branch,
                described(files, commits).join(", ")
            );
        }
        let removed = self
            .service
            .remove(&self.name, &self.root, &self.path, Some(&self.branch))
            .await;
        match removed {
            Ok(()) => {
                format!("Worktree {} removed: no changes", self.name)
            }
            Err(error) => format!(
                "Cannot remove the worktree {}: {error}",
                self.path.display()
            ),
        }
    }
}

/// A name for a worktree the call names none: Claude Code picks words at random.
fn random_name() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos())
        .unwrap_or_default();
    format!(
        "worktree-{:08x}",
        nanos ^ std::process::id().rotate_left(16)
    )
}

/// Claude Code's rule for a name: letters, digits, dots, underscores and dashes in each
/// `/`-separated segment, 64 characters at most.
fn check_name(name: &str) -> Result<(), String> {
    let segment_ok = |segment: &str| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match name.len() <= 64 && name.split('/').all(segment_ok) {
        true => Ok(()),
        false => Err(format!(
            "Invalid worktree name \"{name}\": each \"/\"-separated segment may contain only \
             letters, digits, dots, underscores, and dashes; max 64 chars total."
        )),
    }
}

fn parse<T: serde::de::DeserializeOwned>(input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|error| format!("InputValidationError: {error}"))
}

fn caller_session() -> String {
    CALLER
        .try_with(|caller| caller.session.to_string())
        .unwrap_or_default()
}

fn from_subagent() -> bool {
    CALLER.try_with(|caller| caller.depth > 0).unwrap_or(false)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnterInput {
    name: Option<String>,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExitInput {
    action: String,
    #[serde(default)]
    discard_changes: bool,
}

struct EnterWorktree(SessionWorktrees);

impl Tool for EnterWorktree {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: ENTER.into(),
            description: include_str!("enter.md").into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "name": {
                        "description": "Optional name for a new worktree. Each \"/\"-separated segment may contain only letters, digits, dots, underscores, and dashes; max 64 chars total. A random name is generated if not provided. Mutually exclusive with `path`.",
                        "type": "string"
                    },
                    "path": {
                        "description": "Path to an existing worktree to switch into instead of creating a new one. Must appear in `git worktree list` for the current repo \u{2014} or, on first entry from the launch directory, for a repo nested inside it (multi-repo workspace). Mutually exclusive with `name`.",
                        "type": "string"
                    }
                },
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move { self.0.enter(parse(input)?).await })
    }
}

struct ExitWorktree(SessionWorktrees);

impl Tool for ExitWorktree {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: EXIT.into(),
            description: include_str!("exit.md").into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "action": {
                        "description": "\"keep\" leaves the worktree and branch on disk; \"remove\" deletes the worktree and, unless a hook made it or git refuses, its branch.",
                        "type": "string",
                        "enum": ["keep", "remove"]
                    },
                    "discard_changes": {
                        "description": "Required true when action is \"remove\" and the worktree has uncommitted files or unmerged commits. The tool will refuse and list them otherwise. It also removes the worktree under any task still running there, so set it only after the user has confirmed.",
                        "type": "boolean"
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move { self.0.exit(parse(input)?).await })
    }
}

/// The worktree pool of the session's repository, as `CleanWorktrees` reaches it.
pub(crate) struct PoolCleaner {
    service: Worktrees,
    root: PathBuf,
}

impl PoolCleaner {
    pub(crate) fn new(service: Worktrees, root: PathBuf) -> Self {
        Self { service, root }
    }
}

impl tmrw_core::WorktreePool for PoolCleaner {
    fn clean(&self) -> BoxFuture<'static, usize> {
        let (service, root) = (self.service.clone(), self.root.clone());
        Box::pin(async move { service.clean(&root).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_claude_code_s_rule_and_work_is_counted_in_its_words() {
        assert!(check_name("feature/a-1.b_c").is_ok());
        assert!(check_name("a b").is_err());
        assert!(check_name("a//b").is_err());
        assert!(check_name(&"x".repeat(65)).is_err());
        assert_eq!(
            described(1, 2),
            ["2 commits".to_owned(), "1 uncommitted file".to_owned()]
        );
        assert!(described(0, 0).is_empty());
    }
}

//! `/cd <path>` and `/pwd`: the session moves to another working directory and keeps its
//! conversation, as Claude Code 2.1.330's `/cd` ("Move this session to a new working
//! directory"); the model is told with its next call, in the words a `cd` of Bash gets.

use std::collections::HashMap;
use std::path::PathBuf;

use tmrw_hooks::Hooks;

use super::permissions::Permissions;

/// What `/cd` and `/pwd` act on.
#[derive(Clone)]
pub struct SessionDir {
    home: Option<PathBuf>,
    permissions: Permissions,
    hooks: Hooks,
    vars: HashMap<String, String>,
}

impl SessionDir {
    pub fn new(
        home: Option<PathBuf>,
        permissions: Permissions,
        hooks: Hooks,
        vars: HashMap<String, String>,
    ) -> Self {
        Self {
            home,
            permissions,
            hooks,
            vars,
        }
    }

    /// `/pwd`: where the session works now.
    pub fn pwd(&self, session: &str) -> String {
        self.permissions.current_dir(session).display().to_string()
    }

    /// Tells the model, with its next call, the instruction files of `dir`, the new working
    /// directory, as a change of the session: those of the launch directory are in the context
    /// already.
    fn tell_instructions(&self, dir: &std::path::Path, session: &str) {
        let launch = self.permissions.launch_dir();
        if dir == launch {
            return;
        }
        let sources = tmrw_context::Sources {
            managed: None,
            user_dirs: &[],
            home: self.home.as_deref(),
            cwd: launch,
            additional: &[],
            excludes: &[],
            memory: None,
            group: None,
        };
        if let Some(text) = tmrw_context::Instructions::of_added(&sources, dir).render_files() {
            self.hooks.hold(session, text);
        }
    }

    /// Tells the model, with its next call, that the session works in `now` since `before`: the
    /// environment and the instruction files of the new directory.
    pub(super) fn arrived(&self, before: &std::path::Path, now: &std::path::Path, session: &str) {
        let shell = self.vars.get("SHELL").map(String::as_str);
        let block = tmrw_context::Environment::new(&tmrw_context::Surroundings::probe(now, shell));
        self.hooks.hold(
            session,
            format!(
                "# Environment update (was {})\n{}",
                before.display(),
                block.render()
            ),
        );
        self.tell_instructions(now, session);
    }

    /// `/cd typed` for the session `session`: what the person is told.
    pub fn cd(&self, typed: &str, session: &str) -> String {
        let typed = typed.trim();
        if typed.is_empty() {
            return "Usage: /cd <path>".to_owned();
        }
        let before = self.permissions.current_dir(session);
        let expanded = match (typed.strip_prefix("~/"), &self.home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ if typed == "~" => self.home.clone().unwrap_or_else(|| PathBuf::from(typed)),
            _ => PathBuf::from(typed),
        };
        let target = before.join(expanded);
        if !target.exists() {
            return format!("Path {} was not found.", target.display());
        }
        match self.permissions.move_to(session, &target) {
            Ok(now) if now == before => format!("Already in {}", now.display()),
            Ok(now) => {
                self.arrived(&before, &now, session);
                let moved = format!("Moved this session to {}", now.display());
                match crate::trust::Folder::new(&now, &self.vars).known() {
                    true => moved,
                    false => format!(
                        "{moved}\nThis folder was never trusted: its hooks, MCP servers and settings \
                         stay off for this session. Open tmrw in it to review and trust them."
                    ),
                }
            }
            Err(error) => error,
        }
    }
}

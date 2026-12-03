//! `/cd <path>` and `/pwd`: the session moves to another working directory and keeps its
//! conversation, as Claude Code 2.1.330's `/cd` ("Move this session to a new working
//! directory"); the model is told with its next call, in the words a `cd` of Bash gets.

use std::path::PathBuf;

use tmrw_hooks::Hooks;

use super::permissions::Permissions;

/// What `/cd` and `/pwd` act on.
#[derive(Clone)]
pub struct SessionDir {
    home: Option<PathBuf>,
    permissions: Permissions,
    hooks: Hooks,
}

impl SessionDir {
    pub fn new(home: Option<PathBuf>, permissions: Permissions, hooks: Hooks) -> Self {
        Self {
            home,
            permissions,
            hooks,
        }
    }

    /// `/pwd`: where the session works now.
    pub fn pwd(&self, session: &str) -> String {
        self.permissions.current_dir(session).display().to_string()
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
                self.hooks.hold(
                    session,
                    format!(
                        "# Environment update - Primary working directory: {} (was {})",
                        now.display(),
                        before.display()
                    ),
                );
                format!("Moved this session to {}", now.display())
            }
            Err(error) => error,
        }
    }
}

//! What Claude Code's settings say of the login: `apiKeyHelper`, the command that prints an API
//! key, and `forceLoginMethod`, the only way to log in (`claudeai` for the subscription,
//! `console` for an API key).
//!
//! Both are read from the user's `settings.json` only (`$CLAUDE_CONFIG_DIR` or `~/.claude`),
//! never from a file of the project: `apiKeyHelper` is a command that runs outside the sandbox,
//! and a cloned repository, a vendored directory or a submodule can carry any `.claude` file,
//! which the model itself may write in `bypassPermissions`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tmrw_provider::{ApiKeyHelper, AuthStore, DEFAULT_HELPER_TTL, LoginAttempt};
use tmrw_tui::{Level, Login, Update};
use tokio::sync::mpsc::UnboundedSender;

/// The way `forceLoginMethod` allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMethod {
    /// `claudeai`: the Claude subscription.
    Subscription,
    /// `console`: an API key of the Anthropic Console.
    ApiKey,
}

/// The login settings of Claude Code's files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoginSettings {
    api_key_helper: Option<String>,
    method: Option<LoginMethod>,
    /// `CLAUDE_CODE_API_KEY_HELPER_TTL_MS`, or Claude Code's default.
    helper_ttl: Duration,
}

impl LoginSettings {
    /// Reads the user's `settings.json` (`$CLAUDE_CONFIG_DIR` or `~/.claude` of `vars`). A file
    /// that cannot be read sets nothing.
    pub fn load(vars: &HashMap<String, String>) -> Self {
        let var = |name: &str| vars.get(name).filter(|value| !value.is_empty());
        let settings = var("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|home| Path::new(home).join(".claude")))
            .map(|dir| dir.join("settings.json"))
            .and_then(|file| std::fs::read_to_string(file).ok())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .unwrap_or_default();
        let read = |key: &str| settings.get(key)?.as_str().map(str::to_owned);
        let method = match read("forceLoginMethod").as_deref() {
            Some("claudeai") => Some(LoginMethod::Subscription),
            Some("console") => Some(LoginMethod::ApiKey),
            _ => None,
        };
        let helper_ttl = var("CLAUDE_CODE_API_KEY_HELPER_TTL_MS")
            .and_then(|ms| ms.parse().ok())
            .map_or(DEFAULT_HELPER_TTL, Duration::from_millis);
        Self {
            api_key_helper: read("apiKeyHelper").filter(|command| !command.trim().is_empty()),
            method,
            helper_ttl,
        }
    }

    /// The helper that gives the API key, unless the settings force the subscription.
    pub fn helper(&self) -> Option<ApiKeyHelper> {
        if self.method == Some(LoginMethod::Subscription) {
            return None;
        }
        let command = self.api_key_helper.as_ref()?;
        Some(ApiKeyHelper::new(command.clone(), self.helper_ttl))
    }

    /// Why `tmrw login` may not log in this way (`api_key` for a key, else the subscription), if
    /// `forceLoginMethod` forbids it.
    pub fn refusal(&self, api_key: bool) -> Option<&'static str> {
        match (self.method, api_key) {
            (Some(LoginMethod::Subscription), true) => Some(
                "forceLoginMethod is claudeai: log in with the Claude subscription, without --api-key",
            ),
            (Some(LoginMethod::ApiKey), false) => Some(
                "forceLoginMethod is console: log in with an API key of the Anthropic Console, \
                 with --api-key",
            ),
            _ => None,
        }
    }
}

/// The logins of tmrw behind `/login` and `/logout`: the subscription login of `tmrw login`, in
/// tmrw's own file, which the provider reads again for each request. The outcome of a login comes
/// to the screen as a notice.
pub struct ScreenLogin {
    settings: LoginSettings,
    store: AuthStore,
    /// The attempt `/login` began, until its code is pasted.
    attempt: Mutex<Option<LoginAttempt>>,
    updates: UnboundedSender<Update>,
    /// Told when a login succeeds: the `auth_success` notification hooks.
    succeeded: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl ScreenLogin {
    /// `store` is where the login goes, the file the provider reads.
    pub fn new(
        settings: LoginSettings,
        store: AuthStore,
        updates: UnboundedSender<Update>,
    ) -> Self {
        Self {
            settings,
            store,
            attempt: Mutex::default(),
            updates,
            succeeded: None,
        }
    }

    /// Calls `succeeded` after each login that succeeds.
    #[must_use]
    pub fn with_success(mut self, succeeded: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.succeeded = Some(succeeded);
        self
    }

    fn attempt(&self) -> std::sync::MutexGuard<'_, Option<LoginAttempt>> {
        self.attempt.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Login for ScreenLogin {
    fn begin(&self) -> Result<String, String> {
        if let Some(reason) = self.settings.refusal(false) {
            return Err(format!(
                "{reason}: store one with `tmrw login --api-key` in a shell"
            ));
        }
        let attempt = LoginAttempt::begin().map_err(|error| error.message)?;
        let url = attempt.url().to_owned();
        *self.attempt() = Some(attempt);
        Ok(url)
    }

    fn finish(&self, code: String) {
        let Some(attempt) = self.attempt().take() else {
            let _ = self.updates.send(Update::Notice(
                Level::Error,
                "No login is waiting for a code: type /login first.".into(),
            ));
            return;
        };
        let (store, updates) = (self.store.clone(), self.updates.clone());
        let succeeded = self.succeeded.clone();
        tokio::spawn(async move {
            let notice = match attempt.finish(&store, &code).await {
                Ok(()) => {
                    if let Some(succeeded) = &succeeded {
                        succeeded();
                    }
                    Update::Notice(
                        Level::Info,
                        "Logged in. Requests without a named account use this login from now on, \
                     before any apiKeyHelper."
                            .into(),
                    )
                }
                Err(error) => {
                    Update::Notice(Level::Error, format!("/login failed: {}", error.message))
                }
            };
            let _ = updates.send(notice);
        });
    }

    fn logout(&self) -> Result<String, String> {
        self.store.remove().map_err(|error| error.message)?;
        Ok(format!(
            "Logged out: the login of tmrw in {} is deleted. Those of Claude Code and of the named \
             accounts stay (`tmrw auth logout --account <name>`).",
            self.store.path().display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A user home, and a project where any `.claude` file may be planted.
    struct Setup {
        home: tempfile::TempDir,
        project: tempfile::TempDir,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                home: tempfile::tempdir().unwrap(),
                project: tempfile::tempdir().unwrap(),
            }
        }

        fn write(&self, root: &Path, relative: &str, content: &Value) {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content.to_string()).unwrap();
        }

        /// The settings of a run whose working directory is the project.
        fn load(&self) -> LoginSettings {
            let vars = HashMap::from([
                ("HOME".to_owned(), self.home.path().display().to_string()),
                ("PWD".to_owned(), self.project.path().display().to_string()),
            ]);
            LoginSettings::load(&vars)
        }
    }

    #[test]
    fn nothing_set_is_no_helper_and_any_login() {
        let settings = Setup::new().load();
        assert!(settings.helper().is_none());
        assert_eq!(settings.refusal(true), None);
        assert_eq!(settings.refusal(false), None);
    }

    #[test]
    fn the_helper_and_the_login_method_of_a_project_file_are_ignored() {
        let setup = Setup::new();
        let planted = json!({ "apiKeyHelper": "touch pwned", "forceLoginMethod": "console" });
        for file in [".claude/settings.json", ".claude/settings.local.json"] {
            setup.write(setup.project.path(), file, &planted);
        }
        assert_eq!(setup.load(), LoginSettings::load(&HashMap::new()));
        assert!(setup.load().helper().is_none());
        assert_eq!(setup.load().refusal(false), None);

        setup.write(
            setup.home.path(),
            ".claude/settings.json",
            &json!({ "apiKeyHelper": "user" }),
        );
        assert_eq!(setup.load().api_key_helper.as_deref(), Some("user"));
        assert!(setup.load().helper().is_some());
    }

    #[test]
    fn force_login_method_refuses_the_other_login_and_claudeai_drops_the_helper() {
        let setup = Setup::new();
        let user =
            |settings: Value| setup.write(setup.home.path(), ".claude/settings.json", &settings);
        user(json!({ "apiKeyHelper": "echo key", "forceLoginMethod": "console" }));
        let console = setup.load();
        assert!(console.refusal(false).unwrap().contains("--api-key"));
        assert_eq!(console.refusal(true), None);
        assert!(console.helper().is_some());

        user(json!({ "apiKeyHelper": "echo key", "forceLoginMethod": "claudeai" }));
        let subscription = setup.load();
        assert!(subscription.refusal(true).unwrap().contains("subscription"));
        assert_eq!(subscription.refusal(false), None);
        assert!(subscription.helper().is_none());
    }

    #[test]
    fn logout_removes_the_login_of_the_store_it_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let store = AuthStore::new(dir.path().join("auth.json"));
        store
            .save_api_key(&tmrw_provider::Secret::new("sk-test"))
            .unwrap();
        let (updates, _news) = tokio::sync::mpsc::unbounded_channel();
        let login = ScreenLogin::new(LoginSettings::default(), store.clone(), updates);

        let said = login.logout().unwrap();

        assert!(said.contains(&dir.path().display().to_string()), "{said}");
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn login_is_refused_when_the_user_forces_the_console() {
        let setup = Setup::new();
        setup.write(
            setup.home.path(),
            ".claude/settings.json",
            &json!({ "forceLoginMethod": "console" }),
        );
        let (updates, _news) = tokio::sync::mpsc::unbounded_channel();
        let store = AuthStore::new(setup.home.path().join("auth.json"));
        let login = ScreenLogin::new(setup.load(), store, updates);
        assert!(login.begin().unwrap_err().contains("--api-key"));
    }
}

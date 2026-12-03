//! `apiKeyHelper`, as in Claude Code: a shell command whose output is the API key. The key is kept
//! for a while, then the command runs again; a key the API refuses is forgotten at once. One run
//! at a time: the requests (subagents included) that need a key while it runs wait for its key.
//! What the command writes on stderr may hold secrets: it goes to the log, cut short, and never
//! into an error, which the journal would keep.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::auth::auth_error;
use crate::{ProviderError, Secret};

/// How long Claude Code keeps the key of the helper unless `CLAUDE_CODE_API_KEY_HELPER_TTL_MS`
/// says otherwise.
pub const DEFAULT_HELPER_TTL: Duration = Duration::from_secs(5 * 60);
/// How long the command may run before it is killed: Claude Code 2.1.330 gives it 600 000 ms.
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(600);
/// How much of the command's stderr the log keeps.
const STDERR_CHARS: usize = 200;

/// The command that prints the API key, and the key it printed last while it is fresh.
#[derive(Clone)]
pub struct ApiKeyHelper {
    command: String,
    ttl: Duration,
    timeout: Duration,
    kept: Arc<Mutex<Option<(Secret, Instant)>>>,
    /// Held while the command runs.
    running: Arc<tokio::sync::Mutex<()>>,
}

impl std::fmt::Debug for ApiKeyHelper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiKeyHelper")
            .field("command", &self.command)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl ApiKeyHelper {
    /// `command` runs in `sh -c`, at most [`HELPER_TIMEOUT`]; its key is kept `ttl` long.
    pub fn new(command: impl Into<String>, ttl: Duration) -> Self {
        Self::with_timeout(command, ttl, HELPER_TIMEOUT)
    }

    /// As [`Self::new`], the command killed after `timeout`.
    pub fn with_timeout(command: impl Into<String>, ttl: Duration, timeout: Duration) -> Self {
        Self {
            command: command.into(),
            ttl,
            timeout,
            kept: Arc::default(),
            running: Arc::default(),
        }
    }

    /// The key the command printed, run again when the one it printed last is too old.
    ///
    /// # Errors
    /// An `Auth` error: the command cannot run, takes too long, fails or prints nothing.
    pub async fn key(&self) -> Result<Secret, ProviderError> {
        if let Some(key) = self.fresh() {
            return Ok(key);
        }
        let _running = self.running.lock().await;
        // Another request ran the command while this one waited.
        if let Some(key) = self.fresh() {
            return Ok(key);
        }
        let key = self.run().await?;
        *self.lock() = Some((key.clone(), Instant::now()));
        Ok(key)
    }

    /// Drops the kept key, which the API refused: the next request runs the command again.
    pub fn forget(&self) {
        *self.lock() = None;
    }

    fn fresh(&self) -> Option<Secret> {
        match &*self.lock() {
            Some((key, at)) if at.elapsed() < self.ttl => Some(key.clone()),
            _ => None,
        }
    }

    async fn run(&self) -> Result<Secret, ProviderError> {
        let mut plain = tokio::process::Command::new("sh");
        plain.arg("-c").arg(&self.command);
        let child = tmrw_sandbox::MemoryCap::confined(tmrw_sandbox::ProcessClass::Helper, plain)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(self.timeout, child)
            .await
            .map_err(|_| {
                auth_error(format!(
                    "apiKeyHelper did not answer within {} s",
                    self.timeout.as_secs()
                ))
            })?
            .map_err(|error| auth_error(format!("apiKeyHelper cannot run: {error}")))?;
        if !output.status.success() {
            let stderr: String = String::from_utf8_lossy(&output.stderr)
                .trim()
                .chars()
                .take(STDERR_CHARS)
                .collect();
            tracing::warn!(status = %output.status, %stderr, "apiKeyHelper failed");
            return Err(auth_error(format!(
                "apiKeyHelper failed ({}); the start of its stderr is in tmrw.log",
                output.status
            )));
        }
        let key = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if key.is_empty() {
            return Err(auth_error("apiKeyHelper printed no key"));
        }
        Ok(Secret::new(key))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(Secret, Instant)>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_key_is_the_trimmed_output_and_is_kept_until_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("count");
        // Each run appends a line: the number of lines is the number of runs.
        let helper = ApiKeyHelper::new(
            format!("echo run >> '{}'; printf ' sk-test \\n'", count.display()),
            Duration::from_secs(60),
        );
        assert_eq!(helper.key().await.unwrap().expose(), "sk-test");
        assert_eq!(helper.key().await.unwrap().expose(), "sk-test");
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 1);

        helper.forget();
        helper.key().await.unwrap();
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 2);
    }

    #[tokio::test]
    async fn a_failing_or_silent_command_is_an_auth_error() {
        let failing = ApiKeyHelper::new("echo sk-secret-in-stderr >&2; exit 3", DEFAULT_HELPER_TTL);
        let error = failing.key().await.unwrap_err();
        assert_eq!(error.kind, crate::ErrorKind::Auth);
        assert!(
            error.message.contains("exit status: 3"),
            "{}",
            error.message
        );
        assert!(
            !error.message.contains("sk-secret"),
            "stderr stays out of the error"
        );

        let silent = ApiKeyHelper::new("true", DEFAULT_HELPER_TTL);
        assert!(silent.key().await.unwrap_err().message.contains("no key"));
    }

    #[tokio::test]
    async fn a_command_that_hangs_is_killed_at_the_timeout() {
        let slow =
            ApiKeyHelper::with_timeout("sleep 5", DEFAULT_HELPER_TTL, Duration::from_millis(100));
        let started = Instant::now();
        let error = slow.key().await.unwrap_err();
        assert!(
            error.message.contains("did not answer"),
            "{}",
            error.message
        );
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn requests_that_need_a_key_at_once_share_one_run() {
        let dir = tempfile::tempdir().unwrap();
        let count = dir.path().join("count");
        let helper = ApiKeyHelper::new(
            format!("echo run >> '{}'; sleep 0.2; echo sk-test", count.display()),
            Duration::from_secs(60),
        );
        let keys = futures::future::join_all((0..5).map(|_| helper.key())).await;
        assert!(
            keys.iter()
                .all(|key| key.as_ref().unwrap().expose() == "sk-test")
        );
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 1);
    }
}

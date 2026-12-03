use std::time::Duration;

/// `timeout_ms` when the call gives none, as in Claude Code 2.1.330.
const DEFAULT_TIMEOUT: Duration = Duration::from_millis(30_000);
/// The largest `timeout_ms` Claude Code 2.1.330 accepts.
const MAX_TIMEOUT: Duration = Duration::from_millis(600_000);

/// One REPL call's input: the code, and the bound on its own running time.
#[derive(Debug, Clone)]
pub struct Script {
    code: String,
    timeout: Duration,
}

impl Script {
    /// `timeout_ms` above the maximum is brought down to it.
    pub fn new(code: impl Into<String>, timeout_ms: Option<u64>) -> Self {
        let timeout = timeout_ms.map_or(DEFAULT_TIMEOUT, |ms| {
            Duration::from_millis(ms).min(MAX_TIMEOUT)
        });
        Self {
            code: code.into(),
            timeout,
        }
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_defaults_and_is_capped() {
        assert_eq!(Script::new("1", None).timeout(), DEFAULT_TIMEOUT);
        assert_eq!(
            Script::new("1", Some(5)).timeout(),
            Duration::from_millis(5)
        );
        assert_eq!(Script::new("1", Some(10_000_000)).timeout(), MAX_TIMEOUT);
    }
}

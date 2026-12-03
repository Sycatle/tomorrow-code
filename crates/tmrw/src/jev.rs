//! Jev, TypeSafe's structured classifier, as one service shared by the whole process: a single
//! HTTP client, a time limit on every question, and a circuit breaker. The judge of the gray zone
//! asks it today; the Router's signals, the classifier of the auto mode and the guard against
//! injection will ask the same service. Each consumer keeps its own mode (`off`, `shadow`, `on`)
//! and its own journal: the service only answers, or says why it could not.
//!
//! While the breaker is open, Jev is absent: questions fail at once, without a request, and the
//! consumers fall back on the small model of the session's provider, as without `TYPESAFE_API_KEY`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Failures in a row that open the breaker.
const TRIP_AFTER: u32 = 3;
/// How long an open breaker keeps Jev out before one question tries it again.
const COOL_DOWN: Duration = Duration::from_secs(60);

/// Where the service is and who calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Endpoint {
    url: String,
    key: String,
    model: String,
}

impl Endpoint {
    /// `TYPESAFE_API_KEY` is required; `TMRW_JEV_URL` and `TMRW_JEV_MODEL` override the service
    /// and its model.
    fn from_vars(vars: &HashMap<String, String>) -> Option<Self> {
        let set = |name: &str| vars.get(name).filter(|value| !value.is_empty()).cloned();
        let base = set("TMRW_JEV_URL").unwrap_or_else(|| "https://api.typesafe.ai".into());
        Some(Self {
            url: format!("{}/v1/systemone", base.trim_end_matches('/')),
            key: set("TYPESAFE_API_KEY")?,
            model: set("TMRW_JEV_MODEL").unwrap_or_else(|| "jev-latest".into()),
        })
    }
}

/// The circuit breaker: closed while Jev answers, open for [`COOL_DOWN`] after [`TRIP_AFTER`]
/// failures in a row, then half open, letting one question through to close it again.
#[derive(Debug, Default)]
struct Breaker {
    failures: u32,
    open_until: Option<Instant>,
}

impl Breaker {
    /// Whether a question may go to Jev now. Past the cool-down, the breaker lets questions
    /// through again; the first failure reopens it.
    fn admits(&self, now: Instant) -> bool {
        self.open_until.is_none_or(|until| now >= until)
    }

    fn succeeded(&mut self) {
        if self.open_until.take().is_some() {
            tracing::info!(target: "tmrw::jev", "Jev answers again, breaker closed");
        }
        self.failures = 0;
    }

    fn failed(&mut self, now: Instant) {
        self.failures += 1;
        if self.failures >= TRIP_AFTER {
            if self.open_until.is_none() {
                tracing::warn!(
                    target: "tmrw::jev",
                    failures = self.failures, cool_down_s = COOL_DOWN.as_secs(),
                    "Jev keeps failing, breaker open: the small model takes over"
                );
            }
            self.open_until = Some(now + COOL_DOWN);
        }
    }
}

/// Why Jev gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JevError {
    /// The breaker is open: no request was made.
    Absent,
    /// The request failed, ran out of time or came back unusable.
    Failed(String),
}

impl std::fmt::Display for JevError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Absent => f.write_str("Jev is unavailable (breaker open)"),
            Self::Failed(error) => f.write_str(error),
        }
    }
}

/// The Jev service of the process.
#[derive(Debug)]
pub struct Jev {
    client: reqwest::Client,
    endpoint: Endpoint,
    breaker: Mutex<Breaker>,
}

/// The one service of the process, with the endpoint it was made for.
static SHARED: Mutex<Option<Arc<Jev>>> = Mutex::new(None);

impl Jev {
    /// The service of the process for the run's variables `vars`; `None` without
    /// `TYPESAFE_API_KEY`. Sessions that name the same endpoint share one client and one breaker.
    #[must_use]
    pub fn shared(vars: &HashMap<String, String>) -> Option<Arc<Self>> {
        let endpoint = Endpoint::from_vars(vars)?;
        let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(jev) = shared.as_ref().filter(|jev| jev.endpoint == endpoint) {
            return Some(jev.clone());
        }
        let jev = Arc::new(Self {
            client: reqwest::Client::new(),
            endpoint,
            breaker: Mutex::default(),
        });
        *shared = Some(jev.clone());
        Some(jev)
    }

    /// Whether Jev may be asked now, or the breaker keeps it out.
    #[must_use]
    pub fn available(&self) -> bool {
        self.breaker().admits(Instant::now())
    }

    /// Asks Jev `questions` about `state` within `timeout`: the `answers` object it gave back.
    /// Every failure, timeout included, counts toward the breaker.
    ///
    /// # Errors
    /// [`JevError::Absent`] while the breaker is open, [`JevError::Failed`] otherwise.
    pub async fn ask(
        &self,
        state: &str,
        questions: Value,
        timeout: Duration,
    ) -> Result<Value, JevError> {
        if !self.available() {
            return Err(JevError::Absent);
        }
        let asked = tokio::time::timeout(timeout, self.request(state, questions))
            .await
            .unwrap_or_else(|_| {
                Err(format!(
                    "Jev gave no answer within {} ms",
                    timeout.as_millis()
                ))
            });
        let mut breaker = self.breaker();
        match asked {
            Ok(answers) => {
                breaker.succeeded();
                Ok(answers)
            }
            Err(error) => {
                breaker.failed(Instant::now());
                Err(JevError::Failed(error))
            }
        }
    }

    async fn request(&self, state: &str, questions: Value) -> Result<Value, String> {
        let body = json!({
            "state": state,
            "model": self.endpoint.model,
            "questions": questions,
        });
        let response = self
            .client
            .post(&self.endpoint.url)
            .bearer_auth(&self.endpoint.key)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|error| format!("Jev request failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("Jev returned HTTP {}", response.status().as_u16()));
        }
        let mut answer = response
            .bytes()
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .ok_or("Jev response unusable")?;
        match answer.get_mut("answers").map(Value::take) {
            Some(answers @ Value::Object(_)) => Ok(answers),
            _ => Err("Jev response unusable".into()),
        }
    }

    fn breaker(&self) -> std::sync::MutexGuard<'_, Breaker> {
        self.breaker.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_breaker_opens_after_failures_in_a_row_and_lets_one_try_after_the_cool_down() {
        let now = Instant::now();
        let mut breaker = Breaker::default();
        breaker.failed(now);
        breaker.failed(now);
        breaker.succeeded();
        breaker.failed(now);
        breaker.failed(now);
        assert!(breaker.admits(now));
        breaker.failed(now);
        assert!(!breaker.admits(now));
        assert!(breaker.admits(now + COOL_DOWN));
        breaker.failed(now + COOL_DOWN);
        assert!(!breaker.admits(now + COOL_DOWN));
        breaker.succeeded();
        assert!(breaker.admits(now));
    }

    #[test]
    fn sessions_with_the_same_endpoint_share_the_service() {
        let vars = HashMap::from([("TYPESAFE_API_KEY".to_owned(), "k".to_owned())]);
        let first = Jev::shared(&vars).unwrap();
        assert!(Arc::ptr_eq(&first, &Jev::shared(&vars).unwrap()));
        assert!(Jev::shared(&HashMap::new()).is_none());
    }
}

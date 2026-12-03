//! Retries of a request that failed before it was answered, as Claude Code makes them: up to
//! `CLAUDE_CODE_MAX_RETRIES` times with a growing wait, and, with `CLAUDE_CODE_RETRY_WATCHDOG`,
//! without anyone watching: 429 and 529 are waited out within `…_MAX_WAIT_MS`, a usage limit of
//! the subscription within `…_MAX_USAGE_LIMIT_WAIT_MS`, checked again every
//! `…_USAGE_LIMIT_RECHECK_MS`. A spending limit or credits run out fail at once. Each wait is
//! told as a [`StreamEvent::Quota`] the host prints as a `rate_limit_event`, again every 30 s.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};

use crate::{
    Capabilities, Compacted, ContentBlock, Effort, ErrorKind, Provider, ProviderError, Quota,
    Request, StreamEvent, SystemNotice,
};

/// What a failed request may wait for before it is sent again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryPolicy {
    max_retries: u32,
    /// The whole wait a run of 529 may take outside the watchdog.
    overloaded_max_wait: Option<Duration>,
    watchdog: Option<Watchdog>,
}

/// The unattended waits of `CLAUDE_CODE_RETRY_WATCHDOG`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Watchdog {
    /// `…_SCOPE=capacity`: only the 529 are waited out, a 429 is retried as usual.
    capacity_only: bool,
    max_wait: Duration,
    usage_limit_max_wait: Duration,
    usage_limit_recheck: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: Self::MAX_RETRIES,
            overloaded_max_wait: None,
            watchdog: None,
        }
    }
}

impl RetryPolicy {
    const MAX_RETRIES: u32 = 10;
    const BASE_DELAY: Duration = Duration::from_millis(500);
    const MAX_DELAY: Duration = Duration::from_secs(32);
    /// The longest single wait of the watchdog.
    const WATCHDOG_MAX_DELAY: Duration = Duration::from_secs(5 * 60);
    const WATCHDOG_MAX_WAIT: Duration = Duration::from_secs(6 * 60 * 60);
    const USAGE_LIMIT_RECHECK: Duration = Duration::from_secs(5 * 60);
    /// A wait is told again this often, so that the host knows the run is alive.
    const HEARTBEAT: Duration = Duration::from_secs(30);

    /// The policy the `CLAUDE_CODE_*` variables ask for; `var` reads one by its Claude Code name.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Self {
        let number = |name: &str| var(name).and_then(|value| value.trim().parse::<u64>().ok());
        let millis = |name: &str| number(name).map(Duration::from_millis);
        let on = var("CLAUDE_CODE_RETRY_WATCHDOG")
            .is_some_and(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"));
        Self {
            max_retries: number("CLAUDE_CODE_MAX_RETRIES")
                .map_or(Self::MAX_RETRIES, |n| n.min(u64::from(u32::MAX)) as u32),
            overloaded_max_wait: millis("CLAUDE_CODE_OVERLOADED_RETRY_MAX_WAIT_MS"),
            watchdog: on.then(|| Watchdog {
                capacity_only: var("CLAUDE_CODE_RETRY_WATCHDOG_SCOPE")
                    .is_some_and(|scope| scope.trim() == "capacity"),
                max_wait: millis("CLAUDE_CODE_RETRY_WATCHDOG_MAX_WAIT_MS")
                    .unwrap_or(Self::WATCHDOG_MAX_WAIT),
                usage_limit_max_wait: millis("CLAUDE_CODE_RETRY_WATCHDOG_MAX_USAGE_LIMIT_WAIT_MS")
                    .unwrap_or(Self::WATCHDOG_MAX_WAIT),
                usage_limit_recheck: millis("CLAUDE_CODE_RETRY_WATCHDOG_USAGE_LIMIT_RECHECK_MS")
                    .filter(|recheck| !recheck.is_zero())
                    .unwrap_or(Self::USAGE_LIMIT_RECHECK),
            }),
        }
    }

    /// Whether no request is ever sent again.
    pub fn is_off(&self) -> bool {
        self.max_retries == 0 && self.watchdog.is_none()
    }

    /// How long to wait before `retries + 1`-th retry of a request that failed with `error`,
    /// `waited` after the first failure; `None` when it fails for good.
    fn delay(&self, error: &ProviderError, retries: u32, waited: Duration) -> Option<Duration> {
        if Self::spent(error) {
            return None;
        }
        let watchdog = self.watchdog.as_ref().filter(|watchdog| match error.kind {
            ErrorKind::Overloaded => true,
            ErrorKind::RateLimited | ErrorKind::QuotaExhausted => !watchdog.capacity_only,
            _ => false,
        });
        if let Some(watchdog) = watchdog {
            let (delay, budget) = match error.kind {
                ErrorKind::QuotaExhausted => {
                    if let Some(reset) = error.reset_at() {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |since| since.as_secs());
                        let wait = Duration::from_secs(reset.saturating_sub(now) + 5);
                        return (waited + wait <= watchdog.usage_limit_max_wait).then_some(wait);
                    }
                    (watchdog.usage_limit_recheck, watchdog.usage_limit_max_wait)
                }
                _ => (
                    Self::backoff(retries, Self::WATCHDOG_MAX_DELAY),
                    watchdog.max_wait,
                ),
            };
            return Self::within(delay, waited, budget);
        }
        let retried = matches!(
            error.kind,
            ErrorKind::RateLimited | ErrorKind::Overloaded | ErrorKind::Server | ErrorKind::Network
        );
        if !retried || retries >= self.max_retries {
            return None;
        }
        let delay = Self::backoff(retries, Self::MAX_DELAY);
        match (error.kind, self.overloaded_max_wait) {
            (ErrorKind::Overloaded, Some(budget)) => Self::within(delay, waited, budget),
            _ => Some(delay),
        }
    }

    /// The part of `delay` left in `budget` once `waited` is spent, if any.
    fn within(delay: Duration, waited: Duration, budget: Duration) -> Option<Duration> {
        let left = budget.checked_sub(waited).filter(|left| !left.is_zero())?;
        Some(delay.min(left))
    }

    /// 500 ms doubled at each retry up to `cap`, and up to a quarter more at random.
    fn backoff(retries: u32, cap: Duration) -> Duration {
        let delay = Self::BASE_DELAY
            .saturating_mul(1u32 << retries.min(16))
            .min(cap);
        let mut byte = [0u8; 1];
        let jitter = match getrandom::fill(&mut byte) {
            Ok(()) => delay.mul_f64(f64::from(byte[0]) / 255.0 / 4.0),
            Err(_) => Duration::ZERO,
        };
        delay + jitter
    }

    /// A spending limit reached or credits run out: no wait opens it.
    fn spent(error: &ProviderError) -> bool {
        let message = error.message.to_lowercase();
        ["credit balance", "spend limit", "spending limit", "billing"]
            .iter()
            .any(|marker| message.contains(marker))
    }
}

/// A provider whose requests are sent again, after a wait, when they fail before any answer.
pub struct RetryProvider {
    inner: Arc<dyn Provider>,
    policy: RetryPolicy,
}

impl RetryProvider {
    pub fn new(inner: Arc<dyn Provider>, policy: RetryPolicy) -> Self {
        Self { inner, policy }
    }
}

/// One request through its attempts.
struct Attempts {
    inner: Arc<dyn Provider>,
    request: Request,
    policy: RetryPolicy,
    events: BoxStream<'static, Result<StreamEvent, ProviderError>>,
    answered: bool,
    retries: u32,
    waited: Duration,
    /// What is left to wait before the next attempt.
    wait: Option<Duration>,
    done: bool,
}

impl Attempts {
    async fn next(mut self) -> Option<(Result<StreamEvent, ProviderError>, Self)> {
        if self.done {
            return None;
        }
        if let Some(wait) = self.wait.take() {
            let slice = wait.min(RetryPolicy::HEARTBEAT);
            tokio::time::sleep(slice).await;
            match wait.checked_sub(slice).filter(|left| !left.is_zero()) {
                Some(left) => {
                    self.wait = Some(left);
                    return Some((Ok(Self::waiting(left)), self));
                }
                None => self.events = self.inner.stream(self.request.clone()),
            }
        }
        match self.events.next().await {
            Some(Ok(event)) => {
                self.answered |= event.answers();
                Some((Ok(event), self))
            }
            Some(Err(error)) if !self.answered => {
                match self.policy.delay(&error, self.retries, self.waited) {
                    Some(delay) => {
                        tracing::warn!(%error, retry = self.retries + 1, ?delay, "retrying the request");
                        self.retries += 1;
                        self.waited += delay;
                        self.wait = Some(delay);
                        Some((Ok(Self::waiting(delay)), self))
                    }
                    None => {
                        self.done = true;
                        Some((Err(error), self))
                    }
                }
            }
            Some(Err(error)) => {
                self.done = true;
                Some((Err(error), self))
            }
            None => None,
        }
    }

    /// The request is rejected until `wait` has gone by.
    fn waiting(wait: Duration) -> StreamEvent {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        StreamEvent::Quota(Box::new(Quota {
            updated_at: now.as_millis() as u64,
            status: "rejected".into(),
            claim: None,
            reset: Some((now + wait).as_secs()),
            five_hour: None,
            seven_day: None,
            overage_status: None,
        }))
    }
}

impl Provider for RetryProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let attempts = Attempts {
            inner: self.inner.clone(),
            events: self.inner.stream(request.clone()),
            request,
            policy: self.policy.clone(),
            answered: false,
            retries: 0,
            waited: Duration::ZERO,
            wait: None,
            done: false,
        };
        stream::unfold(attempts, Attempts::next).boxed()
    }

    fn capabilities(&self, model: &str) -> Capabilities {
        self.inner.capabilities(model)
    }

    fn effort_update(&self, model: &str, effort: Effort) -> Option<ContentBlock> {
        self.inner.effort_update(model, effort)
    }

    fn effort_notice(&self, model: &str, effort: Effort) -> Option<SystemNotice> {
        self.inner.effort_notice(model, effort)
    }

    fn efforts(&self, model: &str) -> Vec<Effort> {
        self.inner.efforts(model)
    }

    fn compact(&self, request: Request) -> BoxFuture<'static, Result<Compacted, ProviderError>> {
        self.inner.compact(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(kind: ErrorKind, message: &str) -> ProviderError {
        ProviderError {
            kind,
            message: message.into(),
        }
    }

    #[test]
    fn the_watchdog_waits_out_429_and_529_but_not_a_spending_limit() {
        let vars = |name: &str| match name {
            "CLAUDE_CODE_RETRY_WATCHDOG" => Some("1".to_owned()),
            "CLAUDE_CODE_MAX_RETRIES" => Some("0".to_owned()),
            _ => None,
        };
        let policy = RetryPolicy::from_vars(vars);
        let busy = error(ErrorKind::Overloaded, "HTTP 529: Overloaded");
        assert!(policy.delay(&busy, 50, Duration::ZERO).is_some());
        assert!(
            policy
                .delay(&busy, 1, Duration::from_secs(7 * 3600))
                .is_none()
        );
        let spent = error(ErrorKind::RateLimited, "HTTP 429: spend limit reached");
        assert!(policy.delay(&spent, 0, Duration::ZERO).is_none());
        let plain = RetryPolicy::from_vars(|_| None);
        assert!(plain.delay(&busy, 9, Duration::ZERO).is_some());
        assert!(plain.delay(&busy, 10, Duration::ZERO).is_none());
        let quota = error(ErrorKind::QuotaExhausted, "out of quota");
        assert!(plain.delay(&quota, 0, Duration::ZERO).is_none());
        assert_eq!(
            policy.delay(&quota, 0, Duration::ZERO),
            Some(RetryPolicy::USAGE_LIMIT_RECHECK)
        );
    }
}

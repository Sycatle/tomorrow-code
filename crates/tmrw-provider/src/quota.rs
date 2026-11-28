//! The subscription quota a response reports in its `anthropic-ratelimit-unified-*` headers, and
//! the rule that tells an exhausted window from a transient 429 (ADR 0016).

use crate::sse::WireError;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

const PREFIX: &str = "anthropic-ratelimit-unified-";
/// Words of a 429 body that mean "this subscription hit its window", used only when the response
/// carries no unified headers.
const QUOTA_MARKERS: [&str; 5] = [
    "usage limit",
    "hit your limit",
    "limit reached",
    "5-hour limit",
    "weekly limit",
];

/// What the last response of an account said about its windows. Utilization is a fraction of 1,
/// resets are Unix seconds, as the headers give them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    /// Unix milliseconds of the response this was read from.
    pub updated_at: u64,
    /// `allowed`, `allowed_warning` or `rejected`.
    pub status: String,
    /// The window that limits the account: `five_hour` or `seven_day`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seven_day: Option<Window>,
    /// Whether the plan may spill into extra usage (`allowed`, `rejected`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overage_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub utilization: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// The window that rejected a request, and when it opens again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Exhausted {
    pub window: String,
    pub reset: Option<u64>,
}

impl Quota {
    /// `None` when the response has no unified headers: an API key, or a gateway that drops them.
    pub fn from_headers(headers: &HeaderMap, now_ms: u64) -> Option<Self> {
        let get = |key: &str| {
            headers
                .get(format!("{PREFIX}{key}"))
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let window = |id: &str| {
            let utilization = get(&format!("{id}-utilization"))?.parse().ok()?;
            Some(Window {
                utilization,
                reset: get(&format!("{id}-reset")).and_then(|value| value.parse().ok()),
                status: get(&format!("{id}-status")).map(str::to_owned),
            })
        };
        Some(Self {
            updated_at: now_ms,
            status: get("status")?.to_owned(),
            claim: get("representative-claim").map(str::to_owned),
            reset: get("reset").and_then(|value| value.parse().ok()),
            five_hour: window("5h"),
            seven_day: window("7d"),
            overage_status: get("overage-status").map(str::to_owned),
        })
    }

    /// The `x-codex-primary-*` and `x-codex-secondary-*` headers of the ChatGPT backend. Each
    /// reports `used-percent`, `window-minutes` and `reset-at` (Unix seconds); a window of six
    /// hours or less is the `five_hour` one, a longer one the `seven_day` one. `None` when the
    /// response has none.
    pub fn from_codex_headers(headers: &HeaderMap, now_ms: u64) -> Option<Self> {
        let windows: Vec<(bool, Window)> = ["primary", "secondary"]
            .iter()
            .filter_map(|id| {
                let get = |key: &str| {
                    headers
                        .get(format!("x-codex-{id}-{key}"))
                        .and_then(|value| value.to_str().ok())
                        .map(str::trim)
                };
                let used: f64 = get("used-percent")?.parse().ok()?;
                let short = get("window-minutes")
                    .and_then(|value| value.parse::<u64>().ok())
                    .is_none_or(|minutes| minutes <= 360);
                let status = if used >= 100.0 { "rejected" } else { "allowed" };
                Some((
                    short,
                    Window {
                        utilization: used / 100.0,
                        reset: get("reset-at").and_then(|value| value.parse().ok()),
                        status: Some(status.into()),
                    },
                ))
            })
            .collect();
        let pick = |short: bool| {
            windows
                .iter()
                .find(|(is_short, _)| *is_short == short)
                .map(|(_, window)| window.clone())
        };
        let (five_hour, seven_day) = (pick(true), pick(false));
        let rejected = |window: &Option<Window>| {
            window
                .as_ref()
                .is_some_and(|window| window.status.as_deref() == Some("rejected"))
        };
        if windows.is_empty() {
            return None;
        }
        let claim = match (rejected(&five_hour), rejected(&seven_day)) {
            (true, _) => Some("five_hour"),
            (_, true) => Some("seven_day"),
            _ => None,
        };
        Some(Self {
            updated_at: now_ms,
            status: if claim.is_some() {
                "rejected"
            } else {
                "allowed"
            }
            .into(),
            claim: claim.map(str::to_owned),
            reset: None,
            five_hour,
            seven_day,
            overage_status: None,
        })
    }

    /// The window that rejected the request, if the headers say one did.
    pub(crate) fn rejection(&self) -> Option<Exhausted> {
        let rejected = |window: &Option<Window>| {
            window
                .as_ref()
                .is_some_and(|window| window.status.as_deref() == Some("rejected"))
        };
        let (five, seven) = (rejected(&self.five_hour), rejected(&self.seven_day));
        if self.status != "rejected" && !five && !seven {
            return None;
        }
        let name = match (self.claim.as_deref(), five, seven) {
            (Some(claim), ..) => claim,
            (None, true, _) => "five_hour",
            (None, false, true) => "seven_day",
            _ => "unknown",
        };
        let window = match name {
            "five_hour" => &self.five_hour,
            "seven_day" => &self.seven_day,
            _ => &None,
        };
        Some(Exhausted {
            window: name.to_owned(),
            reset: window
                .as_ref()
                .and_then(|window| window.reset)
                .or(self.reset),
        })
    }
}

/// A 429 on a subscription login is an exhausted window when its unified headers say `rejected`.
/// Without those headers the body decides. Anything else, an overloaded API or a per-minute
/// limit, is transient and stays a plain rate-limit error.
pub(crate) fn exhausted(
    status: u16,
    oauth: bool,
    quota: Option<&Quota>,
    error: &WireError,
) -> Option<Exhausted> {
    if status != 429 || !oauth {
        return None;
    }
    if let Some(quota) = quota {
        return quota.rejection();
    }
    let text = format!("{} {}", error.kind, error.message).to_lowercase();
    QUOTA_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
        .then(|| Exhausted {
            window: "unknown".into(),
            reset: None,
        })
}

/// "in 2h14", "in 35 min", for a reset at `reset` (Unix seconds) seen from `now_ms`.
pub(crate) fn reset_in(reset: u64, now_ms: u64) -> String {
    let minutes = (reset.saturating_sub(now_ms / 1000)).div_ceil(60);
    match minutes {
        0 => "now".into(),
        1..=59 => format!("in {minutes} min"),
        _ => format!("in {}h{:02}", minutes / 60, minutes % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderName, HeaderValue};

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_bytes(format!("{PREFIX}{name}").as_bytes()).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                )
            })
            .collect()
    }

    fn wire(message: &str) -> WireError {
        WireError {
            kind: "rate_limit_error".into(),
            message: message.into(),
        }
    }

    #[test]
    fn headers_become_a_quota_snapshot() {
        let quota = Quota::from_headers(
            &headers(&[
                ("status", "allowed_warning"),
                ("5h-utilization", "0.82"),
                ("5h-reset", "1795890000"),
                ("5h-status", "allowed_warning"),
                ("7d-utilization", "0.25"),
                ("7d-status", "allowed"),
                ("representative-claim", "five_hour"),
                ("reset", "1795890000"),
                ("overage-status", "rejected"),
            ]),
            42,
        )
        .unwrap();

        assert_eq!(quota.status, "allowed_warning");
        assert_eq!(quota.claim.as_deref(), Some("five_hour"));
        assert_eq!(quota.five_hour.as_ref().unwrap().utilization, 0.82);
        assert_eq!(quota.five_hour.as_ref().unwrap().reset, Some(1_795_890_000));
        assert_eq!(quota.seven_day.as_ref().unwrap().reset, None);
        assert_eq!(quota.overage_status.as_deref(), Some("rejected"));
        assert_eq!(quota.updated_at, 42);
        assert!(Quota::from_headers(&HeaderMap::new(), 0).is_none());
    }

    #[test]
    fn a_rejected_status_is_an_exhausted_window_a_warning_is_not() {
        let rejected = Quota::from_headers(
            &headers(&[
                ("status", "rejected"),
                ("5h-utilization", "1.0"),
                ("5h-status", "rejected"),
                ("5h-reset", "1795890000"),
                ("representative-claim", "five_hour"),
            ]),
            0,
        );
        let hit = exhausted(429, true, rejected.as_ref(), &wire("slow down")).unwrap();
        assert_eq!(hit.window, "five_hour");
        assert_eq!(hit.reset, Some(1_795_890_000));

        let warned = Quota::from_headers(&headers(&[("status", "allowed_warning")]), 0);
        assert_eq!(
            exhausted(429, true, warned.as_ref(), &wire("hit your limit")),
            None
        );
    }

    #[test]
    fn without_headers_the_body_decides_and_only_for_a_subscription_429() {
        let limit = wire("Claude usage limit reached");
        assert!(exhausted(429, true, None, &limit).is_some());
        assert_eq!(
            exhausted(429, true, None, &wire("Overloaded, slow down")),
            None
        );
        assert_eq!(exhausted(429, false, None, &limit), None);
        assert_eq!(exhausted(529, true, None, &limit), None);
    }

    #[test]
    fn a_reset_reads_as_a_delay() {
        let now = 1_000_000_000_000;
        let at = |seconds: u64| reset_in(now / 1000 + seconds, now);
        assert_eq!(at(0), "now");
        assert_eq!(at(35 * 60), "in 35 min");
        assert_eq!(at(2 * 3600 + 14 * 60), "in 2h14");
        assert_eq!(reset_in(1, now), "now");
    }
}

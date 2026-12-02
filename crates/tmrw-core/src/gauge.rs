//! How full a gauge is and how loud it shows: the quota windows of the subscription and the
//! context window. The core decides, the hosts draw: grey from 70 %, amber from 85 %, red from
//! 95 %, and a quota window amber as soon as its pace reaches the limit before the reset.

use serde::{Deserialize, Serialize};
use tmrw_provider::{Quota, Window};

/// How loud a gauge shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Below 70 %: nothing to show.
    Quiet,
    /// From 70 %: shown, in grey.
    Shown,
    /// From 85 %, or a pace that reaches the limit before the reset: amber.
    Warning,
    /// From 95 %: red.
    Critical,
}

/// A share of something full at 1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Gauge {
    used: f64,
}

impl Gauge {
    /// `used` of 1, held between 0 and 1.
    pub fn of(used: f64) -> Self {
        Self {
            used: if used.is_finite() {
                used.clamp(0.0, 1.0)
            } else {
                0.0
            },
        }
    }

    /// `used` of `total`; `None` when `total` is 0.
    pub fn share(used: u64, total: u64) -> Option<Self> {
        (total > 0).then(|| Self::of(used as f64 / total as f64))
    }

    /// Rounded down.
    pub fn percent(&self) -> u8 {
        (self.used * 100.0).floor() as u8
    }

    pub fn severity(&self) -> Severity {
        match self.percent() {
            95.. => Severity::Critical,
            85.. => Severity::Warning,
            70.. => Severity::Shown,
            _ => Severity::Quiet,
        }
    }
}

/// Which window of the subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWindow {
    FiveHour,
    SevenDay,
}

impl QuotaWindow {
    /// Its length, in seconds.
    fn length(self) -> u64 {
        match self {
            QuotaWindow::FiveHour => 5 * 3600,
            QuotaWindow::SevenDay => 7 * 24 * 3600,
        }
    }

    /// `5h`, `7d`.
    pub fn label(self) -> &'static str {
        match self {
            QuotaWindow::FiveHour => "5h",
            QuotaWindow::SevenDay => "7d",
        }
    }
}

/// Where a window of the subscription stands: what it used, where it would be at an even pace,
/// and when the limit comes at the pace so far.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowPace {
    window: QuotaWindow,
    used: Gauge,
    /// The share of the window's time gone since it opened.
    expected: Gauge,
    /// Unix seconds: when the window opens again.
    reset: u64,
    /// Unix seconds: when the use reaches the limit at the pace so far; `None` when nothing is
    /// used yet.
    limit_at: Option<u64>,
}

impl WindowPace {
    /// The windows `quota` reports, at `now` (Unix seconds). A window without its reset has no
    /// pace.
    pub fn of(quota: &Quota, now: u64) -> Vec<Self> {
        [
            (QuotaWindow::FiveHour, &quota.five_hour),
            (QuotaWindow::SevenDay, &quota.seven_day),
        ]
        .into_iter()
        .filter_map(|(window, reported)| Self::reported(window, reported.as_ref()?, now))
        .collect()
    }

    fn reported(window: QuotaWindow, reported: &Window, now: u64) -> Option<Self> {
        let reset = reported.reset?;
        let length = window.length();
        let opened = reset.saturating_sub(length);
        let gone = now.saturating_sub(opened).min(length);
        let used = Gauge::of(reported.utilization);
        let limit_at = (reported.utilization > 0.0 && gone > 0)
            .then(|| opened + (gone as f64 / reported.utilization.min(1.0)) as u64);
        Some(Self {
            window,
            used,
            expected: Gauge::share(gone, length)?,
            reset,
            limit_at,
        })
    }

    pub fn window(&self) -> QuotaWindow {
        self.window
    }

    pub fn used(&self) -> Gauge {
        self.used
    }

    /// Where the use would be at an even pace.
    pub fn expected(&self) -> Gauge {
        self.expected
    }

    pub fn reset(&self) -> u64 {
        self.reset
    }

    /// When the limit comes, if it comes before the reset at the pace so far.
    pub fn limit_before_reset(&self) -> Option<u64> {
        self.limit_at.filter(|at| *at < self.reset)
    }

    /// The fixed thresholds, raised to amber when the pace reaches the limit before the reset.
    pub fn severity(&self) -> Severity {
        match self.limit_before_reset() {
            Some(_) => self.used.severity().max(Severity::Warning),
            None => self.used.severity(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gauge_is_quiet_then_grey_then_amber_then_red() {
        let severity = |used| Gauge::of(used).severity();
        assert_eq!(severity(0.69), Severity::Quiet);
        assert_eq!(severity(0.70), Severity::Shown);
        assert_eq!(severity(0.85), Severity::Warning);
        assert_eq!(severity(0.951), Severity::Critical);
        assert_eq!(Gauge::of(f64::NAN).percent(), 0);
        assert_eq!(Gauge::share(1, 0), None);
    }

    fn quota(utilization: f64, reset: u64) -> Quota {
        Quota {
            updated_at: 0,
            status: "allowed".into(),
            claim: None,
            reset: None,
            five_hour: Some(Window {
                utilization,
                reset: Some(reset),
                status: None,
            }),
            seven_day: None,
            overage_status: None,
        }
    }

    #[test]
    fn a_window_used_faster_than_its_time_reaches_the_limit_before_the_reset() {
        // Two hours into the five: 40 % of the time gone, 60 % used.
        let now = 100_000;
        let reset = now + 3 * 3600;
        let [pace] = &WindowPace::of(&quota(0.6, reset), now)[..] else {
            panic!("one window");
        };

        assert_eq!((pace.used().percent(), pace.expected().percent()), (60, 40));
        // 60 % in two hours: the limit after 3h20, 1h40 before the reset.
        assert_eq!(pace.limit_before_reset(), Some(now - 2 * 3600 + 12_000));
        assert_eq!(pace.severity(), Severity::Warning);
    }

    #[test]
    fn a_window_used_at_its_pace_stays_quiet_below_the_thresholds() {
        let now = 100_000;
        let pace = &WindowPace::of(&quota(0.3, now + 3 * 3600), now)[0];

        assert_eq!(pace.limit_before_reset(), None);
        assert_eq!(pace.severity(), Severity::Quiet);
        assert!(
            WindowPace::of(&quota(0.0, now + 3600), now)[0]
                .limit_before_reset()
                .is_none()
        );
    }
}

//! How long the journal keeps a session: `cleanupPeriodDays`, as Claude Code reads it, in its
//! settings files and in `tmrw.jsonc` (90 days without it, decision of 2026-12-03).

use serde_json::Value;

/// The days an idle session stays in the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPeriod {
    days: u32,
}

impl Default for RetentionPeriod {
    fn default() -> Self {
        Self {
            days: Self::DEFAULT_DAYS,
        }
    }
}

impl RetentionPeriod {
    pub const DEFAULT_DAYS: u32 = 90;

    /// `files` from the least specific to the most, the last that sets a valid value winning;
    /// the `managed` settings over all of them. A value under 1 or that is no number is skipped.
    pub fn from_settings<'a>(
        files: impl IntoIterator<Item = &'a Value>,
        managed: Option<&Value>,
    ) -> Self {
        let read = |settings: &Value| {
            settings
                .get("cleanupPeriodDays")
                .and_then(Value::as_f64)
                .filter(|days| days.is_finite() && *days >= 1.0)
                .map(|days| days.min(f64::from(u32::MAX)) as u32)
        };
        let days = managed
            .and_then(read)
            .or_else(|| files.into_iter().filter_map(read).last())
            .unwrap_or(Self::DEFAULT_DAYS);
        Self { days }
    }

    pub fn days(self) -> u32 {
        self.days
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_managed_value_wins_then_the_most_specific_valid_one() {
        let user = json!({"cleanupPeriodDays": 30});
        let project = json!({"cleanupPeriodDays": 0});
        assert_eq!(RetentionPeriod::from_settings([&user, &project], None).days(), 30);
        let managed = json!({"cleanupPeriodDays": 7});
        assert_eq!(RetentionPeriod::from_settings([&user], Some(&managed)).days(), 7);
        assert_eq!(RetentionPeriod::from_settings([], None).days(), 90);
    }
}

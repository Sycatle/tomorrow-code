//! Claude Code's cron: five fields in local time (minute, hour, day of month, month, day of
//! week), `*`, `*/N`, `A-B`, `A-B/N`, `N` and lists of them; no names. A day matches as in
//! Vixie cron: when both day fields are restricted, either one suffices.

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::{AmbiguousOffset, TimeZone};

/// The minutes of a year: no expression waits longer for its next match.
const SEARCH_MINUTES: u32 = 527_040;

/// The bounds of each field, in order.
const BOUNDS: [(u8, u8); 5] = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 6)];

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// The values one field takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Field(u64);

impl Field {
    fn has(self, value: i8) -> bool {
        (0..64).contains(&value) && self.0 & (1 << value) != 0
    }

    fn count(self) -> u32 {
        self.0.count_ones()
    }

    /// One field as Claude Code reads it; `None` for anything it refuses.
    fn parse(text: &str, (min, max): (u8, u8)) -> Option<Self> {
        let weekday = min == 0 && max == 6;
        let mut set = 0u64;
        for part in text.split(',') {
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => (range, Some(number(step)?)),
                None => (part, None),
            };
            let step = step.unwrap_or(1);
            if range == "*" {
                if step < 1 {
                    return None;
                }
                set |= stepped(min, max, step);
                continue;
            }
            if let Some((low, high)) = range.split_once('-') {
                let (low, high) = (number(low)?, number(high)?);
                let top = if weekday { 7 } else { u32::from(max) };
                if low > high || step < 1 || low < u32::from(min) || high > top {
                    return None;
                }
                let mut value = low;
                while value <= high {
                    set |= 1 << if weekday && value == 7 { 0 } else { value };
                    value += step;
                }
                continue;
            }
            // A single value takes no step.
            if part.contains('/') {
                return None;
            }
            let mut value = number(range)?;
            if weekday && value == 7 {
                value = 0;
            }
            if value < u32::from(min) || value > u32::from(max) {
                return None;
            }
            set |= 1 << value;
        }
        (set != 0).then_some(Self(set))
    }
}

/// Digits only, as `^\d+$` reads them.
fn number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().or(Some(u32::MAX))
}

fn stepped(min: u8, max: u8, step: u32) -> u64 {
    let mut set = 0;
    let mut value = u32::from(min);
    while value <= u32::from(max) {
        set |= 1 << value;
        value += step;
    }
    set
}

/// A valid cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cron {
    text: String,
    minute: Field,
    hour: Field,
    day: Field,
    month: Field,
    weekday: Field,
}

impl Cron {
    /// The expression, or `None` when Claude Code would call it invalid.
    pub fn parse(text: &str) -> Option<Self> {
        let fields: Vec<&str> = text.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields.as_slice() else {
            return None;
        };
        Some(Self {
            text: text.trim().to_owned(),
            minute: Field::parse(minute, BOUNDS[0])?,
            hour: Field::parse(hour, BOUNDS[1])?,
            day: Field::parse(day, BOUNDS[2])?,
            month: Field::parse(month, BOUNDS[3])?,
            weekday: Field::parse(weekday, BOUNDS[4])?,
        })
    }

    /// The expression for the minute of `at`, every day: what a wakeup is kept as.
    pub fn at_minute(at: Timestamp, zone: &TimeZone) -> Self {
        let local = zone.to_datetime(at);
        Self::parse(&format!("{} {} * * *", local.minute(), local.hour()))
            .expect("a minute and an hour make a valid expression")
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether it is `*/N * * * *`, which the cache lead shifts.
    pub(crate) fn every_minutes(&self) -> bool {
        let fields: Vec<&str> = self.text.split_whitespace().collect();
        matches!(fields.as_slice(), [minute, "*", "*", "*", "*"]
            if minute.strip_prefix("*/").is_some_and(|n| number(n).is_some()))
    }

    fn day_matches(&self, date: Date) -> bool {
        let any_day = self.day.count() == 31;
        let any_weekday = self.weekday.count() == 7;
        let weekday = self.weekday.has(date.weekday().to_sunday_zero_offset());
        let day = self.day.has(date.day());
        match (any_day, any_weekday) {
            (true, true) => true,
            (true, false) => weekday,
            (false, true) => day,
            (false, false) => day || weekday,
        }
    }

    /// The first minute after `after` that it matches, in `zone`, within a year. A local time
    /// the clock skips is passed over, except for a one-shot, which takes the time it lands on.
    pub fn next_after(
        &self,
        after: Timestamp,
        zone: &TimeZone,
        one_shot: bool,
    ) -> Option<Timestamp> {
        let start = zone.to_datetime(after);
        let mut at = start
            .date()
            .at(start.hour(), start.minute(), 0, 0)
            .checked_add(jiff::SignedDuration::from_mins(1))
            .ok()?;
        for _ in 0..SEARCH_MINUTES {
            let date = at.date();
            if !self.month.has(date.month()) {
                let next = date.last_of_month().tomorrow().ok()?;
                at = next.at(0, 0, 0, 0);
                continue;
            }
            if !self.day_matches(date) {
                at = date.tomorrow().ok()?.at(0, 0, 0, 0);
                continue;
            }
            if !self.hour.has(at.hour()) {
                at = next_hour(at)?;
                continue;
            }
            if !self.minute.has(at.minute()) {
                at = at.checked_add(jiff::SignedDuration::from_mins(1)).ok()?;
                continue;
            }
            let found = zone.to_ambiguous_timestamp(at);
            let skipped = matches!(found.offset(), AmbiguousOffset::Gap { .. });
            if !skipped || one_shot {
                if let Ok(found) = found.compatible()
                    && found > after
                {
                    return Some(found);
                }
            }
            at = at.checked_add(jiff::SignedDuration::from_mins(1)).ok()?;
        }
        None
    }

    /// The cadence in words, as Claude Code says it; the expression itself when it has none.
    pub fn human(&self) -> String {
        let fields: Vec<&str> = self.text.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields.as_slice() else {
            return self.text.clone();
        };
        let digits =
            |text: &str| text.bytes().all(|byte| byte.is_ascii_digit()) && !text.is_empty();
        let every = |text: &str| {
            text.strip_prefix("*/")
                .filter(|n| digits(n))
                .and_then(|n| n.parse::<u32>().ok())
        };
        let rest_any = *day == "*" && *month == "*" && *weekday == "*";
        if *hour == "*" && rest_any {
            if *minute == "*" {
                return "Every minute".to_owned();
            }
            if let Some(n) = every(minute) {
                return match n {
                    1 => "Every minute".to_owned(),
                    n => format!("Every {n} minutes"),
                };
            }
        }
        if digits(minute) && *hour == "*" && rest_any {
            let m: u32 = minute.parse().unwrap_or(0);
            return match m {
                0 => "Every hour".to_owned(),
                m => format!("Every hour at :{m:02}"),
            };
        }
        if digits(minute)
            && let Some(n) = every(hour)
            && rest_any
        {
            let m: u32 = minute.parse().unwrap_or(0);
            let at = match m {
                0 => String::new(),
                m => format!(" at :{m:02}"),
            };
            return match n {
                1 => format!("Every hour{at}"),
                n => format!("Every {n} hours{at}"),
            };
        }
        if !digits(minute) || !digits(hour) {
            return self.text.clone();
        }
        let time = clock(minute.parse().unwrap_or(0), hour.parse().unwrap_or(0));
        if rest_any {
            return format!("Every day at {time}");
        }
        if *day == "*" && *month == "*" && weekday.len() == 1 && digits(weekday) {
            let n: usize = weekday.parse().unwrap_or(0);
            return format!("Every {} at {time}", WEEKDAYS[n % 7]);
        }
        if *day == "*" && *month == "*" && *weekday == "1-5" {
            return format!("Weekdays at {time}");
        }
        self.text.clone()
    }
}

fn next_hour(at: DateTime) -> Option<DateTime> {
    match at.hour() {
        23 => Some(at.date().tomorrow().ok()?.at(0, 0, 0, 0)),
        hour => Some(at.date().at(hour + 1, 0, 0, 0)),
    }
}

/// `9:05 AM`, as `en-US` writes a time.
fn clock(minute: u32, hour: u32) -> String {
    let half = if hour < 12 { "AM" } else { "PM" };
    let twelve = match hour % 12 {
        0 => 12,
        h => h,
    };
    format!("{twelve}:{minute:02} {half}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn refuses_what_claude_code_refuses() {
        for bad in [
            "* * * *",
            "60 * * * *",
            "*/0 * * * *",
            "5-1 * * * *",
            "MON * * * *",
            "1/2 * * * *",
        ] {
            assert!(Cron::parse(bad).is_none(), "{bad}");
        }
        assert!(Cron::parse("0 9 * * 7").is_some());
        assert!(Cron::parse("0 9 * * 1-7").is_some());
    }

    #[test]
    fn finds_the_next_match() {
        let cron = Cron::parse("30 14 * * *").unwrap();
        let next = cron.next_after(utc("2026-12-03T10:00:00Z"), &TimeZone::UTC, false);
        assert_eq!(next, Some(utc("2026-12-03T14:30:00Z")));
        let feb = Cron::parse("0 0 30 2 *").unwrap();
        assert_eq!(
            feb.next_after(utc("2026-12-03T10:00:00Z"), &TimeZone::UTC, false),
            None
        );
    }

    #[test]
    fn says_the_cadence() {
        assert_eq!(
            Cron::parse("*/5 * * * *").unwrap().human(),
            "Every 5 minutes"
        );
        assert_eq!(
            Cron::parse("7 * * * *").unwrap().human(),
            "Every hour at :07"
        );
        assert_eq!(
            Cron::parse("0 9 * * 1-5").unwrap().human(),
            "Weekdays at 9:00 AM"
        );
        assert_eq!(
            Cron::parse("30 14 * * *").unwrap().human(),
            "Every day at 2:30 PM"
        );
        assert_eq!(Cron::parse("0 */2 * * *").unwrap().human(), "Every 2 hours");
    }
}

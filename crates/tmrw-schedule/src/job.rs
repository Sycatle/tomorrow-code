//! One scheduled prompt and when it next fires, with Claude Code's per-job offset.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Map, Value};

use crate::cron::Cron;

const MINUTE_MS: i64 = 60_000;
/// Claude Code's prompt cache lives five minutes.
const CACHE_TTL_MS: i64 = 5 * MINUTE_MS;
pub(crate) const DAY_MS: i64 = 86_400_000;

/// How far Claude Code shifts each job, and how long a recurring one lives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Jitter {
    /// A recurring job runs up to this share of its period late…
    pub recurring_frac: f64,
    /// …and never more than this.
    pub recurring_cap_ms: i64,
    /// A one-shot on a `:00` or `:30` runs up to this early.
    pub one_shot_max_ms: i64,
    pub one_shot_floor_ms: i64,
    pub one_shot_minute_mod: i8,
    /// The age at which a recurring job has its last run; 0 never.
    pub recurring_max_age_ms: i64,
    /// A `*/5` job runs this early, to find the cache still warm.
    pub cache_lead_ms: i64,
}

impl Default for Jitter {
    fn default() -> Self {
        Self {
            recurring_frac: 0.5,
            recurring_cap_ms: 30 * MINUTE_MS,
            one_shot_max_ms: 90_000,
            one_shot_floor_ms: 0,
            one_shot_minute_mod: 30,
            recurring_max_age_ms: 30 * DAY_MS,
            cache_lead_ms: 15_000,
        }
    }
}

impl Jitter {
    pub fn max_age_days(&self) -> i64 {
        self.recurring_max_age_ms / DAY_MS
    }
}

/// The age of a job read without one, as Claude Code's default.
const LEGACY_MAX_AGE_MS: i64 = 7 * DAY_MS;

/// What armed a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// `CronCreate`.
    Cron,
    /// `ScheduleWakeup`: one fire at `scheduled_for`, the turn of a dynamic `/loop`.
    Wakeup {
        scheduled_for: i64,
        reason: Option<String>,
    },
}

/// Who wrote a durable job, as `.claude/scheduled_tasks.json` records it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Origin {
    pub(crate) session: Option<String>,
    pub(crate) pid: Option<u32>,
    pub(crate) project: Option<String>,
}

/// A scheduled prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    id: String,
    cron: Cron,
    prompt: String,
    created_at: i64,
    recurring: bool,
    permanent: bool,
    last_fired_at: Option<i64>,
    max_age_ms: Option<i64>,
    durable: bool,
    kind: Kind,
    origin: Origin,
    /// The fields of a durable entry that tmrw does not read, written back as they were.
    rest: Map<String, Value>,
}

impl Job {
    pub(crate) fn new(
        id: String,
        cron: Cron,
        prompt: String,
        created_at: i64,
        recurring: bool,
        max_age_ms: Option<i64>,
    ) -> Self {
        Self {
            id,
            cron,
            prompt,
            created_at,
            recurring,
            permanent: false,
            last_fired_at: None,
            max_age_ms,
            durable: false,
            kind: Kind::Cron,
            origin: Origin::default(),
            rest: Map::new(),
        }
    }

    pub(crate) fn wakeup(
        id: String,
        cron: Cron,
        prompt: String,
        created_at: i64,
        scheduled_for: i64,
        reason: Option<String>,
    ) -> Self {
        let mut job = Self::new(id, cron, prompt, created_at, false, None);
        job.kind = Kind::Wakeup {
            scheduled_for,
            reason,
        };
        job
    }

    pub(crate) fn made_durable(mut self, origin: Origin) -> Self {
        self.durable = true;
        self.origin = origin;
        self
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn cron(&self) -> &Cron {
        &self.cron
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn recurring(&self) -> bool {
        self.recurring
    }

    pub fn durable(&self) -> bool {
        self.durable
    }

    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    pub fn created_at(&self) -> i64 {
        self.created_at
    }

    pub(crate) fn origin(&self) -> &Origin {
        &self.origin
    }

    pub(crate) fn fired(&mut self, at: i64) {
        self.last_fired_at = Some(at);
    }

    /// The share of the period this job is shifted by: the first eight hex digits of its id.
    fn offset(&self) -> f64 {
        let hex: String = self
            .id
            .chars()
            .take(8)
            .take_while(char::is_ascii_hexdigit)
            .collect();
        u32::from_str_radix(&hex, 16).map_or(0.0, |n| f64::from(n) / 4_294_967_296.0)
    }

    /// When it next fires, its offset included; `None` when the expression no longer matches.
    pub fn next_fire(&self, zone: &TimeZone, jitter: &Jitter) -> Option<i64> {
        if let Kind::Wakeup { scheduled_for, .. } = self.kind {
            return Some(scheduled_for);
        }
        match self.recurring {
            true => {
                self.next_recurring(self.last_fired_at.unwrap_or(self.created_at), zone, jitter)
            }
            false => {
                let at = next(&self.cron, self.created_at, zone, true)?;
                let minute = zone
                    .to_datetime(Timestamp::from_millisecond(at).ok()?)
                    .minute();
                if minute % jitter.one_shot_minute_mod != 0 {
                    return Some(at);
                }
                let early = jitter.one_shot_floor_ms
                    + (self.offset() * (jitter.one_shot_max_ms - jitter.one_shot_floor_ms) as f64)
                        as i64;
                Some((at - early).max(self.created_at))
            }
        }
    }

    /// The fire of a recurring job after `from`.
    pub(crate) fn next_recurring(
        &self,
        from: i64,
        zone: &TimeZone,
        jitter: &Jitter,
    ) -> Option<i64> {
        let at = next(&self.cron, from, zone, false)?;
        let Some(after) = next(&self.cron, at, zone, false) else {
            return Some(at);
        };
        let period = after - at;
        if self.cron.every_minutes()
            && jitter.cache_lead_ms > 0
            && jitter.cache_lead_ms < period
            && period >= CACHE_TTL_MS
            && period - jitter.cache_lead_ms < CACHE_TTL_MS
        {
            return Some(from + period - jitter.cache_lead_ms);
        }
        let late = (self.offset() * jitter.recurring_frac * period as f64) as i64;
        Some(at + late.min(jitter.recurring_cap_ms))
    }

    /// How old it may get, for a recurring one.
    pub(crate) fn max_age(&self, jitter: &Jitter) -> i64 {
        let own = match self.max_age_ms.unwrap_or(LEGACY_MAX_AGE_MS) {
            0 => i64::MAX,
            age => age,
        };
        let cap = match jitter.recurring_max_age_ms {
            0 => i64::MAX,
            age => age,
        };
        own.min(cap)
    }

    /// Whether a fire at `now` is its last one.
    pub(crate) fn ages_out(&self, now: i64, jitter: &Jitter) -> bool {
        let age = self.max_age(jitter);
        age != i64::MAX && self.recurring && !self.permanent && now - self.created_at >= age
    }

    /// Whether a one-shot came due before `now`, its offset left out.
    pub(crate) fn missed(&self, now: i64, zone: &TimeZone) -> bool {
        next(&self.cron, self.created_at, zone, !self.recurring).is_some_and(|at| at < now)
    }

    /// The entry of `.claude/scheduled_tasks.json`.
    pub(crate) fn to_entry(&self) -> Value {
        let mut entry = self.rest.clone();
        entry.insert("id".into(), self.id.clone().into());
        entry.insert("cron".into(), self.cron.as_str().into());
        entry.insert("prompt".into(), self.prompt.clone().into());
        entry.insert("createdAt".into(), self.created_at.into());
        if let Some(at) = self.last_fired_at {
            entry.insert("lastFiredAt".into(), at.into());
        }
        if self.recurring {
            entry.insert("recurring".into(), true.into());
        }
        if self.permanent {
            entry.insert("permanent".into(), true.into());
        }
        if let Some(session) = &self.origin.session {
            entry.insert("createdBySessionId".into(), session.clone().into());
        }
        if let Some(pid) = self.origin.pid {
            entry.insert("createdByPid".into(), pid.into());
        }
        if let Some(project) = &self.origin.project {
            entry.insert("createdInProject".into(), project.clone().into());
        }
        if let Some(age) = self.max_age_ms {
            entry.insert("maxAgeMs".into(), age.into());
        }
        Value::Object(entry)
    }

    /// An entry of the file, or `None` when Claude Code would skip it as malformed.
    pub(crate) fn from_entry(entry: &Value) -> Option<Self> {
        let object = entry.as_object()?;
        let id = object.get("id")?.as_str()?.to_owned();
        let cron = Cron::parse(object.get("cron")?.as_str()?)?;
        let prompt = object.get("prompt")?.as_str()?.to_owned();
        let created_at = object.get("createdAt")?.as_f64()? as i64;
        let flag = |key: &str| object.get(key).and_then(Value::as_bool).unwrap_or(false);
        let mut rest = object.clone();
        for key in [
            "id",
            "cron",
            "prompt",
            "createdAt",
            "lastFiredAt",
            "recurring",
            "permanent",
            "createdBySessionId",
            "createdByPid",
            "createdInProject",
            "maxAgeMs",
        ] {
            rest.remove(key);
        }
        Some(Self {
            id,
            cron,
            prompt,
            created_at,
            recurring: flag("recurring"),
            permanent: flag("permanent"),
            last_fired_at: object
                .get("lastFiredAt")
                .and_then(Value::as_f64)
                .map(|at| at as i64),
            max_age_ms: object
                .get("maxAgeMs")
                .and_then(Value::as_f64)
                .map(|age| age as i64),
            durable: true,
            kind: Kind::Cron,
            origin: Origin {
                session: object
                    .get("createdBySessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                pid: object
                    .get("createdByPid")
                    .and_then(Value::as_u64)
                    .and_then(|pid| u32::try_from(pid).ok()),
                project: object
                    .get("createdInProject")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            },
            rest,
        })
    }
}

/// The next match of `cron` after the millisecond `from`.
fn next(cron: &Cron, from: i64, zone: &TimeZone, one_shot: bool) -> Option<i64> {
    let from = Timestamp::from_millisecond(from).ok()?;
    cron.next_after(from, zone, one_shot)
        .map(Timestamp::as_millisecond)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> i64 {
        text.parse::<Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn a_recurring_job_runs_late_by_its_offset() {
        let job = Job::new(
            "80000000".into(),
            Cron::parse("0 * * * *").unwrap(),
            "p".into(),
            at("2026-12-03T10:10:00Z"),
            true,
            None,
        );
        // Half of the offset range: 0.5 × 0.5 × 60 min = 15 min late.
        let next = job.next_fire(&TimeZone::UTC, &Jitter::default());
        assert_eq!(next, Some(at("2026-12-03T11:15:00Z")));
    }

    #[test]
    fn a_one_shot_on_the_hour_runs_early() {
        let job = Job::new(
            "80000000".into(),
            Cron::parse("0 11 * * *").unwrap(),
            "p".into(),
            at("2026-12-03T10:10:00Z"),
            false,
            None,
        );
        let next = job.next_fire(&TimeZone::UTC, &Jitter::default());
        assert_eq!(next, Some(at("2026-12-03T10:59:15Z")));
    }

    #[test]
    fn every_five_minutes_leads_the_cache() {
        let job = Job::new(
            "00000000".into(),
            Cron::parse("*/5 * * * *").unwrap(),
            "p".into(),
            at("2026-12-03T10:00:00Z"),
            true,
            None,
        );
        let next = job.next_fire(&TimeZone::UTC, &Jitter::default());
        assert_eq!(next, Some(at("2026-12-03T10:04:45Z")));
    }
}

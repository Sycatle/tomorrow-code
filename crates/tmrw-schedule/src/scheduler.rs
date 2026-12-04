//! The jobs of one session and the one instant the next of them fires: the host sleeps until
//! `next_fire`, calls `due`, and sleeps again, so nothing wakes up each minute.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;
use jiff::tz::TimeZone;
use tokio::sync::Notify;

use crate::cron::Cron;
use crate::file::{SchedulerLock, TaskFile, Tasks, UNREADABLE, Unreadable, now_ms};
use crate::job::{Jitter, Job, Kind, Origin};

/// Claude Code's ceiling on jobs.
const MAX_JOBS: usize = 50;

/// Why a job was not created or cancelled, in Claude Code's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// `ErrorCode` 2 of `CronCreate`.
    Invalid(String),
    /// `ErrorCode` 3 of `CronCreate`.
    TooMany(usize),
    NotFound(String),
    Unreadable,
}

impl Refusal {
    pub fn message(&self) -> String {
        match self {
            Self::Invalid(cron) => {
                format!("Invalid cron expression '{cron}'. Expected 5 fields: M H DoM Mon DoW.")
            }
            Self::TooMany(max) => format!("Too many scheduled jobs (max {max}). Cancel one first."),
            Self::NotFound(id) => format!("No scheduled job with id '{id}'"),
            Self::Unreadable => UNREADABLE.to_owned(),
        }
    }
}

/// A job that came due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fire {
    pub id: String,
    pub prompt: String,
    /// Its last run: a recurring job past its age, announced as such.
    pub last: bool,
    /// The turn of a `ScheduleWakeup`, not of a cron job.
    pub wakeup: bool,
}

/// The jobs of a session: in memory, and in the project's tasks file when durable.
#[derive(Debug)]
pub struct Scheduler {
    session: String,
    project: PathBuf,
    zone: TimeZone,
    jitter: Jitter,
    jobs: Vec<Job>,
    file: TaskFile,
    lock: SchedulerLock,
    changed: Arc<Notify>,
}

impl Scheduler {
    pub fn new(session: impl Into<String>, project: &Path, zone: TimeZone, jitter: Jitter) -> Self {
        Self {
            session: session.into(),
            project: project.to_owned(),
            zone,
            jitter,
            jobs: Vec::new(),
            file: TaskFile::new(project),
            lock: SchedulerLock::new(project),
            changed: Arc::new(Notify::new()),
        }
    }

    /// Woken whenever the next fire may have moved.
    pub fn changed(&self) -> Arc<Notify> {
        Arc::clone(&self.changed)
    }

    pub fn jitter(&self) -> &Jitter {
        &self.jitter
    }

    /// The jobs of this session, then the durable ones of the project.
    pub fn list(&self) -> Result<Vec<Job>, Refusal> {
        let mut all = self.jobs.clone();
        all.extend(self.durable()?.jobs);
        Ok(all)
    }

    pub fn create(
        &mut self,
        cron: &str,
        prompt: &str,
        recurring: bool,
        durable: bool,
    ) -> Result<Job, Refusal> {
        let parsed = Cron::parse(cron).ok_or_else(|| Refusal::Invalid(cron.to_owned()))?;
        let mut stored = if durable {
            self.durable()?
        } else {
            Tasks::default()
        };
        if self.jobs.len() + stored.jobs.len() >= MAX_JOBS {
            return Err(Refusal::TooMany(MAX_JOBS));
        }
        let max_age = (recurring && self.jitter.recurring_max_age_ms > 0)
            .then_some(self.jitter.recurring_max_age_ms);
        let mut job = Job::new(
            new_id(),
            parsed,
            prompt.to_owned(),
            now_ms(),
            recurring,
            max_age,
        );
        if durable {
            job = job.made_durable(Origin {
                session: Some(self.session.clone()),
                pid: Some(std::process::id()),
                project: Some(self.project.display().to_string()),
            });
            stored.jobs.push(job.clone());
            self.file.write(&stored).map_err(|_| Refusal::Unreadable)?;
        } else {
            self.jobs.push(job.clone());
        }
        self.changed.notify_one();
        Ok(job)
    }

    pub fn delete(&mut self, id: &str) -> Result<(), Refusal> {
        if let Some(at) = self.jobs.iter().position(|job| job.id() == id) {
            self.jobs.remove(at);
            self.changed.notify_one();
            return Ok(());
        }
        let mut stored = self.durable()?;
        let Some(at) = stored.jobs.iter().position(|job| job.id() == id) else {
            return Err(Refusal::NotFound(id.to_owned()));
        };
        stored.jobs.remove(at);
        self.file.write(&stored).map_err(|_| Refusal::Unreadable)?;
        self.changed.notify_one();
        Ok(())
    }

    /// Arms the one wakeup of the session after `delay_secs`, in place of the one that waited.
    /// Returns when it fires (ms).
    pub fn wake(
        &mut self,
        delay_secs: u64,
        prompt: &str,
        reason: Option<String>,
    ) -> Result<i64, Refusal> {
        let at = now_ms()
            .saturating_add(i64::try_from(delay_secs.saturating_mul(1000)).unwrap_or(i64::MAX / 2));
        let stamp = Timestamp::from_millisecond(at)
            .map_err(|_| Refusal::Invalid(delay_secs.to_string()))?;
        let cron = Cron::at_minute(stamp, &self.zone);
        self.jobs
            .retain(|job| !matches!(job.kind(), Kind::Wakeup { .. }));
        self.jobs.push(Job::wakeup(
            new_id(),
            cron,
            prompt.to_owned(),
            now_ms(),
            at,
            reason,
        ));
        self.changed.notify_one();
        Ok(at)
    }

    /// The wakeup that waits: when it fires (ms) and why.
    pub fn wakeup(&self) -> Option<(i64, Option<String>)> {
        self.jobs.iter().find_map(|job| match job.kind() {
            Kind::Wakeup {
                scheduled_for,
                reason,
            } => Some((*scheduled_for, reason.clone())),
            Kind::Cron => None,
        })
    }

    /// The instant (ms) of the next fire, or `None` when nothing is armed.
    pub fn next_fire(&self) -> Option<i64> {
        let mut fires = self
            .jobs
            .iter()
            .filter_map(|job| job.next_fire(&self.zone, &self.jitter));
        let session = fires.next().into_iter().chain(fires).min();
        let stored = self
            .runs_durable()
            .then(|| self.file.read().ok())
            .flatten()
            .and_then(|tasks| {
                tasks
                    .jobs
                    .iter()
                    .filter(|job| self.mine(job))
                    .filter_map(|job| job.next_fire(&self.zone, &self.jitter))
                    .min()
            });
        session.into_iter().chain(stored).min()
    }

    /// The jobs due at `now`. A fire missed while nothing ran is caught up once; a one-shot
    /// that came due while no session ran its file stays there for the person to decide.
    pub fn due(&mut self, now: i64) -> Vec<Fire> {
        let mut fires = Vec::new();
        let (zone, jitter) = (self.zone.clone(), self.jitter);
        self.jobs
            .retain_mut(|job| Self::step(job, now, &zone, &jitter, &mut fires));
        if !self.runs_durable() {
            return fires;
        }
        let Ok(mut stored) = self.file.read() else {
            return fires;
        };
        let before = fires.len();
        let session = self.session.clone();
        stored.jobs.retain_mut(|job| {
            let ours = job
                .origin()
                .session
                .as_deref()
                .is_none_or(|owner| owner == session)
                || !job.origin().pid.is_some_and(crate::file::alive);
            !ours || Self::step(job, now, &zone, &jitter, &mut fires)
        });
        if fires.len() > before {
            let _ = self.file.write(&stored);
        }
        fires
    }

    /// Whether `job` stays; a fire is pushed when it came due.
    fn step(
        job: &mut Job,
        now: i64,
        zone: &TimeZone,
        jitter: &Jitter,
        fires: &mut Vec<Fire>,
    ) -> bool {
        if job.next_fire(zone, jitter).is_none_or(|at| at > now) {
            return true;
        }
        let last = job.ages_out(now, jitter);
        fires.push(Fire {
            id: job.id().to_owned(),
            prompt: job.prompt().to_owned(),
            last,
            wakeup: matches!(job.kind(), Kind::Wakeup { .. }),
        });
        job.fired(now);
        job.recurring() && !last
    }

    fn mine(&self, job: &Job) -> bool {
        job.origin()
            .session
            .as_deref()
            .is_none_or(|owner| owner == self.session)
            || !job.origin().pid.is_some_and(crate::file::alive)
    }

    /// Takes the project's lock; only the session holding it runs the durable jobs. Without a
    /// file of durable jobs, nothing is taken: a session that schedules nothing writes nothing.
    fn runs_durable(&self) -> bool {
        self.file.exists() && self.lock.acquire(&self.session)
    }

    fn durable(&self) -> Result<Tasks, Refusal> {
        self.file.read().map_err(|Unreadable| Refusal::Unreadable)
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.lock.release(&self.session);
    }
}

fn new_id() -> String {
    let mut bytes = [0_u8; 4];
    getrandom::fill(&mut bytes).expect("the system has randomness");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A scheduler the tools and the host of a session share.
#[derive(Debug, Clone)]
pub struct Schedule(Arc<Mutex<Scheduler>>);

impl Schedule {
    pub fn new(scheduler: Scheduler) -> Self {
        Self(Arc::new(Mutex::new(scheduler)))
    }

    /// Runs `with` on the scheduler.
    pub fn with<T>(&self, with: impl FnOnce(&mut Scheduler) -> T) -> T {
        with(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

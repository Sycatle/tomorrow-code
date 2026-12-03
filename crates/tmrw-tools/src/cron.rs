use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tmrw_schedule::{Job, Kind, Refusal, Schedule};

use crate::{Tool, parse_input};

/// The entry of a job in `session_crons` of the `Stop` hook.
pub fn entry(job: &Job) -> Value {
    json!({
        "id": job.id(),
        "cron": job.cron().as_str(),
        "prompt": job.prompt(),
        "recurring": job.recurring(),
        "durable": job.durable(),
    })
}

fn describe(job: &Job, max_age_days: i64) -> String {
    let human = job.cron().human();
    match (job.recurring(), job.durable()) {
        (true, true) => format!(
            "Scheduled recurring job {} ({human}). Persisted to .claude/scheduled_tasks.json. \
            Auto-expires after {max_age_days} days. Use CronDelete to cancel sooner.",
            job.id()
        ),
        (true, false) => format!(
            "Scheduled recurring job {} ({human}). Session-only (not written to disk, dies \
            when Claude exits). Auto-expires after {max_age_days} days. Use CronDelete to \
            cancel sooner.",
            job.id()
        ),
        (false, true) => format!(
            "Scheduled one-shot task {} ({human}). Persisted to .claude/scheduled_tasks.json. \
            It will fire once then auto-delete.",
            job.id()
        ),
        (false, false) => format!(
            "Scheduled one-shot task {} ({human}). Session-only (not written to disk, dies \
            when Claude exits). It will fire once then auto-delete.",
            job.id()
        ),
    }
}

pub struct CronCreate {
    schedule: Schedule,
}

impl CronCreate {
    pub fn new(schedule: Schedule) -> Self {
        Self { schedule }
    }
}

#[derive(Deserialize)]
struct Create {
    cron: String,
    prompt: String,
    recurring: Option<bool>,
    durable: Option<bool>,
}

impl Tool for CronCreate {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "CronCreate".into(),
            description: "Schedule a prompt to be enqueued at a future time. Use for both \
                recurring schedules and one-shot reminders.\n\nUses standard 5-field cron in \
                the user's local timezone: minute hour day-of-month month day-of-week. \
                \"0 9 * * *\" means 9am local, no timezone conversion needed.\n\n## One-shot \
                tasks (recurring: false)\n\nFor \"remind me at X\" or \"at <time>, do Y\" \
                requests: fire once then auto-delete. Pin minute/hour/day-of-month/month to \
                specific values.\n\n## Recurring jobs (recurring: true, the default)\n\nFor \
                \"every N minutes\" / \"every hour\" / \"weekdays at 9am\" requests: \
                \"*/5 * * * *\" (every 5 min), \"0 * * * *\" (hourly), \"0 9 * * 1-5\" \
                (weekdays at 9am local).\n\n## Avoid the :00 and :30 minute marks when the \
                task allows it\n\nWhen the request is approximate, pick a minute that is NOT \
                0 or 30. Only use minute 0 or 30 when the user names that exact time and \
                clearly means it.\n\n## Durability\n\nBy default (durable: false) the job \
                lives only in this session. Pass durable: true to persist it to \
                .claude/scheduled_tasks.json so it survives restarts.\n\nJobs only fire \
                while the session is idle. Recurring tasks auto-expire after a number of \
                days: they fire one final time, then are deleted. Tell the user about the \
                limit when scheduling recurring jobs.\n\nReturns a job ID you can pass to \
                CronDelete."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "cron": {
                        "type": "string",
                        "description": "Standard 5-field cron expression in local time: \"M H DoM Mon DoW\" (e.g. \"*/5 * * * *\" = every 5 minutes, \"30 14 28 2 *\" = Feb 28 at 2:30pm local once)."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "The prompt to enqueue at each fire time."
                    },
                    "recurring": {
                        "type": "boolean",
                        "description": "true (default) = fire on every cron match until deleted or auto-expired. false = fire once at the next match, then auto-delete."
                    },
                    "durable": {
                        "type": "boolean",
                        "description": "true = persist to .claude/scheduled_tasks.json and survive restarts. false (default) = in-memory only, dies when this Claude session ends."
                    }
                },
                "required": ["cron", "prompt"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Create>("CronCreate", input)?;
            self.schedule
                .with(|scheduler| {
                    let job = scheduler.create(
                        &input.cron,
                        &input.prompt,
                        input.recurring.unwrap_or(true),
                        input.durable.unwrap_or(false),
                    )?;
                    Ok(describe(&job, scheduler.jitter().max_age_days()))
                })
                .map_err(|refusal: Refusal| refusal.message())
        })
    }
}

pub struct CronDelete {
    schedule: Schedule,
}

impl CronDelete {
    pub fn new(schedule: Schedule) -> Self {
        Self { schedule }
    }
}

#[derive(Deserialize)]
struct Delete {
    id: String,
}

impl Tool for CronDelete {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "CronDelete".into(),
            description: "Cancel a cron job previously scheduled with CronCreate. Removes it \
                from .claude/scheduled_tasks.json (durable jobs) or the in-memory session \
                store (session-only jobs)."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Job ID returned by CronCreate." }
                },
                "required": ["id"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Delete>("CronDelete", input)?;
            self.schedule
                .with(|scheduler| scheduler.delete(&input.id))
                .map(|()| format!("Cancelled job {}.", input.id))
                .map_err(|refusal| refusal.message())
        })
    }
}

pub struct CronList {
    schedule: Schedule,
}

impl CronList {
    pub fn new(schedule: Schedule) -> Self {
        Self { schedule }
    }
}

impl Tool for CronList {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "CronList".into(),
            description: "List all cron jobs scheduled via CronCreate, both durable \
                (.claude/scheduled_tasks.json) and session-only."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let jobs = self
                .schedule
                .with(|scheduler| scheduler.list())
                .map_err(|refusal| refusal.message())?;
            let jobs: Vec<&Job> = jobs
                .iter()
                .filter(|job| matches!(job.kind(), Kind::Cron))
                .collect();
            if jobs.is_empty() {
                return Ok("No scheduled jobs.".into());
            }
            Ok(jobs
                .iter()
                .map(|job| {
                    let mut line = format!("{} - {}", job.id(), job.cron().human());
                    line.push_str(if job.recurring() {
                        " (recurring)"
                    } else {
                        " (one-shot)"
                    });
                    if !job.durable() {
                        line.push_str(" [session-only]");
                    }
                    format!("{line}: {}", job.prompt())
                })
                .collect::<Vec<_>>()
                .join("\n"))
        })
    }
}

pub struct ScheduleWakeup {
    schedule: Schedule,
}

impl ScheduleWakeup {
    pub fn new(schedule: Schedule) -> Self {
        Self { schedule }
    }
}

#[derive(Deserialize)]
struct Wake {
    #[serde(rename = "delaySeconds")]
    delay_seconds: f64,
    reason: Option<String>,
    prompt: String,
}

/// Claude Code clamps the delay to this range.
const MIN_DELAY: f64 = 60.0;
const MAX_DELAY: f64 = 3600.0;

impl Tool for ScheduleWakeup {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "ScheduleWakeup".into(),
            description: "Schedule when to resume work in /loop dynamic mode: the model \
                paces itself. Pass the same /loop prompt back via `prompt` each turn so the \
                next firing repeats the task. Only one wakeup waits at a time: a new call \
                replaces it.\n\nPick delaySeconds between 60 and 3600 (clamped). The prompt \
                cache has a 5 minute TTL: a delay under 300 seconds keeps the cache warm, a \
                longer one pays one cache miss, so do not pick 300 exactly. Idle waits \
                should be 1200 to 1800 seconds. Omit the call to end the loop."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "delaySeconds": {
                        "type": "number",
                        "description": "Seconds from now to wake up. Clamped to [60, 3600]."
                    },
                    "reason": {
                        "type": "string",
                        "description": "One short sentence explaining the chosen delay."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "The /loop input to fire on wake-up. Pass the same string each turn."
                    }
                },
                "required": ["delaySeconds", "prompt"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Wake>("ScheduleWakeup", input)?;
            if !input.delay_seconds.is_finite() || input.prompt.trim().is_empty() {
                return Err("ScheduleWakeup refused: delaySeconds must be a number and prompt must not be empty.".into());
            }
            let delay = input.delay_seconds.clamp(MIN_DELAY, MAX_DELAY).round() as u64;
            let at = self
                .schedule
                .with(|scheduler| scheduler.wake(delay, &input.prompt, input.reason))
                .map_err(|refusal| format!("ScheduleWakeup refused: {}", refusal.message()))?;
            Ok(json!({ "scheduledFor": at, "delaySeconds": delay }).to_string())
        })
    }
}

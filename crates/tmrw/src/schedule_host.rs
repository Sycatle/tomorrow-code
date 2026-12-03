//! The host of the scheduled prompts of a session (decision D1): one task that sleeps until the
//! next fire and queues the prompts that came due, after the turn that runs, so that a prompt
//! only reaches the model while the session is idle.

use std::path::PathBuf;
use tmrw_core::Command;

use tmrw_schedule::{Fire, LoopTicks, Schedule};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Duration, sleep};

/// The task that fires the jobs of a [`Schedule`]; it stops with the host.
pub struct ScheduleHost(JoinHandle<()>);

impl ScheduleHost {
    pub fn start(
        schedule: Schedule,
        commands: mpsc::Sender<Command>,
        project: PathBuf,
        user: Option<PathBuf>,
    ) -> Self {
        let changed = schedule.with(|scheduler| scheduler.changed());
        let mut ticks = LoopTicks::default();
        Self(tokio::spawn(async move {
            loop {
                let now = now_ms();
                let next = schedule.with(|scheduler| scheduler.next_fire());
                match next {
                    None => changed.notified().await,
                    Some(at) if at > now => {
                        let wait = Duration::from_millis(u64::try_from(at - now).unwrap_or(0));
                        tokio::select! {
                            () = sleep(wait) => {}
                            () = changed.notified() => continue,
                        }
                    }
                    Some(_) => {}
                }
                let fires = schedule.with(|scheduler| scheduler.due(now_ms()));
                for fire in fires {
                    if commands
                        .send(Self::prompt(fire, &mut ticks, &project, user.as_deref()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }))
    }

    fn prompt(
        mut fire: Fire,
        ticks: &mut LoopTicks,
        project: &std::path::Path,
        user: Option<&std::path::Path>,
    ) -> Command {
        fire.prompt = ticks.expand(&fire.prompt, project, user);
        let text = match fire.last {
            _ if fire.wakeup => format!("<scheduled-wakeup>\n{}\n</scheduled-wakeup>", fire.prompt),
            true => format!(
                "{}\n\n(This recurring task has expired: this is its last run.)",
                fire.prompt
            ),
            false => fire.prompt,
        };
        Command::Enqueue {
            text,
            images: Vec::new(),
            after_turn: true,
            prepared: None,
            now: false,
        }
    }
}

impl Drop for ScheduleHost {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// The wakeup that waits in a [`Schedule`], for the status row.
pub struct NextWakeup(pub Schedule);

impl std::fmt::Debug for NextWakeup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NextWakeup")
    }
}

impl tmrw_tui::Wakeups for NextWakeup {
    fn next(&self) -> Option<u64> {
        let (at, _) = self.0.with(|scheduler| scheduler.wakeup())?;
        u64::try_from(at / 1000).ok()
    }
}

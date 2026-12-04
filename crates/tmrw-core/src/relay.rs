//! The relay of a session (ADR 0018): what it does while its person is away, and what it does
//! when they come back.
//!
//! A turn ends with the cache warm. Some time before the entry expires, the cost model weighs
//! (D1) reading the warm prefix once more to write a summary, so that a person who returns after
//! the expiry finds the conversation already summarized, or a ping that keeps the entry warm for
//! another lifetime. A person who returns before the expiry throws the summary away, and the
//! session counts the relay as lost. One who returns after it gets (D2) the conversation as it
//! is, a cold compaction, or a new chapter that begins from the summary; `Command::Full` goes
//! back to the full history from a chapter.
//!
//! [`Relay`] holds the state of the wait and decides what follows from what; the planner of
//! `tmrw-context` is its state machine and the [`CacheClock`] its time. The session only makes
//! the calls and tells the journal.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use tmrw_context::{
    Action, Phase, Ping, Preparation, Recourse, RelayInputs, RelayPlanner, RelayPolicy, Return,
};
use tmrw_provider::{ContentBlock, ErrorKind, Message, Role, Usage};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use crate::agent::{Closed, Session};
use crate::clock::CacheClock;
use crate::context::Summarized;
use crate::{Command, Event};

/// What a ping asks: the model writes as little as the provider allows, and nothing of it is
/// kept.
const PING: &str = "<system-reminder>Keep-alive: no answer is needed.</system-reminder>";

/// Message of the error of `Command::Full` when no chapter can be abandoned.
const NO_CHAPTER: &str = "There is no chapter to go back from: the full history is already \
                          what the conversation holds";

/// The summary prepared while the person was away, and what its call used.
pub(crate) struct Prepared {
    summary: Summarized,
    usage: Usage,
}

impl Prepared {
    /// What writing it cost, in tokens read, written and produced: what is lost when it is thrown
    /// away.
    fn tokens(&self) -> u64 {
        let usage = &self.usage;
        usage.input_tokens
            + usage.cache_read_input_tokens
            + usage.cache_creation_input_tokens
            + usage.output_tokens
    }
}

/// When the wait next has something to do, and what.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wake {
    /// Decide whether to prepare the summary, keep the entry warm or let it expire.
    Decide,
    /// The entry of the cache expires.
    Expire,
}

/// What D1 has the session do.
enum Step {
    Prepare(Preparation),
    Ping(Ping),
    Leave,
}

/// The wait of a session for its person: the planner, how often a relay was undone, and the
/// commands that came while the wait was busy.
pub(crate) struct Relay {
    planner: RelayPlanner<Prepared>,
    recourse: Recourse,
    /// How long before the expiry of the entry D1 is weighed.
    margin: Duration,
    /// Commands that came while a summary or a ping was under way, answered after it.
    held: VecDeque<Command>,
}

impl Relay {
    pub(crate) fn new(policy: &RelayPolicy) -> Self {
        let max_prepare = match policy.enabled {
            true => policy.max_prepare,
            false => 0,
        };
        Self {
            planner: RelayPlanner::new(max_prepare, policy.max_pings),
            recourse: Recourse::default(),
            margin: policy.margin,
            held: VecDeque::new(),
        }
    }

    /// When the wait next has something to do, for an entry that expires at `expires`.
    fn next_wake(&self, expires: Option<Instant>) -> Option<(Instant, Wake)> {
        let expires = expires?;
        match self.planner.phase() {
            Phase::Warm | Phase::Ready if self.planner.may_decide() => Some((
                expires.checked_sub(self.margin).unwrap_or(expires),
                Wake::Decide,
            )),
            Phase::Warm | Phase::Ready => Some((expires, Wake::Expire)),
            Phase::Active | Phase::Preparing | Phase::Cold | Phase::ColdReady => None,
        }
    }

    /// The odds D1 is weighed with, as `clock` knows the person; `None` when it cannot tell.
    fn odds(&self, clock: &CacheClock) -> Option<RelayInputs> {
        Some(RelayInputs {
            p_return: clock.odds_after_expiry()?,
            p_full: self.recourse.rate(),
            p_slot: clock.odds_within_ping().filter(|_| self.planner.may_ping()),
        })
    }

    /// The odds D2 is weighed with: the person is back.
    fn returned(&self) -> RelayInputs {
        RelayInputs {
            p_return: 1.0,
            p_full: self.recourse.rate(),
            p_slot: None,
        }
    }

    /// What the session does on the decision of D1: the planner hands the work it may do.
    fn step(&mut self, action: Action) -> Step {
        let step = match action {
            Action::Prepare => self.planner.prepare().map(Step::Prepare),
            Action::Keep => self.planner.ping().map(Step::Ping),
            _ => None,
        };
        step.unwrap_or_else(|| {
            self.planner.leave();
            Step::Leave
        })
    }

    /// The preparation ended: with the summary, or without one.
    fn prepared(&mut self, preparation: Preparation, prepared: Option<Prepared>) {
        match prepared {
            Some(prepared) => self.planner.prepared(preparation, prepared),
            None => self.planner.failed(preparation),
        }
    }

    /// The ping ended: `through` when it kept the entry warm. One that did not lets the entry
    /// expire as it would have.
    fn pinged(&mut self, ping: Ping, through: bool) {
        match through {
            true => self.planner.pinged(ping),
            false => {
                drop(ping);
                self.planner.leave();
            }
        }
    }
}

/// What ends the wait between turns.
pub(crate) enum Waited {
    /// A command; `None` when the channel closed.
    Command(Option<Command>),
    /// An `asyncRewake` hook woke the session.
    Woken,
}

/// Runs `work` while the commands come: only a prompt, the end of the channel, or the wake of a
/// hook cuts it short and is returned. Esc has nothing to stop; the other commands are `held` for
/// after it.
async fn unless_prompted<T>(
    work: impl Future<Output = T>,
    commands: &mut mpsc::Receiver<Command>,
    held: &mut VecDeque<Command>,
    mut wake: Pin<&mut impl Future<Output = ()>>,
) -> Result<T, Waited> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return Ok(done),
            () = &mut wake => return Err(Waited::Woken),
            command = commands.recv() => match command {
                Some(Command::Prompt { .. } | Command::Enqueue { .. }) | None => {
                    return Err(Waited::Command(command));
                }
                Some(Command::Interrupt) => {}
                Some(other) => held.push_back(other),
            },
        }
    }
}

/// The note a prompt sent again over the full history carries: the calls the abandoned chapter
/// ran, which the history does not show.
fn executed_note(executed: &[String]) -> String {
    let calls = executed
        .iter()
        .map(|call| format!("- {call}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "<system-reminder>\nThe conversation went back to its full history. In the chapter that \
         was left, these calls ran and their effects stand, though the history does not show \
         them:\n{calls}\n</system-reminder>"
    )
}

impl Session {
    /// The next command, waiting for it as a session does between turns: a session that relays
    /// uses the wait to prepare the summary or keep the entry warm before it expires. `None`
    /// when the channel is closed.
    /// `woken` ends the wait as a prompt would: what the wait was preparing is cut short the
    /// same way.
    pub(crate) async fn idle(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        mut woken: Pin<&mut impl Future<Output = ()>>,
    ) -> Waited {
        loop {
            if let Some(command) = self.relay.held.pop_front() {
                return Waited::Command(Some(command));
            }
            let wake = match self.budget.waits() {
                true => self.relay.next_wake(self.cache.clock().expires()),
                false => None,
            };
            let Some((at, wake)) = wake else {
                return tokio::select! {
                    command = commands.recv() => Waited::Command(command),
                    () = &mut woken => Waited::Woken,
                };
            };
            tokio::select! {
                command = commands.recv() => return Waited::Command(command),
                () = &mut woken => return Waited::Woken,
                () = sleep_until(at) => {}
            }
            match wake {
                Wake::Decide => match self.consider_wait(commands, woken.as_mut()).await {
                    Ok(None) => {}
                    Ok(Some(waited)) => return waited,
                    Err(Closed) => return Waited::Command(None),
                },
                Wake::Expire => self.relay.planner.expired(),
            }
        }
    }

    /// D1: the entry is about to expire. Weighs preparing the summary and keeping the entry warm
    /// against letting it go, and does what pays. Returns the prompt that cut the work short, or
    /// `Some(None)` when the channel closed meanwhile.
    async fn consider_wait(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        mut woken: Pin<&mut impl Future<Output = ()>>,
    ) -> Result<Option<Waited>, Closed> {
        // Nothing is prepared while a subagent or a command of the session still works.
        let idle = self
            .tools
            .background()
            .is_none_or(|background| background.is_idle(&self.id.0));
        let Some(odds) = self.relay.odds(self.cache.clock()).filter(|_| idle) else {
            self.relay.planner.leave();
            return Ok(None);
        };
        let waiting = self.relay.planner.waiting();
        let (decision, _) = self.weigh_relay(false, &odds, Some(waiting)).await?;
        let mut held = VecDeque::new();
        let cut = match self.relay.step(decision.action) {
            Step::Prepare(preparation) => {
                match unless_prompted(self.summarize_warm(), commands, &mut held, woken.as_mut())
                    .await
                {
                    Ok(written) => {
                        let prepared = written?.map(|(summary, usage)| Prepared { summary, usage });
                        self.relay.prepared(preparation, prepared);
                        None
                    }
                    Err(cut) => {
                        // What the call read of the prefix is spent: the estimate stands for it.
                        self.relay.planner.cut_short(preparation);
                        self.cache.relay_lost(decision.inputs.prompt);
                        Some(cut)
                    }
                }
            }
            Step::Ping(ping) => {
                match unless_prompted(self.ping(), commands, &mut held, woken.as_mut()).await {
                    Ok(through) => {
                        self.relay.pinged(ping, through?);
                        None
                    }
                    Err(cut) => {
                        self.relay.pinged(ping, false);
                        Some(cut)
                    }
                }
            }
            Step::Leave => None,
        };
        self.relay.held.extend(held);
        Ok(cut)
    }

    /// Reads the warm prefix once more, so that the entry lives another lifetime. Whether the
    /// call went through.
    async fn ping(&mut self) -> Result<bool, Closed> {
        self.ping_cache(Message {
            role: Role::User,
            content: vec![ContentBlock::text(PING)],
        })
        .await
    }

    /// A turn ended, whichever way: the wait for the next prompt starts, with the cache warm.
    pub(crate) fn turn_ended(&mut self) {
        self.relay.planner.turn_ended();
        self.cache.turn_ended();
    }

    /// The conversation changed under the summary that was being prepared or waited for.
    pub(crate) fn relay_invalidated(&mut self) {
        self.relay.planner.invalidate();
    }

    /// A prompt is about to be recorded: it ends the wait. Before the expiry the summary is
    /// thrown away; after it, D2 chooses what the conversation goes on from.
    pub(crate) async fn on_prompt(&mut self) -> Result<(), Closed> {
        self.cache.prompted();
        match self.relay.planner.prompt() {
            Return::Direct | Return::Expired { summary: None } => Ok(()),
            Return::Early { thrown } => {
                if let Some(thrown) = thrown {
                    self.cache.relay_lost(thrown.tokens());
                }
                Ok(())
            }
            Return::Expired {
                summary: Some(prepared),
            } => self.return_after_expiry(prepared).await,
        }
    }

    /// D2: the person is back after the expiry, with the summary ready.
    async fn return_after_expiry(&mut self, prepared: Prepared) -> Result<(), Closed> {
        let odds = self.relay.returned();
        let (decision, id) = self.weigh_relay(true, &odds, None).await?;
        // Otherwise the summary is thrown away: the cleaning of a cold cache, if it pays, is
        // the business of the look the call makes.
        if decision.action != Action::Relay {
            return Ok(());
        }
        // The chapter is a compaction: `PreCompact` hooks may block it, and the summary written
        // ahead could not follow instructions they give, so the conversation then goes on whole.
        match self.hooks.pre_compact("auto", None).await {
            Ok(None) => {}
            Ok(Some(_)) => return Ok(()),
            Err(blocked) => {
                return self
                    .emit(Event::HookWarning {
                        session_id: self.id.clone(),
                        message: format!("{blocked}; the conversation goes on without a relay"),
                    })
                    .await;
            }
        }
        let summary = match &prepared.summary {
            Summarized::Text(summary) if self.hooks.hears_post_compact() => {
                summary.clone().into_text()
            }
            _ => String::new(),
        };
        let opaque = prepared.summary.is_opaque();
        let tokens_before = decision.inputs.prompt;
        let (chapter, tokens_after) = self
            .begin_chapter(prepared.summary, tokens_before, id)
            .await;
        self.relay.recourse.relayed();
        if let Some(reminders) = self.reminders.as_mut() {
            reminders.summarized();
        }
        self.hooks.post_compact("auto", || summary).await;
        self.emit(Event::Chapter {
            session_id: self.id.clone(),
            chapter,
            tokens_before,
            tokens_after,
            opaque,
        })
        .await
    }

    /// `Command::Full`: puts the full history back in place of the chapter, and records the
    /// prompt that opened it again, to be answered over the full history. Returns the `Error`
    /// that says why not when there is no chapter to go back from.
    pub(crate) async fn go_full(&mut self) -> Result<Option<Event>, Closed> {
        let Some(abandoned) = self.end_chapter().await else {
            return Ok(Some(
                self.error(ErrorKind::InvalidRequest, NO_CHAPTER.into()),
            ));
        };
        self.relay.recourse.undone();
        if let Some(reminders) = self.reminders.as_mut() {
            reminders.summarized();
        }
        self.emit(Event::ChapterAbandoned {
            session_id: self.id.clone(),
            chapter: abandoned.chapter,
        })
        .await?;
        let mut content = abandoned.prompt;
        if !abandoned.executed.is_empty() {
            content.push(ContentBlock::text(executed_note(&abandoned.executed)));
        }
        self.record(Message {
            role: Role::User,
            content,
        })
        .await;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relay() -> Relay {
        Relay::new(&RelayPolicy::default())
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_wakes_a_margin_before_the_expiry_then_at_it() {
        let mut relay = relay();
        let expires = Instant::now() + Duration::from_secs(300);
        assert_eq!(relay.next_wake(Some(expires)), None, "no turn ended");
        relay.planner.turn_ended();
        assert_eq!(relay.next_wake(None), None, "no lifetime known");
        assert_eq!(
            relay.next_wake(Some(expires)),
            Some((expires - Duration::from_secs(90), Wake::Decide))
        );
        assert!(matches!(relay.step(Action::Continue), Step::Leave));
        assert_eq!(
            relay.next_wake(Some(expires)),
            Some((expires, Wake::Expire))
        );
    }

    #[test]
    fn a_decision_the_planner_cannot_follow_leaves_the_entry() {
        let mut relay = Relay::new(&RelayPolicy {
            enabled: false,
            ..RelayPolicy::default()
        });
        relay.planner.turn_ended();
        assert!(matches!(relay.step(Action::Prepare), Step::Leave));
        assert!(!relay.planner.may_decide());
    }

    #[test]
    fn a_thrown_summary_counts_what_its_call_used() {
        let prepared = Prepared {
            summary: Summarized::Opaque(Vec::new()),
            usage: Usage {
                input_tokens: 10,
                cache_read_input_tokens: 150_000,
                cache_creation_input_tokens: 200,
                output_tokens: 3_000,
                ..Usage::default()
            },
        };
        assert_eq!(prepared.tokens(), 153_210);
    }

    #[tokio::test]
    async fn only_a_prompt_cuts_the_work_of_the_wait_short() {
        let (send, mut commands) = mpsc::channel(8);
        send.send(Command::Context).await.unwrap();
        send.send(Command::Interrupt).await.unwrap();
        let mut held = VecDeque::new();
        let (done, finish) = tokio::sync::oneshot::channel::<()>();
        let work = async move {
            let _ = finish.await;
            7
        };
        let finished = tokio::spawn(async move {
            tokio::task::yield_now().await;
            let _ = done.send(());
        });
        let never_woken = std::pin::pin!(std::future::pending::<()>());
        assert!(matches!(
            unless_prompted(work, &mut commands, &mut held, never_woken).await,
            Ok(7)
        ));
        finished.await.unwrap();
        assert!(matches!(held.pop_front(), Some(Command::Context)));
        assert!(held.is_empty(), "Esc has nothing to stop");

        send.send(Command::Prompt {
            text: "back".into(),
            images: Vec::new(),
        })
        .await
        .unwrap();
        let never = std::future::pending::<()>();
        let never_woken = std::pin::pin!(std::future::pending::<()>());
        assert!(matches!(
            unless_prompted(never, &mut commands, &mut held, never_woken).await,
            Err(Waited::Command(Some(Command::Prompt { .. })))
        ));
    }

    #[tokio::test]
    async fn the_wake_of_a_hook_cuts_the_work_of_the_wait_short_as_a_prompt_does() {
        let (send, mut commands) = mpsc::channel(8);
        send.send(Command::Context).await.unwrap();
        let mut held = VecDeque::new();
        // The work of the wait never ends; the hook wakes the session.
        let preparing = std::future::pending::<()>();
        let (wake, woken) = tokio::sync::oneshot::channel::<()>();
        let woken = std::pin::pin!(async move {
            let _ = woken.await;
        });
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            let _ = wake.send(());
        });
        assert!(matches!(
            unless_prompted(preparing, &mut commands, &mut held, woken).await,
            Err(Waited::Woken)
        ));
        // A command that came meanwhile is held, not lost.
        assert!(matches!(held.pop_front(), Some(Command::Context)));
    }
}

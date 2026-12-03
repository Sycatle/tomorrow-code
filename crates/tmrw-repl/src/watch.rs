use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::stop::StopSignal;

/// QuickJS calls the interrupt handler once every 10 000 bytecode operations
/// (`JS_INTERRUPT_COUNTER_INIT`): one tick of the step budget.
const OPS_PER_TICK: u64 = 10_000;
/// A turn's step budget, in ticks: 500 million operations.
const TURN_TICKS: u64 = 50_000;

/// Why the watch stopped the script's own code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Halt {
    Clock(Duration),
    Budget,
    User,
}

impl Halt {
    /// The error the model reads, for the clock and the step budget.
    pub(crate) fn message(self) -> Option<String> {
        match self {
            Self::Clock(bound) => Some(format!(
                "REPL: the script ran past {} ms, its own running time (timeout_ms), and was stopped. \
                 Time spent inside the tool calls it awaits is not counted. Slow built-in calls, such \
                 as a regular expression match over a long input, use that time up: give such calls \
                 less to do, or raise timeout_ms (600000 at most).",
                bound.as_millis()
            )),
            Self::Budget => Some(format!(
                "REPL: a turn ran {} steps, its budget (a step is one bytecode operation of the \
                 script), and was stopped. A turn is the code that runs from the script's start or a \
                 tool call's result until the next tool call's result. End the loop, or await a tool \
                 call in it.",
                TURN_TICKS * OPS_PER_TICK
            )),
            Self::User => None,
        }
    }
}

/// The script's own running time and its turn's steps, read by QuickJS's interrupt handler.
#[derive(Debug, Default)]
pub(crate) struct Watch(Mutex<Clock>);

#[derive(Debug, Default)]
struct Clock {
    bound: Duration,
    spent: Duration,
    since: Option<Instant>,
    ticks: u64,
    halt: Option<Halt>,
    stop: Option<StopSignal>,
}

impl Watch {
    pub(crate) fn begin(&self, bound: Duration, stop: StopSignal) {
        *self.lock() = Clock {
            bound,
            stop: Some(stop),
            ..Clock::default()
        };
    }

    /// The script's code starts or resumes: a new turn.
    pub(crate) fn enter(&self) {
        let mut clock = self.lock();
        clock.since = Some(Instant::now());
        clock.ticks = 0;
    }

    pub(crate) fn leave(&self) {
        let mut clock = self.lock();
        if let Some(since) = clock.since.take() {
            clock.spent += since.elapsed();
        }
    }

    pub(crate) fn end(&self) {
        let mut clock = self.lock();
        clock.since = None;
        clock.stop = None;
    }

    pub(crate) fn halt(&self) -> Option<Halt> {
        self.lock().halt
    }

    /// The interrupt handler: true stops the running code with an uncatchable error.
    pub(crate) fn tick(&self) -> bool {
        let mut clock = self.lock();
        let Some(since) = clock.since else {
            return false;
        };
        if clock.halt.is_some() {
            return true;
        }
        clock.ticks += 1;
        clock.halt = if clock.stop.as_ref().is_some_and(StopSignal::is_raised) {
            Some(Halt::User)
        } else if clock.spent + since.elapsed() > clock.bound {
            Some(Halt::Clock(clock.bound))
        } else if clock.ticks > TURN_TICKS {
            Some(Halt::Budget)
        } else {
            None
        };
        clock.halt.is_some()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Clock> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

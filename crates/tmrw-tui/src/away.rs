//! The recap shown to the person who comes back (`awaySummaryEnabled` of Claude Code 2.1.330):
//! their first key after an absence asks the core for a one-line recap, once per absence, and
//! only when a turn ended since the last one.

use std::time::{Duration, Instant};

/// How long without a key makes an absence.
const AWAY: Duration = Duration::from_secs(5 * 60);

#[derive(Debug)]
pub(crate) struct AwayRecap {
    enabled: bool,
    last_key: Instant,
    /// The turns the conversation held at the last recap.
    recapped: usize,
}

impl Default for AwayRecap {
    fn default() -> Self {
        Self {
            enabled: true,
            last_key: Instant::now(),
            recapped: 0,
        }
    }
}

impl AwayRecap {
    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// A key came, the conversation holding `turns` finished turns: whether it ends an absence
    /// that a recap should greet. `running`: a turn runs, and the recap waits for the next one.
    pub(crate) fn key(&mut self, turns: usize, running: bool) -> bool {
        let away = std::mem::replace(&mut self.last_key, Instant::now()).elapsed() >= AWAY;
        let due = self.enabled && away && !running && turns > self.recapped;
        if due {
            self.recapped = turns;
        }
        due
    }

    /// A recap was asked by hand: the next absence needs a turn after it.
    pub(crate) fn recapped(&mut self, turns: usize) {
        self.recapped = turns;
    }
}

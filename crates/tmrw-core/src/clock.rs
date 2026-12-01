//! When the prompt cache entry of a session goes cold, and how long the person is away between
//! two turns (ADR 0018): the times the relay and the cold clean-up decide from.
//!
//! The clock reads the tokio clock, so that a test that pauses time ages a session in an
//! instant. It knows the lifetimes the provider reports and nothing of prices: the session asks
//! it `τ`, how long the entry has left, and the [`GapLaw`] it keeps of the gaps between a turn
//! and the next prompt.

use std::time::Duration;

use tmrw_context::GapLaw;
use tokio::time::Instant;

pub(crate) struct CacheClock {
    /// When the last counted call ended: the cache entry it left lives from then.
    last_at: Option<Instant>,
    /// When the entry the calls of this run left goes cold, by the lifetimes of the provider;
    /// `None` before a call wrote or read one.
    expires: Option<Instant>,
    /// What the provider granted the entry at the last call that told: what a ping would add.
    lifetime: Option<Duration>,
    /// The conversation had a past before this run, whose cache entry is long gone if this run
    /// has made no call.
    past: bool,
    /// The conversation was rewritten from the start (an abandoned chapter): the entry that is
    /// left is not its prefix, until a call writes the new one.
    cooled: bool,
    /// When the turn that is waiting for its next prompt ended.
    turn_ended: Option<Instant>,
    gaps: GapLaw,
}

impl CacheClock {
    /// The clock of a conversation that `past` says had calls before this run.
    pub(crate) fn new(past: bool) -> Self {
        Self {
            last_at: None,
            expires: None,
            lifetime: None,
            past,
            cooled: false,
            turn_ended: None,
            gaps: GapLaw::default(),
        }
    }

    /// Whether the entry the last call left had gone cold by `now`.
    pub(crate) fn expired_at(&self, now: Instant) -> bool {
        self.expires.is_some_and(|at| now >= at)
    }

    /// Seconds from the last call to `now`, if there was one.
    pub(crate) fn idle_secs_at(&self, now: Instant) -> Option<u64> {
        self.last_at.map(|at| now.duration_since(at).as_secs())
    }

    /// A call ended at `now`, and the provider says its entry lives `lives` more.
    pub(crate) fn touched(&mut self, now: Instant, lives: Option<Duration>) {
        self.last_at = Some(now);
        self.cooled = false;
        if let Some(lives) = lives {
            self.lifetime = Some(lives);
            let until = now + lives;
            self.expires = Some(self.expires.map_or(until, |at| at.max(until)));
        }
    }

    /// Whether the cache entry of the conversation is gone, for a cache that lives `ttl`: the
    /// last call is older than that, or this run has made none and the conversation has a past.
    pub(crate) fn cold(&self, ttl: Duration) -> bool {
        if self.cooled {
            return true;
        }
        match self.last_at {
            Some(at) => at.elapsed() >= ttl,
            None => self.past,
        }
    }

    /// The entry no longer holds the conversation: the next rewrite costs no miss.
    pub(crate) fn cooled(&mut self) {
        self.cooled = true;
    }

    /// `τ`: how long the entry has left, nothing once it is gone; `None` while no call has told.
    #[cfg(test)]
    pub(crate) fn remaining(&self) -> Option<Duration> {
        self.expires
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    /// When the entry goes cold, if a call has told.
    pub(crate) fn expires(&self) -> Option<Instant> {
        self.expires
    }

    /// The turn ended: the wait for the next prompt starts.
    pub(crate) fn turn_ended(&mut self) {
        self.turn_ended = Some(Instant::now());
    }

    /// A prompt arrived: the gap since the turn ended joins the law, and is returned.
    pub(crate) fn prompted(&mut self) -> Option<Duration> {
        let gap = self.turn_ended.take()?.elapsed();
        self.gaps.observe(gap.as_secs_f64());
        Some(gap)
    }

    /// `p`: the odds that the prompt that ends the wait comes after the entry expires, given how
    /// long the person has been away. `None` when no turn is waiting or no call told a lifetime.
    pub(crate) fn odds_after_expiry(&self) -> Option<f64> {
        let (ended, expires) = (self.turn_ended?, self.expires?);
        Some(self.gaps.odds_after(
            ended.elapsed().as_secs_f64(),
            expires.saturating_duration_since(ended).as_secs_f64(),
        ))
    }

    /// `h`: the odds that the prompt that ends the wait comes within the lifetime a ping would
    /// add to the entry, after it would have expired. `None` when no turn is waiting or no call
    /// told a lifetime.
    pub(crate) fn odds_within_ping(&self) -> Option<f64> {
        let (ended, expires, lifetime) = (self.turn_ended?, self.expires?, self.lifetime?);
        let from = expires.saturating_duration_since(ended).as_secs_f64();
        Some(self.gaps.odds_within(
            ended.elapsed().as_secs_f64(),
            from,
            from + lifetime.as_secs_f64(),
        ))
    }

    /// The clock as a test wants it to have aged.
    #[cfg(test)]
    pub(crate) fn aged(&mut self, last_at: Option<Instant>, expires: Option<Instant>) {
        self.last_at = last_at;
        self.expires = expires;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(300);

    #[tokio::test(start_paused = true)]
    async fn the_entry_has_left_what_the_provider_granted_less_the_time_gone() {
        let mut clock = CacheClock::new(false);
        assert_eq!(clock.remaining(), None);
        clock.touched(Instant::now(), Some(TTL));
        assert_eq!(clock.remaining(), Some(TTL));
        tokio::time::advance(Duration::from_secs(100)).await;
        assert_eq!(clock.remaining(), Some(Duration::from_secs(200)));
        assert!(!clock.cold(TTL));
        assert!(!clock.expired_at(Instant::now()));
        tokio::time::advance(Duration::from_secs(200)).await;
        assert_eq!(clock.remaining(), Some(Duration::ZERO));
        assert!(clock.cold(TTL));
        assert!(clock.expired_at(Instant::now()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_later_call_renews_the_entry_and_a_shorter_one_does_not_cut_it() {
        let mut clock = CacheClock::new(false);
        clock.touched(Instant::now(), Some(Duration::from_secs(3_600)));
        tokio::time::advance(Duration::from_secs(10)).await;
        clock.touched(Instant::now(), Some(TTL));
        assert_eq!(clock.remaining(), Some(Duration::from_secs(3_590)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_resumed_conversation_is_cold_until_a_call_is_made() {
        let mut clock = CacheClock::new(true);
        assert!(clock.cold(TTL));
        clock.touched(Instant::now(), Some(TTL));
        assert!(!clock.cold(TTL));
        clock.cooled();
        assert!(clock.cold(TTL), "an abandoned chapter left another prefix");
        clock.touched(Instant::now(), Some(TTL));
        assert!(!clock.cold(TTL));
        assert!(!CacheClock::new(false).cold(TTL));
    }

    #[tokio::test(start_paused = true)]
    async fn the_gaps_between_a_turn_and_the_next_prompt_are_learned() {
        let mut clock = CacheClock::new(false);
        assert_eq!(clock.prompted(), None, "no turn ended before the first");
        clock.turn_ended();
        tokio::time::advance(Duration::from_secs(40)).await;
        assert_eq!(clock.prompted(), Some(Duration::from_secs(40)));
        assert_eq!(clock.prompted(), None, "a prompt after a prompt is no gap");
    }

    #[tokio::test(start_paused = true)]
    async fn a_ping_is_weighed_on_the_returns_within_the_lifetime_it_adds() {
        let mut clock = CacheClock::new(false);
        assert_eq!(clock.odds_within_ping(), None);
        // The person came back after seven minutes, four times.
        for _ in 0..4 {
            clock.touched(Instant::now(), Some(TTL));
            clock.turn_ended();
            tokio::time::advance(Duration::from_secs(420)).await;
            clock.prompted();
        }
        clock.touched(Instant::now(), Some(TTL));
        clock.turn_ended();
        tokio::time::advance(Duration::from_secs(210)).await;
        // From 300 s to 600 s: the four returns, against three of prior.
        let h = clock.odds_within_ping().unwrap();
        assert!((h - 4.0 / 7.0).abs() < 1e-9, "{h}");
    }
}

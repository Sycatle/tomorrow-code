//! The fan-out of subagents (ADR 0018): siblings that open with the same prefix (tools, system
//! prompt, project context) read it from the cache when it is there. When it is not, the first
//! of them writes it with its first call and the others wait for that call to end, at most a set
//! delay, instead of each paying the write. A subagent launched alone pays nothing more.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tmrw_provider::ToolSpec;
use tokio::sync::watch;
use tokio::time::Instant;

/// Where the prefix of one key is.
enum Slot {
    /// A sibling is writing it; the receiver learns when it is done.
    Warming(watch::Receiver<bool>),
    /// It is in the cache until then.
    Warm(Instant),
}

/// The prefixes the subagents of a session open with, and whether they are in the cache.
pub(crate) struct Stagger {
    /// How long at most a sibling waits for the prefix to be written.
    max_wait: Duration,
    /// How long a prefix must still have in the cache to be read without a warm-up: `τ` over
    /// the margin.
    margin: Duration,
    slots: Mutex<HashMap<u64, Slot>>,
}

/// The prefix a session opens with, as the cache sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct PrefixKey(u64);

impl PrefixKey {
    /// The prefix of a request of `model` with `system`, the tools `specs` and the project
    /// context `context`: the same bytes, the same entry. The deferred tools are left out, as the
    /// APIs leave them out of the cached prefix.
    pub(crate) fn of(model: &str, system: &str, specs: &[ToolSpec], context: Option<&str>) -> Self {
        let mut hasher = DefaultHasher::new();
        model.hash(&mut hasher);
        system.hash(&mut hasher);
        for spec in specs.iter().filter(|spec| !spec.defer_loading) {
            spec.name.hash(&mut hasher);
            spec.description.hash(&mut hasher);
            spec.input_schema.to_string().hash(&mut hasher);
        }
        context.hash(&mut hasher);
        Self(hasher.finish())
    }

    /// The key that routes the requests of every session opening with this prefix to the same
    /// cache (OpenAI `prompt_cache_key`): a subagent finds there what its parent wrote.
    pub(crate) fn cache_key(self) -> String {
        format!("tmrw-{:016x}", self.0)
    }
}

/// The sibling whose first call writes the prefix for the others. Dropped without [`Warmer::warmed`], it
/// lets them go, and the next one to come warms the prefix again.
pub(crate) struct Warmer {
    stagger: Arc<Stagger>,
    key: PrefixKey,
    done: watch::Sender<bool>,
}

impl Warmer {
    /// The prefix is in the cache until `until`: the siblings that wait for it go, and the ones
    /// that come before then read it at once.
    pub(crate) fn warmed(self, until: Instant) {
        self.stagger.lock().insert(self.key.0, Slot::Warm(until));
        let _ = self.done.send(true);
    }
}

impl Drop for Warmer {
    fn drop(&mut self) {
        let mut slots = self.stagger.lock();
        if matches!(slots.get(&self.key.0), Some(Slot::Warming(_))) {
            slots.remove(&self.key.0);
        }
    }
}

impl Stagger {
    pub(crate) fn new(max_wait: Duration, margin: Duration) -> Arc<Self> {
        Arc::new(Self {
            max_wait,
            margin,
            slots: Mutex::default(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The turn of a subagent that opens with the prefix `key`: `None` when it may call now (the
    /// prefix is warm, or it waited for a sibling to write it), the [`Warmer`] when it is the
    /// one to write it first.
    pub(crate) async fn enter(self: &Arc<Self>, key: PrefixKey) -> Option<Warmer> {
        let mut waiting = {
            let mut slots = self.lock();
            match slots.get(&key.0) {
                Some(Slot::Warm(until))
                    if until.saturating_duration_since(Instant::now()) > self.margin =>
                {
                    return None;
                }
                Some(Slot::Warming(done)) => done.clone(),
                _ => {
                    let (done, receiver) = watch::channel(false);
                    slots.insert(key.0, Slot::Warming(receiver));
                    return Some(Warmer {
                        stagger: self.clone(),
                        key,
                        done,
                    });
                }
            }
        };
        // Written, dropped or late: the sibling goes either way.
        let _ = tokio::time::timeout(self.max_wait, waiting.wait_for(|done| *done)).await;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(3_600);

    fn stagger() -> Arc<Stagger> {
        Stagger::new(Duration::from_secs(2), Duration::from_secs(90))
    }

    fn key(n: u64) -> PrefixKey {
        PrefixKey(n)
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_sibling_warms_and_the_others_wait_for_it() {
        let stagger = stagger();
        let warmer = stagger.enter(key(1)).await.expect("the first warms");
        let waiting = tokio::spawn({
            let stagger = stagger.clone();
            async move {
                let at = Instant::now();
                assert!(stagger.enter(key(1)).await.is_none());
                at.elapsed()
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        warmer.warmed(Instant::now() + TTL);
        assert_eq!(waiting.await.unwrap(), Duration::from_millis(300));
        assert!(stagger.enter(key(1)).await.is_none(), "warm: no wait");
        assert!(
            stagger.enter(key(2)).await.is_some(),
            "another prefix has its own warm-up"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_sibling_waits_no_longer_than_the_delay() {
        let stagger = stagger();
        let _warmer = stagger.enter(key(1)).await.unwrap();
        let at = Instant::now();
        assert!(stagger.enter(key(1)).await.is_none());
        assert_eq!(at.elapsed(), Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn a_warm_up_that_fails_lets_the_others_go_and_the_next_one_warms() {
        let stagger = stagger();
        let warmer = stagger.enter(key(1)).await.unwrap();
        let waiting = tokio::spawn({
            let stagger = stagger.clone();
            async move { stagger.enter(key(1)).await.is_none() }
        });
        tokio::task::yield_now().await;
        drop(warmer);
        assert!(waiting.await.unwrap());
        assert!(stagger.enter(key(1)).await.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_prefix_about_to_expire_is_warmed_again() {
        let stagger = stagger();
        stagger
            .enter(key(1))
            .await
            .unwrap()
            .warmed(Instant::now() + Duration::from_secs(60));
        assert!(stagger.enter(key(1)).await.is_some(), "τ under the margin");
    }

    #[test]
    fn the_key_follows_every_part_of_the_prefix() {
        let spec = ToolSpec {
            defer_loading: false,
            name: "Read".into(),
            description: "reads".into(),
            input_schema: serde_json::json!({}),
        };
        let base = PrefixKey::of("m", "s", std::slice::from_ref(&spec), Some("c"));
        assert_eq!(
            base,
            PrefixKey::of("m", "s", std::slice::from_ref(&spec), Some("c"))
        );
        assert_ne!(base, PrefixKey::of("m", "s", &[], Some("c")));
        assert_ne!(
            base,
            PrefixKey::of("m", "s", std::slice::from_ref(&spec), None)
        );
        assert_ne!(
            base,
            PrefixKey::of("n", "s", std::slice::from_ref(&spec), Some("c"))
        );
    }
}

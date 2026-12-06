//! The managed quota (decision « Charge cognitive et usage intensif », Quota géré): past 85 % of
//! the 5 h or 7 d window of an account, the sessions on it wrap up (the core tells the model);
//! once a wrapped-up session is idle, it goes on on another account of its provider that has room,
//! else it waits in the « after the reopening » queue with the account and the hour its window
//! reopens. The pilot takes the same way: its next item starts on an account with room, or waits
//! for the reopening. The queue is kept in a file, so that a daemon started again takes it back.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use tmrw_provider::{AccountRegistry, Method};

use super::jobs::{Card, JobState, Jobs, Kind};

/// The share of a window past which the sessions of the account wrap up.
pub(crate) const SOON: f64 = 0.85;
/// The provider whose subscription windows the daemon follows.
const PROVIDER: &str = tmrw_provider::ANTHROPIC;
/// How often the daemon looks at the windows and the queue.
const EVERY: Duration = Duration::from_secs(30);
/// What a session moved to another account is told.
pub(super) const MOVED: &str = "The usage window of the previous account was nearly full: the session goes on on another account. Go on from where the work stands.";

/// What a session is told when its window reopens.
pub(super) const REOPENED: &str = "The usage window reopened. Go on from where the work stands.";
/// When a full window whose reset the provider did not say is looked at again.
const UNKNOWN_RESET: u64 = 3600;

/// The name of the queue file, in the data folder of tmrw.
pub(crate) const FILE: &str = "quota-queue.json";

/// One account as its last quota says: how full its fullest window is, and when the windows past
/// the wrap-up reopen (Unix seconds).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Room {
    pub provider: String,
    pub name: String,
    pub default: bool,
    pub fullest: f64,
    pub reopens: Option<u64>,
}

impl Room {
    fn has_room(&self) -> bool {
        self.fullest < SOON
    }

    fn id(&self) -> String {
        format!("{}/{}", self.provider, self.name)
    }
}

/// The subscription accounts of the registry at `path`, each with its room at `now`: a window
/// whose reset has passed is empty again, whatever the last quota said.
pub(super) fn rooms(path: &Path, now: u64) -> Vec<Room> {
    let Ok(registry) = AccountRegistry::new(path).load() else {
        return Vec::new();
    };
    registry
        .accounts
        .iter()
        .filter(|account| account.method == Method::Oauth)
        .map(|account| {
            let windows: Vec<&tmrw_provider::Window> = account
                .quota
                .iter()
                .flat_map(|quota| [quota.five_hour.as_ref(), quota.seven_day.as_ref()])
                .flatten()
                .filter(|window| window.reset.is_none_or(|reset| reset > now))
                .collect();
            Room {
                provider: account.provider.clone(),
                name: account.name.clone(),
                default: registry.default.get(&account.provider) == Some(&account.name),
                fullest: windows
                    .iter()
                    .map(|window| window.utilization)
                    .fold(0.0, f64::max),
                reopens: windows
                    .iter()
                    .filter(|window| window.utilization >= SOON)
                    .filter_map(|window| window.reset)
                    .max(),
            }
        })
        .collect()
}

/// What waits for the reopening of a window: a session, or the pilot (no session).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Waiting {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// `provider/name` of the full account.
    pub account: String,
    /// When its window reopens (Unix seconds).
    pub reopens: u64,
}

/// What the file keeps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    /// The sessions seen working on a full account: they wrap up, and move once idle.
    #[serde(default)]
    winding: BTreeSet<String>,
    #[serde(default)]
    queue: Vec<Waiting>,
}

/// A session as the steward sees it.
#[derive(Debug, Clone)]
pub(super) struct Seen {
    pub id: String,
    /// The account named by `--account`, the default one without.
    pub account: Option<String>,
    pub state: JobState,
}

impl Seen {
    /// The background sessions of `cards`.
    pub(super) fn of(cards: &[Card]) -> Vec<Self> {
        cards
            .iter()
            .filter(|card| card.kind == Kind::Background)
            .map(|card| Self {
                id: card.id.clone(),
                account: account_flag(&card.args),
                state: card.state,
            })
            .collect()
    }
}

/// The value of `--account` in the options of a worker.
pub(super) fn account_flag(args: &[String]) -> Option<String> {
    let mut last = None;
    let mut options = args.iter();
    while let Some(arg) = options.next() {
        if let Some(value) = arg.strip_prefix("--account=") {
            last = Some(value.to_owned());
        } else if arg == "--account" {
            last = options.next().cloned();
        }
    }
    last
}

/// What the daemon does for the windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Step {
    /// The session goes on on the account `to` (its name).
    Move { session: String, to: String },
    /// The session waits for the reopening of its window.
    Hold { session: String, reopens: u64 },
    /// The window of the session reopened: it goes on (`--resume` if its worker is gone).
    Resume { session: String },
}

/// The queue « after the reopening » and the sessions that wind up, kept in a file.
pub(crate) struct Steward {
    file: PathBuf,
    kept: Mutex<Kept>,
}

impl Steward {
    /// The steward of the queue kept at `file`.
    pub(crate) fn open(file: PathBuf) -> Self {
        let kept = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            file,
            kept: Mutex::new(kept),
        }
    }

    fn save(&self, kept: &Kept) {
        if let Ok(text) = serde_json::to_string_pretty(kept) {
            let temporary = self.file.with_extension("json.tmp");
            if std::fs::write(&temporary, text).is_ok() {
                let _ = std::fs::rename(&temporary, &self.file);
            }
        }
    }

    /// What waits, the first to reopen first.
    pub(crate) fn queue(&self) -> Vec<Waiting> {
        let mut queue = self
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .queue
            .clone();
        queue.sort_by_key(|waiting| waiting.reopens);
        queue
    }

    /// Looks at the sessions against the windows of the accounts at `now`: a session seen working
    /// on a full account winds up; once idle, it moves to the least full account of its provider
    /// that has room, else it waits for the reopening of its window.
    pub(super) fn look(&self, sessions: &[Seen], rooms: &[Room], now: u64) -> Vec<Step> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let before = kept.clone();
        let mut steps = Vec::new();
        let (due, waiting): (Vec<Waiting>, Vec<Waiting>) = std::mem::take(&mut kept.queue)
            .into_iter()
            .partition(|waiting| waiting.reopens <= now);
        kept.queue = waiting;
        steps.extend(
            due.into_iter()
                .filter_map(|waiting| waiting.session)
                .map(|session| Step::Resume { session }),
        );
        for session in sessions {
            let room = rooms.iter().find(|room| match &session.account {
                Some(name) => room.name == *name,
                None => room.provider == PROVIDER && room.default,
            });
            let Some(room) = room.filter(|room| !room.has_room()) else {
                kept.winding.remove(&session.id);
                continue;
            };
            match session.state {
                JobState::Starting | JobState::Working => {
                    kept.winding.insert(session.id.clone());
                }
                JobState::Idle if kept.winding.remove(&session.id) => {
                    match other(rooms, &room.provider) {
                        Some(to) => steps.push(Step::Move {
                            session: session.id.clone(),
                            to: to.name.clone(),
                        }),
                        None => {
                            let reopens = room.reopens.unwrap_or(now + UNKNOWN_RESET);
                            kept.queue.push(Waiting {
                                session: Some(session.id.clone()),
                                account: room.id(),
                                reopens,
                            });
                            steps.push(Step::Hold {
                                session: session.id.clone(),
                                reopens,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        if *kept != before {
            self.save(&kept);
        }
        steps
    }

    /// The account the pilot starts its next item on: `Ok(None)` the default one, `Ok(Some)` the
    /// name of another of the provider with room; `Err` the hour the window of the default one
    /// reopens, the pilot waiting in the queue until then.
    pub(super) fn pick(&self, rooms: &[Room], now: u64) -> Result<Option<String>, u64> {
        let Some(default) = rooms
            .iter()
            .find(|room| room.provider == PROVIDER && room.default)
        else {
            return Ok(None);
        };
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if default.has_room() {
            // The window reopened: the pilot goes on.
            let before = kept.queue.len();
            kept.queue.retain(|waiting| waiting.session.is_some());
            if kept.queue.len() != before {
                self.save(&kept);
            }
            return Ok(None);
        }
        if let Some(to) = other(rooms, PROVIDER) {
            return Ok(Some(to.name.clone()));
        }
        let reopens = default.reopens.unwrap_or(now + UNKNOWN_RESET);
        if !kept.queue.iter().any(|waiting| waiting.session.is_none()) {
            kept.queue.push(Waiting {
                session: None,
                account: default.id(),
                reopens,
            });
            self.save(&kept);
        }
        Err(reopens)
    }
}

/// The least full account of `provider` that has room.
fn other<'a>(rooms: &'a [Room], provider: &str) -> Option<&'a Room> {
    rooms
        .iter()
        .filter(|room| room.provider == provider && room.has_room())
        .min_by(|a, b| a.fullest.total_cmp(&b.fullest))
}

/// The account a session on `account` (its `--account`, the default one without) runs on, what
/// its windows leave at `now`, and when the queue resumes the session or its account.
pub(crate) fn standing(
    registry: &Path,
    queue: &Path,
    account: Option<&str>,
    session: Option<&str>,
    now: u64,
) -> Option<tmrw_web_types::AccountStanding> {
    let loaded = AccountRegistry::new(registry).load().ok()?;
    let found = match account {
        Some(name) => loaded.get(PROVIDER, name),
        None => loaded.default_of(PROVIDER),
    }
    .filter(|found| found.method == Method::Oauth)?;
    let left = |window: Option<&tmrw_provider::Window>| match window {
        Some(window) if window.reset.is_none_or(|reset| reset > now) => {
            (100.0 - window.utilization * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8
        }
        _ => 100,
    };
    let quota = found.quota.as_ref();
    let id = format!("{PROVIDER}/{}", found.name);
    let resumes_at = Steward::open(queue.to_path_buf())
        .queue()
        .into_iter()
        .find(|waiting| {
            waiting.account == id || (session.is_some() && waiting.session.as_deref() == session)
        })
        .and_then(|waiting| i64::try_from(waiting.reopens).ok());
    Some(tmrw_web_types::AccountStanding {
        account: found.name.clone(),
        five_hour_left: left(quota.and_then(|quota| quota.five_hour.as_ref())),
        seven_day_left: left(quota.and_then(|quota| quota.seven_day.as_ref())),
        resumes_at,
    })
}

/// The standing of the account of a session in the footer of the TUI, read again every few
/// seconds rather than at each frame.
pub(crate) struct Footing {
    account: Option<String>,
    session: Option<String>,
    last: Mutex<Option<(std::time::Instant, Option<tmrw_tui::Standing>)>>,
}

impl std::fmt::Debug for Footing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Footing")
    }
}

impl Footing {
    pub(crate) fn new(account: Option<String>, session: Option<String>) -> Self {
        Self {
            account,
            session,
            last: Mutex::new(None),
        }
    }
}

impl tmrw_tui::Accounting for Footing {
    fn standing(&self) -> Option<tmrw_tui::Standing> {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, standing)) = last.as_ref()
            && at.elapsed() < Duration::from_secs(10)
        {
            return standing.clone();
        }
        let standing = tmrw_config::Dirs::from_env().ok().and_then(|dirs| {
            standing(
                &dirs.accounts_registry(),
                &dirs.data().join(FILE),
                self.account.as_deref(),
                self.session.as_deref(),
                now(),
            )
        });
        let standing = standing.map(|standing| tmrw_tui::Standing {
            account: standing.account,
            five_hour_left: standing.five_hour_left,
            seven_day_left: standing.seven_day_left,
            resumes_at: standing.resumes_at.and_then(|at| u64::try_from(at).ok()),
        });
        *last = Some((std::time::Instant::now(), standing.clone()));
        standing
    }
}

/// Looks at the sessions of `jobs` every [`EVERY`] and applies the steps.
pub(super) async fn run(steward: Arc<Steward>, jobs: Arc<Jobs>, registry: PathBuf) {
    let exe = std::env::current_exe().unwrap_or_default();
    loop {
        let rooms = rooms(&registry, now());
        let sessions = Seen::of(&jobs.list());
        for step in steward.look(&sessions, &rooms, now()) {
            match step {
                Step::Move { session, to } => {
                    if jobs
                        .relaunch_with(&session, exe.clone(), "account", &to)
                        .await
                        .is_ok()
                    {
                        let _ = jobs.reply(&session, MOVED).await;
                    }
                }
                Step::Hold { session, reopens } => {
                    tracing::info!("{session} waits for the reopening at {reopens}");
                }
                Step::Resume { session } => {
                    let exited = jobs
                        .list()
                        .iter()
                        .any(|card| card.id == session && card.state == JobState::Exited);
                    if exited && jobs.respawn(&session, exe.clone()).await.is_err() {
                        continue;
                    }
                    let _ = jobs.reply(&session, REOPENED).await;
                }
            }
        }
        tokio::time::sleep(EVERY).await;
    }
}

/// Unix seconds.
pub(super) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(name: &str, default: bool, fullest: f64, reopens: u64) -> Room {
        Room {
            provider: PROVIDER.to_owned(),
            name: name.to_owned(),
            default,
            fullest,
            reopens: (fullest >= SOON).then_some(reopens),
        }
    }

    fn seen(id: &str, account: Option<&str>, state: JobState) -> Seen {
        Seen {
            id: id.to_owned(),
            account: account.map(str::to_owned),
            state,
        }
    }

    fn steward(dir: &Path) -> Steward {
        Steward::open(dir.join(FILE))
    }

    #[test]
    fn a_session_that_wrapped_up_on_a_full_account_moves_to_the_one_with_room() {
        let dir = tempfile::tempdir().unwrap();
        let steward = steward(dir.path());
        let rooms = [
            room("perso", true, 0.86, 2_000),
            room("pro", false, 0.40, 0),
            room("team", false, 0.60, 0),
        ];
        let working = [seen("s1", None, JobState::Working)];
        assert_eq!(steward.look(&working, &rooms, 1_000), []);
        let idle = [seen("s1", None, JobState::Idle)];
        assert_eq!(
            steward.look(&idle, &rooms, 1_010),
            [Step::Move {
                session: "s1".into(),
                to: "pro".into()
            }]
        );
        assert_eq!(steward.look(&idle, &rooms, 1_020), [], "moved once");
        assert_eq!(steward.queue(), []);
    }

    #[test]
    fn an_idle_session_that_was_not_working_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rooms = [room("perso", true, 0.90, 2_000), room("pro", false, 0.1, 0)];
        let idle = [seen("s1", Some("perso"), JobState::Idle)];
        assert_eq!(steward(dir.path()).look(&idle, &rooms, 1_000), []);
    }

    #[test]
    fn without_room_anywhere_the_session_and_the_pilot_wait_for_the_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let steward = steward(dir.path());
        let rooms = [
            room("perso", true, 0.95, 7_200),
            room("pro", false, 0.88, 3_600),
        ];
        steward.look(&[seen("s1", Some("pro"), JobState::Working)], &rooms, 0);
        assert_eq!(
            steward.look(&[seen("s1", Some("pro"), JobState::Idle)], &rooms, 60),
            [Step::Hold {
                session: "s1".into(),
                reopens: 3_600
            }]
        );
        assert_eq!(steward.pick(&rooms, 0), Err(7_200));
        assert_eq!(steward.pick(&rooms, 0), Err(7_200), "queued once");
        assert_eq!(
            steward.queue(),
            [
                Waiting {
                    session: Some("s1".into()),
                    account: "anthropic/pro".into(),
                    reopens: 3_600
                },
                Waiting {
                    session: None,
                    account: "anthropic/perso".into(),
                    reopens: 7_200
                },
            ]
        );
        let full = [room("perso", true, 0.90, 7_200), room("pro", false, 0.2, 0)];
        assert_eq!(steward.pick(&full, 0), Ok(Some("pro".into())));
        let fresh = [room("perso", true, 0.2, 0)];
        assert_eq!(steward.pick(&fresh, 0), Ok(None));
    }

    #[test]
    fn at_the_reopening_the_queue_resumes_by_itself_even_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let full = [room("perso", true, 0.92, 3_600)];
        {
            let steward = steward(dir.path());
            steward.look(&[seen("s1", None, JobState::Working)], &full, 0);
            steward.look(&[seen("s1", None, JobState::Idle)], &full, 10);
            assert_eq!(steward.pick(&full, 10), Err(3_600));
        }
        // The daemon starts again: the queue is read back from its file.
        let steward = steward(dir.path());
        assert_eq!(steward.queue().len(), 2);
        let exited = [seen("s1", None, JobState::Exited)];
        assert_eq!(steward.look(&exited, &full, 3_599), [], "not yet");
        assert_eq!(
            steward.look(&exited, &full, 3_600),
            [Step::Resume {
                session: "s1".into()
            }]
        );
        assert_eq!(steward.look(&exited, &full, 3_700), [], "resumed once");
        let reopened = [room("perso", true, 0.0, 0)];
        assert_eq!(steward.pick(&reopened, 3_600), Ok(None));
        assert_eq!(steward.queue(), [], "the pilot goes on");
    }

    #[test]
    fn a_window_past_its_reset_has_room_again() {
        let dir = tempfile::tempdir().unwrap();
        let registry = dir.path().join("accounts.json");
        std::fs::write(
            &registry,
            r#"{"version":1,"default":{"anthropic":"perso"},"accounts":[{"provider":"anthropic","name":"perso","method":"oauth","source":"tmrw","path":"x","quota":{"updated_at":0,"status":"allowed","five_hour":{"utilization":0.9,"reset":3600}}}]}"#,
        )
        .unwrap();
        let before = rooms(&registry, 3_000);
        assert_eq!(before.len(), 1, "the registry reads");
        assert_eq!(before[0].reopens, Some(3_600));
        assert!(!before[0].has_room());
        assert!(rooms(&registry, 3_600)[0].has_room());
    }

    #[test]
    fn the_standing_says_what_is_left_and_when_the_queue_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let registry = dir.path().join("accounts.json");
        std::fs::write(
            &registry,
            r#"{"version":1,"default":{"anthropic":"perso"},"accounts":[{"provider":"anthropic","name":"perso","method":"oauth","source":"tmrw","path":"x","quota":{"updated_at":0,"status":"allowed","five_hour":{"utilization":0.88,"reset":3600},"seven_day":{"utilization":0.3,"reset":90000}}}]}"#,
        )
        .unwrap();
        let queue = dir.path().join(FILE);
        let open = standing(&registry, &queue, None, None, 0).unwrap();
        assert_eq!(
            (
                open.account.as_str(),
                open.five_hour_left,
                open.seven_day_left
            ),
            ("perso", 12, 70)
        );
        assert_eq!(open.resumes_at, None);
        let steward = Steward::open(queue.clone());
        let full = rooms(&registry, 0);
        assert_eq!(steward.pick(&full, 0), Err(3_600));
        let held = standing(&registry, &queue, Some("perso"), None, 0).unwrap();
        assert_eq!(held.resumes_at, Some(3_600));
    }

    #[test]
    fn the_account_of_a_session_is_its_last_account_option() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        assert_eq!(account_flag(&args(&["--model", "x"])), None);
        assert_eq!(
            account_flag(&args(&["--account", "a", "--account=b"])),
            Some("b".into())
        );
    }
}

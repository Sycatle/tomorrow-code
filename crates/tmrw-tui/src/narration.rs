//! The words of the story the conversation tells, in English and French: what the agent is
//! doing, what a turn did, what a group of reads looked at. The view places them; the numbers come
//! from the conversation and the core. The words of the footer and of the dialogs are in the
//! catalogue of `words`.

use std::time::Duration;

use tmrw_config::{Lang, Localized};
use tmrw_core::{Activity, QuotaWindow, Refusal, TurnRecap, WindowPace};

use crate::conversation::Doing;

const RUNNING: Localized = Localized::new("Lance {}", "Running {}");
const READING: Localized = Localized::new("Lit {}", "Reading {}");
const SEARCHING: Localized = Localized::new("Cherche {}", "Searching {}");
const EDITING: Localized = Localized::new("Modifie {}", "Editing {}");
const FETCHING: Localized = Localized::new("Récupère {}", "Fetching {}");
const DELEGATING: Localized = Localized::new("Délègue : {}", "Delegating: {}");
const USING: Localized = Localized::new("Utilise {}", "Using {}");
const COMPACTING: Localized = Localized::new("Compacte la conversation", "Compacting conversation");
const THINKING: Localized = Localized::new("Réfléchit", "Thinking");
const WRITING: Localized = Localized::new("Écrit", "Writing");
const WAITING: Localized = Localized::new("Attend le modèle", "Waiting for the model");
const ASKING: Localized = Localized::new("Attend ta réponse", "Waits for your answer");
const FILES: Localized = Localized::new("{} fichiers", "{} files");
const FILE: Localized = Localized::new("1 fichier", "1 file");
const SEARCHES: Localized = Localized::new("{} recherches", "{} searches");
const SEARCH: Localized = Localized::new("1 recherche", "1 search");
const EXPLORED: Localized = Localized::new("Exploré", "Explored");
const TESTS_OK: Localized = Localized::new("{} tests ok", "{} tests ok");
const PASSED: Localized = Localized::new("{} réussis", "{} passed");
const FAILED: Localized = Localized::new("{} en échec", "{} failed");
const CHANGED_LINES: Localized = Localized::new("{} lignes modifiées", "{} changed lines");
const PLAN: Localized = Localized::new("Plan", "Plan");
const AT_WORK: Localized = Localized::new("au travail", "working");
const WAITS: Localized = Localized::new("t'attend", "waits for you");
const AGENTS: Localized = Localized::new("{} agents", "{} agents");
const AGENT: Localized = Localized::new("1 agent", "1 agent");
const QUEUED: Localized = Localized::new("en file : {}", "queued: {}");
const QUEUED_AFTER: Localized = Localized::new("après le tour : {}", "after the turn: {}");
const CHANGED_FILES: Localized = Localized::new("{} modifiés", "{} changed");
const BLOCKED: Localized = Localized::new("Bloqué", "Blocked");
const ALLOWED: Localized = Localized::new("Autorisé", "Allowed");
const BY_RULE: Localized = Localized::new(" par la règle ", " by rule ");
const BY_HOOK: Localized = Localized::new(" par un hook", " by hook");
const BY_JUDGE: Localized = Localized::new(" par le juge", " by judge");
const BY_SANDBOX: Localized = Localized::new(" par le sandbox", " by the sandbox");
const BY_MODE: Localized = Localized::new(" par le mode de permission", " by the permission mode");
const BY_PROMPT_TOOL: Localized =
    Localized::new(" par l'outil de permission", " by the permission tool");
const BY_POLICY: Localized = Localized::new(" par la politique", " by the policy");
const UNANSWERED: Localized = Localized::new(" : personne pour répondre", ": nobody could answer");
const TURNS: Localized = Localized::new("{} tours", "{} turns");
const TURN: Localized = Localized::new("1 tour", "1 turn");
const FILES_CHANGED: Localized = Localized::new("{} fichiers modifiés", "{} files changed");
const FILE_CHANGED: Localized = Localized::new("1 fichier modifié", "1 file changed");
const OPEN: Localized = Localized::new("ouvert : {}", "open: {}");
const PLAN_STEPS: Localized = Localized::new("{} étapes du plan", "{} plan steps");
const PLAN_STEP: Localized = Localized::new("1 étape du plan", "1 plan step");
const STILL_RUNNING: Localized = Localized::new("{} tourne encore", "{} still running");
const RESUME_WITH: Localized = Localized::new(
    "Reprendre avec : tmrw --resume {}",
    "Resume with: tmrw --resume {}",
);
const ATTACH_WITH: Localized = Localized::new(
    "Le travail continue en fond : tmrw attach {}",
    "The work goes on in the background: tmrw attach {}",
);
const EDITOR_FAILED: Localized = Localized::new(
    "L'éditeur n'a pas fini normalement : {}",
    "The editor did not end well: {}",
);
const JUST_NOW: Localized = Localized::new("à l'instant", "just now");
const MINUTES_AGO: Localized = Localized::new("il y a {} min", "{} min ago");
const HOURS_AGO: Localized = Localized::new("il y a {} h", "{} h ago");
const DAYS_AGO: Localized = Localized::new("il y a {} j", "{} d ago");
const QUEUED_COUNT: Localized = Localized::new("{} en file", "{} queued");
const PACE: Localized = Localized::new("→ limite {}", "→ limit {}");
const PACE_DETAIL: Localized = Localized::new(
    "à ce rythme : limite à {}, {} avant la remise à zéro",
    "at this pace: limit at {}, {} before the reset",
);
const MAIN: Localized = Localized::new("principal", "main");
const MISSION: Localized = Localized::new("Mission", "Mission");
const MISSION_GROUPS: [Localized; 4] = [
    Localized::new("En cours", "Running"),
    Localized::new("Prêtes", "Ready"),
    Localized::new("Attendent", "Waiting"),
    Localized::new("Livrées", "Delivered"),
];
const TEAM: Localized = Localized::new("Équipe", "Team");
const DETAILS_CLOSE: Localized = Localized::new("ctrl+t ferme", "ctrl+t closes");
const NO_PLAN: Localized = Localized::new("Pas de plan pour l'instant.", "No plan yet.");
const EXPECTED: Localized = Localized::new("attendu {}", "expected {}");
const RESETS: Localized = Localized::new("remise à zéro {}", "resets {}");
const NO_QUOTA: Localized = Localized::new(
    "Aucun quota rapporté pour l'instant : il vient avec la réponse d'un abonnement.",
    "No quota reported yet: it comes with an answer of a subscription.",
);
const RATE_LIMIT_OPTIONS: Localized = Localized::new(
    "Quand la limite est atteinte :\n  1. attendre la remise à zéro (CLAUDE_CODE_RETRY_WATCHDOG=1 relance seul)\n  2. changer de compte : tmrw auth login\n  3. changer de modèle : /model",
    "When the limit is reached:\n  1. wait for the reset (CLAUDE_CODE_RETRY_WATCHDOG=1 resumes by itself)\n  2. switch account: tmrw auth login\n  3. switch model: /model",
);
/// The cells of the bar of a window of quota.
const BAR: usize = 12;
const MORE_FAILURES: Localized = Localized::new("… {} autres", "… {} more");

fn fill(template: Localized, lang: Lang, value: impl std::fmt::Display) -> String {
    template.fill(lang, &[&value])
}

/// What the agent is doing, in a few words: the description the model gave its command, or what
/// the call or the model does.
pub fn doing(lang: Lang, doing: Doing<'_>, asking: bool) -> String {
    if asking {
        return ASKING.get(lang).to_owned();
    }
    match doing {
        Doing::Tool(activity) => match activity {
            Activity::Running {
                intent: Some(intent),
                ..
            } => intent.clone(),
            Activity::Running { command, .. } => fill(RUNNING, lang, command),
            Activity::Reading { path } => fill(READING, lang, file_name(path)),
            Activity::Searching { pattern } => fill(SEARCHING, lang, pattern),
            Activity::Editing { path } => fill(EDITING, lang, file_name(path)),
            Activity::Fetching { url } => fill(FETCHING, lang, url),
            Activity::Delegating { task, .. } => fill(DELEGATING, lang, task),
            Activity::Using { tool } => fill(USING, lang, tool),
        },
        Doing::Thinking => THINKING.get(lang).to_owned(),
        Doing::Writing => WRITING.get(lang).to_owned(),
        Doing::Waiting => WAITING.get(lang).to_owned(),
        Doing::Compacting => COMPACTING.get(lang).to_owned(),
    }
}

/// `Explored`, then how many files and searches: `9 files, 2 searches`.
pub fn explored(lang: Lang, files: usize, searches: usize) -> (&'static str, String) {
    let files = match files {
        0 => None,
        1 => Some(FILE.get(lang).to_owned()),
        count => Some(fill(FILES, lang, count)),
    };
    let searches = match searches {
        0 => None,
        1 => Some(SEARCH.get(lang).to_owned()),
        count => Some(fill(SEARCHES, lang, count)),
    };
    let counts = files.into_iter().chain(searches).collect::<Vec<_>>();
    (EXPLORED.get(lang), counts.join(", "))
}

/// The parts of the recap of a turn, in order: files changed, tests, time, cost.
pub fn recap(
    lang: Lang,
    recap: &TurnRecap,
    elapsed: Option<Duration>,
    cost: Option<f64>,
) -> Vec<String> {
    let mut parts = Vec::new();
    match recap.file_count() {
        0 => {}
        1 => parts.push(FILE.get(lang).to_owned()),
        count => parts.push(fill(FILES, lang, count)),
    }
    if let Some((passed, failed)) = recap.tests() {
        parts.push(match failed {
            0 => fill(TESTS_OK, lang, passed),
            failed => fill(FAILED, lang, failed),
        });
    }
    if let Some(elapsed) = elapsed.filter(|elapsed| elapsed.as_secs() > 0) {
        parts.push(short(elapsed));
    }
    if let Some(cost) = cost.filter(|cost| *cost > 0.0) {
        parts.push(money(cost));
    }
    parts
}

/// `46 passed` and `2 failed`, the failed part only when some failed.
pub fn tests(lang: Lang, passed: u32, failed: u32) -> (String, Option<String>) {
    (
        fill(PASSED, lang, passed),
        (failed > 0).then(|| fill(FAILED, lang, failed)),
    )
}

pub fn changed_lines(lang: Lang, count: usize) -> String {
    fill(CHANGED_LINES, lang, count)
}

pub fn more_failures(lang: Lang, count: usize) -> String {
    fill(MORE_FAILURES, lang, count)
}

/// `queued: also check the CLI`, or `after the turn: …` for one held for the end of the turn.
pub fn queued(lang: Lang, text: &str, after_turn: bool) -> String {
    match after_turn {
        true => fill(QUEUED_AFTER, lang, text),
        false => fill(QUEUED, lang, text),
    }
}

/// `3 changed`: the files changed in the working copy.
pub fn changed_files(lang: Lang, count: u32) -> String {
    fill(CHANGED_FILES, lang, count)
}

/// The user's editor could not start, or ended with an error.
pub fn editor_failed(lang: Lang, error: &str) -> String {
    fill(EDITOR_FAILED, lang, error)
}

/// What refused a call, on the line under it: `Blocked` and who blocked (`by rule `, `by hook`,
/// `by the sandbox`…); `None` when the person said no, which the call's own text tells.
pub fn blocked(lang: Lang, refusal: &Refusal) -> Option<(&'static str, &'static str)> {
    let by = match refusal {
        Refusal::Person => return None,
        Refusal::Rule { .. } => BY_RULE,
        Refusal::Hook => BY_HOOK,
        Refusal::Sandbox => BY_SANDBOX,
        Refusal::Mode => BY_MODE,
        Refusal::PromptTool => BY_PROMPT_TOOL,
        Refusal::Unanswered => UNANSWERED,
        Refusal::Policy => BY_POLICY,
        Refusal::Judge { .. } => BY_JUDGE,
    };
    Some((BLOCKED.get(lang), by.get(lang)))
}

/// Who let a call run without asking, on the line under it in Ctrl+O: `Allowed` `by judge`.
pub fn allowed_by_judge(lang: Lang) -> (&'static str, &'static str) {
    (ALLOWED.get(lang), BY_JUDGE.get(lang))
}

/// What a session took, after its title: `3 turns`, `42m`, `$2.10`.
pub fn session_took(lang: Lang, turns: usize, elapsed: Duration, cost: Option<f64>) -> Vec<String> {
    let mut parts = vec![match turns {
        1 => TURN.get(lang).to_owned(),
        turns => fill(TURNS, lang, turns),
    }];
    if elapsed.as_secs() > 0 {
        parts.push(short(elapsed));
    }
    if let Some(cost) = cost.filter(|cost| *cost > 0.0) {
        parts.push(money(cost));
    }
    parts
}

/// What a session changed and proved: `2 files changed`, `50 tests ok` or `2 failed`.
pub fn session_work(lang: Lang, files: usize, tests: Option<(u32, u32)>) -> Vec<String> {
    let mut parts = Vec::new();
    match files {
        0 => {}
        1 => parts.push(FILE_CHANGED.get(lang).to_owned()),
        files => parts.push(fill(FILES_CHANGED, lang, files)),
    }
    if let Some((passed, failed)) = tests {
        parts.push(match failed {
            0 => fill(TESTS_OK, lang, passed),
            failed => fill(FAILED, lang, failed),
        });
    }
    parts
}

/// What a session leaves open: `open: 1 plan step · explore still running`; `None` for nothing.
pub fn session_open(lang: Lang, steps: usize, agents: &[&str]) -> Option<String> {
    let mut parts = Vec::new();
    match steps {
        0 => {}
        1 => parts.push(PLAN_STEP.get(lang).to_owned()),
        steps => parts.push(fill(PLAN_STEPS, lang, steps)),
    }
    parts.extend(agents.iter().map(|agent| fill(STILL_RUNNING, lang, agent)));
    (!parts.is_empty()).then(|| fill(OPEN, lang, parts.join(" · ")))
}

/// The command that takes the session up again.
pub fn attach_with(lang: Lang, session: &str) -> String {
    fill(ATTACH_WITH, lang, short_id(session))
}

pub fn resume_with(lang: Lang, session: &str) -> String {
    fill(RESUME_WITH, lang, session)
}

/// How long ago `then_ms` was, for a list: `just now`, `5 min ago`, `3 h ago`, `2 d ago`.
pub fn age(lang: Lang, now_ms: i64, then_ms: i64) -> String {
    let seconds = (now_ms - then_ms).max(0) / 1_000;
    match seconds {
        0..=59 => JUST_NOW.get(lang).to_owned(),
        60..=3_599 => fill(MINUTES_AGO, lang, seconds / 60),
        3_600..=86_399 => fill(HOURS_AGO, lang, seconds / 3_600),
        _ => fill(DAYS_AGO, lang, seconds / 86_400),
    }
}

/// Now, in milliseconds since the epoch.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// `2 queued`.
pub fn queued_count(lang: Lang, count: usize) -> String {
    fill(QUEUED_COUNT, lang, count)
}

/// One window of quota, its bar marked where the use would be at an even pace:
/// `5h ▓▓▓▓▓▓▓│░░░░ 62% · expected 45% · resets 17:30`, and the hour of the limit when the pace
/// reaches it before the reset.
pub fn window(lang: Lang, pace: &WindowPace) -> String {
    let used = usize::from(pace.used().percent()) * BAR / 100;
    let expected = (usize::from(pace.expected().percent()) * BAR / 100).min(BAR - 1);
    let bar: String = (0..BAR)
        .map(|cell| match cell {
            _ if cell == expected => '│',
            _ if cell < used => '▓',
            _ => '░',
        })
        .collect();
    let reset = match pace.window() {
        QuotaWindow::FiveHour => clock(pace.reset()),
        QuotaWindow::SevenDay => day_clock(pace.reset()),
    };
    let mut line = format!(
        "{} {bar} {}% · {} · {}",
        pace.window().label(),
        pace.used().percent(),
        fill(EXPECTED, lang, format!("{}%", pace.expected().percent())),
        fill(RESETS, lang, reset),
    );
    if let Some(limit_at) = pace.limit_before_reset() {
        line.push_str("\n   ");
        let before = Duration::from_secs(pace.reset().saturating_sub(limit_at));
        line.push_str(
            &PACE_DETAIL
                .get(lang)
                .replacen("{}", &clock(limit_at), 1)
                .replacen("{}", &short(before), 1),
        );
    }
    line
}

/// The title of the mission in the detailed plan.
pub fn mission(lang: Lang) -> &'static str {
    MISSION.get(lang)
}

/// The groups of the mission: running, ready, waiting, delivered.
pub fn mission_group(lang: Lang, group: usize) -> &'static str {
    MISSION_GROUPS[group].get(lang)
}

/// The title of the detailed plan.
pub fn team(lang: Lang) -> &'static str {
    TEAM.get(lang)
}

/// The agent of the session, beside the step it carries.
pub fn main_agent(lang: Lang) -> &'static str {
    MAIN.get(lang)
}

/// How the detailed plan closes.
pub fn details_close(lang: Lang) -> &'static str {
    DETAILS_CLOSE.get(lang)
}

/// The detailed plan before any `TodoWrite`.
pub fn no_plan(lang: Lang) -> &'static str {
    NO_PLAN.get(lang)
}

/// `/usage` before any answer told the quota.
pub fn no_quota(lang: Lang) -> &'static str {
    NO_QUOTA.get(lang)
}

/// What `/rate-limit-options` offers once a window is spent.
pub fn rate_limit_options(lang: Lang) -> &'static str {
    RATE_LIMIT_OPTIONS.get(lang)
}

/// `→ limit 16:40`: the hour the pace reaches the limit, before the reset.
pub fn pace(lang: Lang, limit_at: u64) -> String {
    PACE.get(lang).replacen("{}", &clock(limit_at), 1)
}

pub fn plan(lang: Lang) -> &'static str {
    PLAN.get(lang)
}

pub fn at_work(lang: Lang) -> &'static str {
    AT_WORK.get(lang)
}

pub fn waits(lang: Lang) -> &'static str {
    WAITS.get(lang)
}

/// `3 agents`.
pub fn agents(lang: Lang, count: usize) -> String {
    match count {
        1 => AGENT.get(lang).to_owned(),
        count => fill(AGENTS, lang, count),
    }
}

/// A time of a turn: `6m`, `45s`, `1h 12m`.
pub fn short(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

/// A time that runs: `12s`, `1m 12s`, `1h 3m`.
pub fn precise(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

/// `$1.10`; under a cent, `<$0.01`.
pub fn money(cost: f64) -> String {
    match cost < 0.01 {
        true => "<$0.01".to_owned(),
        false => format!("${cost:.2}"),
    }
}

/// `Mon 09:00`, in the zone of the system.
pub fn day_clock(at: u64) -> String {
    local(at, "%a %H:%M")
}

/// `14:02`, in the zone of the system.
pub fn clock(at: u64) -> String {
    local(at, "%H:%M")
}

/// `at` (Unix seconds) in the zone of the system, written with `format`.
fn local(at: u64, format: &str) -> String {
    let Ok(timestamp) = jiff::Timestamp::from_second(i64::try_from(at).unwrap_or(i64::MAX)) else {
        return String::new();
    };
    timestamp
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime(format)
        .to_string()
}

/// The last part of a path.
pub fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

/// How many files: `1 file`, `3 files`.
pub fn files(lang: Lang, count: usize) -> String {
    match count {
        1 => FILE.get(lang).to_owned(),
        count => fill(FILES, lang, count),
    }
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_short_or_precise() {
        assert_eq!(short(Duration::from_secs(372)), "6m");
        assert_eq!(precise(Duration::from_secs(72)), "1m 12s");
        assert_eq!(short(Duration::from_secs(45)), "45s");
        assert_eq!(precise(Duration::from_secs(3_780)), "1h 3m");
        assert_eq!(money(1.1), "$1.10");
        assert_eq!(money(0.004), "<$0.01");
        assert_eq!(clock(0).len(), 5);
    }

    #[test]
    fn the_words_follow_the_language() {
        assert_eq!(
            explored(Lang::En, 9, 2),
            ("Explored", "9 files, 2 searches".to_owned())
        );
        assert_eq!(
            explored(Lang::Fr, 1, 0),
            ("Exploré", "1 fichier".to_owned())
        );
        let read = Activity::Reading {
            path: "crates/a/src/date.rs".into(),
        };
        assert_eq!(
            doing(Lang::En, Doing::Tool(&read), false),
            "Reading date.rs"
        );
        assert_eq!(doing(Lang::Fr, Doing::Waiting, true), "Attend ta réponse");
        let intent = Activity::Running {
            command: "cargo test".into(),
            intent: Some("Run the tests of tmrw-config".into()),
        };
        assert_eq!(
            doing(Lang::En, Doing::Tool(&intent), false),
            "Run the tests of tmrw-config"
        );
    }
}

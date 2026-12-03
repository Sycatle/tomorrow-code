//! The words of the story the conversation tells, in English and French: what the agent is
//! doing, what a turn did, what a group of reads looked at. The view places them; the numbers come
//! from the conversation and the core.

use std::time::Duration;

use tmrw_config::{Lang, Localized};
use tmrw_core::{Activity, Interruption, QuotaWindow, Refusal, TurnRecap, WindowPace};

use crate::conversation::Doing;

const RUNNING: Localized = Localized::new("Lance {}", "Running {}");
const READING: Localized = Localized::new("Lit {}", "Reading {}");
const SEARCHING: Localized = Localized::new("Cherche {}", "Searching {}");
const EDITING: Localized = Localized::new("Modifie {}", "Editing {}");
const FETCHING: Localized = Localized::new("Récupère {}", "Fetching {}");
const DELEGATING: Localized = Localized::new("Délègue : {}", "Delegating: {}");
const USING: Localized = Localized::new("Utilise {}", "Using {}");
const THINKING: Localized = Localized::new("Réfléchit", "Thinking");
const WRITING: Localized = Localized::new("Écrit", "Writing");
const WAITING: Localized = Localized::new("Attend le modèle", "Waiting for the model");
const ASKING: Localized = Localized::new("Attend ta réponse", "Waits for your answer");
const INTERRUPT: Localized = Localized::new("échap pour interrompre", "esc to interrupt");
const FILES: Localized = Localized::new("{} fichiers", "{} files");
const FILE: Localized = Localized::new("1 fichier", "1 file");
const SEARCHES: Localized = Localized::new("{} recherches", "{} searches");
const SEARCH: Localized = Localized::new("1 recherche", "1 search");
const EXPLORED: Localized = Localized::new("Exploré", "Explored");
const TESTS_OK: Localized = Localized::new("{} tests ok", "{} tests ok");
const PASSED: Localized = Localized::new("{} réussis", "{} passed");
const FAILED: Localized = Localized::new("{} en échec", "{} failed");
const INTERRUPTED: Localized = Localized::new("interrompu", "interrupted");
const INTERRUPTED_HEAD: Localized = Localized::new("Interrompu", "Interrupted");
const EDITS_KEPT: Localized = Localized::new("{} éditions gardées", "{} edits kept");
const EDIT_KEPT: Localized = Localized::new("1 édition gardée", "1 edit kept");
const RESULTS_KEPT: Localized = Localized::new("{} résultats gardés", "{} results kept");
const RESULT_KEPT: Localized = Localized::new("1 résultat gardé", "1 result kept");
const CUT: Localized = Localized::new("{} coupé", "{} stopped");
const TASKS_RUNNING: Localized = Localized::new(
    "{} tâches de fond encore actives",
    "{} background tasks still running",
);
const ONE_STILL_RUNNING: Localized = Localized::new(
    "1 tâche de fond encore active",
    "1 background task still running",
);
const REWRITE_KEY: Localized =
    Localized::new("e retoucher dans l'éditeur", "e edit in your editor");
const RESUME_TURN: Localized = Localized::new("r reprendre", "r resume");
const UNDO_TURN: Localized = Localized::new("u annuler ce tour", "u undo this turn");
const STOP_TASKS: Localized = Localized::new(
    "s arrêter aussi les tâches de fond",
    "s stop the background tasks too",
);
const NEW_INSTRUCTION: Localized =
    Localized::new("ou tape une nouvelle consigne", "or type a new instruction");
const RESUMED: Localized = Localized::new("Reprends où tu en étais", "Go on where you were");
const STOPPED_TASKS: Localized = Localized::new(
    "{} tâches de fond arrêtées.",
    "{} background tasks stopped.",
);
const STOPPED_TASK: Localized =
    Localized::new("1 tâche de fond arrêtée.", "1 background task stopped.");
const NO_TASK: Localized = Localized::new(
    "Aucune tâche de fond ne tournait.",
    "No background task was running.",
);
const CHANGED_LINES: Localized = Localized::new("{} lignes modifiées", "{} changed lines");
const PLAN: Localized = Localized::new("Plan", "Plan");
const TURN_REVIEW: Localized = Localized::new("Revue du dernier tour", "Review of the last turn");
const EARLIER_REVIEW: Localized =
    Localized::new("Revue d'un tour passé", "Review of an earlier turn");
const TURN_REVIEW_KEYS: Localized = Localized::new(
    "j k bloc · tab fichier · u annuler · U annuler le fichier · c commenter · échap",
    "j k hunk · tab file · u undo · U undo file · c comment · esc",
);
const KEPT: Localized = Localized::new("gardé", "kept");
const UNDONE: Localized = Localized::new("annulé", "undone");
const UNDONE_COUNT: Localized = Localized::new("{} annulés", "{} undone");
const NO_REVIEW: Localized = Localized::new(
    "Aucun tour n'a changé de fichier : rien à revoir.",
    "No turn changed files: nothing to review.",
);
const TURN_UNCHANGED: Localized = Localized::new(
    "Ce tour n'a changé aucun fichier : rien à revoir.",
    "This turn changed no files: nothing to review.",
);
const AT_WORK: Localized = Localized::new("au travail", "working");
const WAITS: Localized = Localized::new("t'attend", "waits for you");
const AGENTS: Localized = Localized::new("{} agents", "{} agents");
const AGENT: Localized = Localized::new("1 agent", "1 agent");
const QUEUED: Localized = Localized::new("en file : {}", "queued: {}");
const QUEUED_AFTER: Localized = Localized::new("après le tour : {}", "after the turn: {}");
const QUEUE_KEY: Localized = Localized::new(
    "ctrl+q en file après le tour",
    "ctrl+q queue after the turn",
);
const PREPARING: Localized = Localized::new(
    "Un message se prépare : attends-le",
    "A message is being prepared: wait for it",
);
const SESSION_WAITS: Localized = Localized::new("{} t'attend", "{} waits");
const SESSIONS_WAIT: Localized = Localized::new("{} sessions t'attendent", "{} sessions wait");
const CHANGED_FILES: Localized = Localized::new("{} modifiés", "{} changed");
const RESUME: Localized = Localized::new("Reprendre", "Resume");
const RESUME_KEYS: Localized = Localized::new(
    "entrée reprend · ↑↓ choisit · /resume toutes",
    "enter resume · ↑↓ choose · /resume all",
);
const TRANSCRIPT_KEYS: Localized = Localized::new(
    "↑↓ j/k élément · [ ] tours · n/N échecs · entrée replie · e édite · y copie · r relance · d revue · ctrl+o ferme",
    "↑↓ j/k item · [ ] turns · n/N failures · enter folds · e edits · y copies · r reruns · d reviews · ctrl+o closes",
);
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
const EDITOR_FAILED: Localized = Localized::new(
    "L'éditeur n'a pas fini normalement : {}",
    "The editor did not end well: {}",
);
const JUST_NOW: Localized = Localized::new("à l'instant", "just now");
const MINUTES_AGO: Localized = Localized::new("il y a {} min", "{} min ago");
const HOURS_AGO: Localized = Localized::new("il y a {} h", "{} h ago");
const DAYS_AGO: Localized = Localized::new("il y a {} j", "{} d ago");
const QUEUED_COUNT: Localized = Localized::new("{} en file", "{} queued");
const PACE: Localized = Localized::new(
    "à ce rythme : limite à {}, {} avant la remise à zéro",
    "at this pace: limit at {}, {} before the reset",
);
const MAIN: Localized = Localized::new("principal", "main");
const TEAM: Localized = Localized::new("Équipe", "Team");
const DETAILS_CLOSE: Localized = Localized::new("ctrl+t ferme", "ctrl+t closes");
const NO_PLAN: Localized = Localized::new("Pas de plan pour l'instant.", "No plan yet.");
const EXPECTED: Localized = Localized::new("attendu {}", "expected {}");
const RESETS: Localized = Localized::new("remise à zéro {}", "resets {}");
const NO_QUOTA: Localized = Localized::new(
    "Aucun quota rapporté pour l'instant : il vient avec la réponse d'un abonnement.",
    "No quota reported yet: it comes with an answer of a subscription.",
);
/// The cells of the bar of a window of quota.
const BAR: usize = 12;
const ASKS_ONE: Localized = Localized::new("{} pose 1 question", "{} asks 1 question");
const ASKS: Localized = Localized::new("{} pose {} questions", "{} asks {} questions");
const OPEN_QUESTIONS: Localized = Localized::new(
    "entrée sur une saisie vide pour répondre",
    "enter on an empty input to answer",
);
const ASKED_BY: Localized = Localized::new("Demandé par", "Asked by");
const SUBAGENT: Localized = Localized::new("(sous-agent)", "(subagent)");
const THE_SESSION: Localized = Localized::new("la session", "the session");
const WHILE: Localized = Localized::new("pendant : {}", "while {}");
const CONTEXT_KEY: Localized = Localized::new("ctrl+o contexte", "ctrl+o context");
const RECOMMENDED: Localized = Localized::new("recommandé", "recommended");
const TYPE_SOMETHING: Localized = Localized::new("Écris ta réponse.", "Type something.");
const NEXT: Localized = Localized::new("Suivant", "Next");
const SUBMIT: Localized = Localized::new("Envoyer", "Submit");
const FORM_SELECT: Localized = Localized::new("Entrée pour choisir", "Enter to select");
const FORM_NAVIGATE: Localized = Localized::new("←/→ pour naviguer", "←/→ to navigate");
const FORM_NOTE: Localized = Localized::new("tab ajoute une note", "tab to add a note");
const FORM_NOTE_DONE: Localized = Localized::new("tab ferme la note", "tab to close the note");
const FORM_ACCEPT_ONE: Localized = Localized::new(
    "a accepte la recommandation",
    "a to accept the recommendation",
);
const FORM_ACCEPT: Localized = Localized::new(
    "a accepte les {} recommandations",
    "a to accept the {} recommendations",
);
const FORM_CANCEL: Localized = Localized::new("Échap pour annuler", "Esc to cancel");
const REVIEW: Localized = Localized::new("Relis tes réponses", "Review your answers");
const NOT_ALL: Localized = Localized::new(
    "Certaines questions restent sans réponse.",
    "You have not answered all questions.",
);
const NOT_ANSWERED: Localized = Localized::new("sans réponse", "not answered");
const READY: Localized = Localized::new(
    "Prêt à envoyer tes réponses ?",
    "Ready to submit your answers?",
);
const SUBMIT_ANSWERS: Localized = Localized::new("Envoyer les réponses", "Submit answers");
const CANCEL: Localized = Localized::new("Annuler", "Cancel");
const MORE_FAILURES: Localized = Localized::new("… {} autres", "… {} more");

fn fill(template: Localized, lang: Lang, value: impl std::fmt::Display) -> String {
    template.get(lang).replacen("{}", &value.to_string(), 1)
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
    }
}

pub fn interrupt(lang: Lang) -> &'static str {
    INTERRUPT.get(lang)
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

pub fn interrupted(lang: Lang) -> &'static str {
    INTERRUPTED.get(lang)
}

/// What a turn cut short left behind, after `Interrupted`: `1 edit kept · cargo test stopped · 2
/// background tasks still running`.
pub fn interruption(lang: Lang, interruption: &Interruption, cut: &[String]) -> Vec<String> {
    let mut parts = vec![INTERRUPTED_HEAD.get(lang).to_owned()];
    match interruption.edits().len() {
        0 => {}
        1 => parts.push(EDIT_KEPT.get(lang).to_owned()),
        count => parts.push(fill(EDITS_KEPT, lang, count)),
    }
    match interruption.results() {
        0 => {}
        1 => parts.push(RESULT_KEPT.get(lang).to_owned()),
        count => parts.push(fill(RESULTS_KEPT, lang, count)),
    }
    parts.extend(cut.iter().map(|call| fill(CUT, lang, call)));
    match interruption.background() {
        0 => {}
        1 => parts.push(ONE_STILL_RUNNING.get(lang).to_owned()),
        count => parts.push(fill(TASKS_RUNNING, lang, count)),
    }
    parts
}

/// The keys after an interruption: `r resume · u undo this turn · s stop the background tasks too
/// · or type a new instruction`, each only when it can do something.
pub fn interruption_keys(lang: Lang, undo: bool, stop: bool) -> String {
    let mut keys = vec![RESUME_TURN.get(lang)];
    if undo {
        keys.push(UNDO_TURN.get(lang));
    }
    if stop {
        keys.push(STOP_TASKS.get(lang));
    }
    keys.push(NEW_INSTRUCTION.get(lang));
    keys.join(" · ")
}

/// The key that opens the edit a question asks about in the user's editor.
pub fn rewrite_key(lang: Lang) -> &'static str {
    REWRITE_KEY.get(lang)
}

/// The prompt a resumed turn shows in place of the one the core sends.
pub fn resumed(lang: Lang) -> &'static str {
    RESUMED.get(lang)
}

/// How many background tasks a stop ended.
pub fn stopped_tasks(lang: Lang, count: usize) -> String {
    match count {
        0 => NO_TASK.get(lang).to_owned(),
        1 => STOPPED_TASK.get(lang).to_owned(),
        count => fill(STOPPED_TASKS, lang, count),
    }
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

/// The key that holds the input for the end of the turn, while the agent works.
pub fn queue_key(lang: Lang) -> &'static str {
    QUEUE_KEY.get(lang)
}

/// A command or a prompt with mentions is still prepared: another one waits for it.
pub fn preparing(lang: Lang) -> &'static str {
    PREPARING.get(lang)
}

/// `fix the date parser waits`: another session waits for the user.
pub fn session_waits(lang: Lang, title: &str) -> String {
    fill(SESSION_WAITS, lang, title)
}

/// `2 sessions wait`.
pub fn sessions_wait(lang: Lang, count: usize) -> String {
    fill(SESSIONS_WAIT, lang, count)
}

/// `3 changed`: the files changed in the working copy.
pub fn changed_files(lang: Lang, count: u32) -> String {
    fill(CHANGED_FILES, lang, count)
}

/// The title of the last sessions under the welcome.
pub fn resume(lang: Lang) -> &'static str {
    RESUME.get(lang)
}

/// The keys of the last sessions under the welcome.
pub fn resume_keys(lang: Lang) -> &'static str {
    RESUME_KEYS.get(lang)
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
pub fn resume_with(lang: Lang, session: &str) -> String {
    fill(RESUME_WITH, lang, session)
}

/// The keys of Ctrl+O, while it is open.
pub fn transcript_keys(lang: Lang) -> &'static str {
    TRANSCRIPT_KEYS.get(lang)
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
        line.push_str(&self::pace(lang, limit_at, pace.reset()));
    }
    line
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

/// `at this pace: limit at 16:40, 50m before the reset`.
pub fn pace(lang: Lang, limit_at: u64, reset: u64) -> String {
    let before = Duration::from_secs(reset.saturating_sub(limit_at));
    PACE.get(lang)
        .replacen("{}", &clock(limit_at), 1)
        .replacen("{}", &short(before), 1)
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

/// `tests asks 2 questions`.
pub fn asks(lang: Lang, agent: &str, count: usize) -> String {
    match count {
        1 => fill(ASKS_ONE, lang, agent),
        count => fill(ASKS, lang, agent).replacen("{}", &count.to_string(), 1),
    }
}

pub fn open_questions(lang: Lang) -> &'static str {
    OPEN_QUESTIONS.get(lang)
}

/// `Asked by tests (subagent) · while adding the zone cases · ctrl+o context`, without the
/// agent: the view puts it in its colour.
pub fn asked_by(lang: Lang) -> &'static str {
    ASKED_BY.get(lang)
}

pub fn subagent(lang: Lang) -> &'static str {
    SUBAGENT.get(lang)
}

pub fn the_session(lang: Lang) -> &'static str {
    THE_SESSION.get(lang)
}

pub fn while_doing(lang: Lang, task: &str) -> String {
    fill(WHILE, lang, task)
}

pub fn context_key(lang: Lang) -> &'static str {
    CONTEXT_KEY.get(lang)
}

pub fn recommended(lang: Lang) -> &'static str {
    RECOMMENDED.get(lang)
}

pub fn type_something(lang: Lang) -> &'static str {
    TYPE_SOMETHING.get(lang)
}

/// The last choice of a question where several options may be checked: on to the next tab, or
/// the send of a lone question.
pub fn next(lang: Lang, last: bool) -> &'static str {
    match last {
        true => SUBMIT.get(lang),
        false => NEXT.get(lang),
    }
}

pub fn submit(lang: Lang) -> &'static str {
    SUBMIT.get(lang)
}

/// The keys of the form: Claude Code's, then tmrw's.
pub fn form_keys(lang: Lang, tabs: bool, noting: bool, recommendations: usize) -> String {
    let mut keys = vec![FORM_SELECT.get(lang).to_owned()];
    if tabs {
        keys.push(FORM_NAVIGATE.get(lang).to_owned());
    }
    keys.push(
        match noting {
            true => FORM_NOTE_DONE,
            false => FORM_NOTE,
        }
        .get(lang)
        .to_owned(),
    );
    match recommendations {
        0 => {}
        1 => keys.push(FORM_ACCEPT_ONE.get(lang).to_owned()),
        count => keys.push(fill(FORM_ACCEPT, lang, count)),
    }
    keys.push(FORM_CANCEL.get(lang).to_owned());
    keys.join(" · ")
}

/// The keys of the review.
pub fn review_keys(lang: Lang) -> String {
    [FORM_SELECT, FORM_NAVIGATE, FORM_CANCEL]
        .map(|key| key.get(lang))
        .join(" · ")
}

pub fn review(lang: Lang) -> &'static str {
    REVIEW.get(lang)
}

pub fn not_all(lang: Lang) -> &'static str {
    NOT_ALL.get(lang)
}

pub fn not_answered(lang: Lang) -> &'static str {
    NOT_ANSWERED.get(lang)
}

pub fn ready(lang: Lang) -> &'static str {
    READY.get(lang)
}

pub fn submit_answers(lang: Lang) -> &'static str {
    SUBMIT_ANSWERS.get(lang)
}

pub fn cancel(lang: Lang) -> &'static str {
    CANCEL.get(lang)
}

/// The title of the review of a turn: the last one that changed files, or an `earlier` one.
pub fn review_title(lang: Lang, earlier: bool) -> &'static str {
    match earlier {
        true => EARLIER_REVIEW.get(lang),
        false => TURN_REVIEW.get(lang),
    }
}

/// The keys of the review of a turn.
pub fn turn_review_keys(lang: Lang) -> &'static str {
    TURN_REVIEW_KEYS.get(lang)
}

/// A hunk of the review left as the turn wrote it.
pub fn kept(lang: Lang) -> &'static str {
    KEPT.get(lang)
}

/// A hunk of the review taken back.
pub fn undone(lang: Lang) -> &'static str {
    UNDONE.get(lang)
}

/// How many hunks of the review were taken back.
pub fn undone_count(lang: Lang, count: usize) -> String {
    fill(UNDONE_COUNT, lang, count)
}

/// How many files: `1 file`, `3 files`.
pub fn files(lang: Lang, count: usize) -> String {
    match count {
        1 => FILE.get(lang).to_owned(),
        count => fill(FILES, lang, count),
    }
}

/// The review asked for while no turn changed files.
pub fn no_review(lang: Lang) -> &'static str {
    NO_REVIEW.get(lang)
}

/// `d` in Ctrl+O on a turn that took no snapshot.
pub fn turn_unchanged(lang: Lang) -> &'static str {
    TURN_UNCHANGED.get(lang)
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

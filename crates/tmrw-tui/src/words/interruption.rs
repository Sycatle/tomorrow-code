//! The words of a turn cut short: what it left behind, and the keys that take it up again.

use tmrw_config::{Lang, Localized};
use tmrw_core::Interruption;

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

/// The mark of a turn cut short, after its recap.
pub(crate) fn interrupted(lang: Lang) -> &'static str {
    INTERRUPTED.get(lang)
}

/// What a turn cut short left behind, after `Interrupted`: `1 edit kept · cargo test stopped · 2
/// background tasks still running`.
pub(crate) fn left_behind(lang: Lang, interruption: &Interruption, cut: &[String]) -> Vec<String> {
    let mut parts = vec![INTERRUPTED_HEAD.get(lang).to_owned()];
    match interruption.edits().len() {
        0 => {}
        1 => parts.push(EDIT_KEPT.get(lang).to_owned()),
        count => parts.push(EDITS_KEPT.fill(lang, &[&count])),
    }
    match interruption.results() {
        0 => {}
        1 => parts.push(RESULT_KEPT.get(lang).to_owned()),
        count => parts.push(RESULTS_KEPT.fill(lang, &[&count])),
    }
    parts.extend(cut.iter().map(|call| CUT.fill(lang, &[call])));
    match interruption.background() {
        0 => {}
        1 => parts.push(ONE_STILL_RUNNING.get(lang).to_owned()),
        count => parts.push(TASKS_RUNNING.fill(lang, &[&count])),
    }
    parts
}

/// The keys after an interruption: `r resume · u undo this turn · s stop the background tasks too
/// · or type a new instruction`, each only when it can do something.
pub(crate) fn keys(lang: Lang, undo: bool, stop: bool) -> String {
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

/// The prompt a resumed turn shows in place of the one the core sends.
pub(crate) fn resumed(lang: Lang) -> &'static str {
    RESUMED.get(lang)
}

/// How many background tasks a stop ended.
pub(crate) fn stopped_tasks(lang: Lang, count: usize) -> String {
    match count {
        0 => NO_TASK.get(lang).to_owned(),
        1 => STOPPED_TASK.get(lang).to_owned(),
        count => STOPPED_TASKS.fill(lang, &[&count]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_follow_the_language_and_what_can_be_done() {
        assert_eq!(
            keys(Lang::En, true, false),
            "r resume · u undo this turn · or type a new instruction"
        );
        assert_eq!(
            keys(Lang::Fr, false, true),
            "r reprendre · s arrêter aussi les tâches de fond · ou tape une nouvelle consigne"
        );
        assert_eq!(stopped_tasks(Lang::Fr, 3), "3 tâches de fond arrêtées.");
    }
}

//! The words of the help bar (`?` on an empty input) and of the keys that wait for a second one.

use tmrw_config::{Lang, Localized};

use crate::app::Action;

const NEWLINE: Localized = Localized::new("nouvelle ligne", "newline");
const QUEUE: Localized = Localized::new("en file après le tour", "queue after the turn");
const EDITOR: Localized = Localized::new("édite dans $EDITOR", "edit in $EDITOR");
const STASH: Localized = Localized::new("met de côté", "stash");
const CLEAR: Localized = Localized::new("vide la saisie", "clear input");
const MODEL: Localized = Localized::new("modèle", "model");
const EFFORT: Localized = Localized::new("effort", "effort");
const MODE: Localized = Localized::new("mode", "mode");
const TRANSCRIPT: Localized = Localized::new("récit", "transcript");
const DETAILS: Localized = Localized::new("équipe et plan", "team and plan");
const KILL: Localized = Localized::new("arrête les agents", "stop agents");
const IMAGE: Localized = Localized::new("colle une image", "paste image");
const SIDE: Localized = Localized::new("panneau", "side panel");
const PALETTE: Localized = Localized::new("palette", "palette");
const PALETTE_TITLE: Localized = Localized::new(
    "Palette : commandes, skills, sessions, modèles",
    "Palette: commands, skills, sessions, models",
);
const WAITS: Localized = Localized::new("attend", "waits");
const WORKS: Localized = Localized::new("travaille", "works");
const DONE: Localized = Localized::new("finie", "done");
const DONE_TODAY: Localized = Localized::new("{} finies aujourd'hui", "{} finished today");
const UNFOLD: Localized = Localized::new("entrée déplie", "enter unfolds");
const ACCOUNT_KIND: Localized = Localized::new("compte · /login", "account · /login");
const MODEL_KIND: Localized = Localized::new("modèle", "model");
const PENDING: Localized = Localized::new(
    "{} pressé : attend la touche suivante…",
    "{} was pressed. Waiting for second key…",
);
const STASHED: Localized = Localized::new("brouillon mis de côté", "draft stashed");

/// What `action` does, in the help bar; `None` for an action it does not name.
pub(crate) fn name(lang: Lang, action: &Action) -> Option<&'static str> {
    let words = match action {
        Action::Newline => NEWLINE,
        Action::QueueAfterTurn => QUEUE,
        Action::ExternalEditor => EDITOR,
        Action::Stash => STASH,
        Action::ClearInput => CLEAR,
        Action::ModelPicker => MODEL,
        Action::Effort(_) => EFFORT,
        Action::CycleMode => MODE,
        Action::Transcript => TRANSCRIPT,
        Action::Details => DETAILS,
        Action::KillAgents => KILL,
        Action::PasteImage => IMAGE,
        Action::Palette => PALETTE,
        Action::SidePanel => SIDE,
        _ => return None,
    };
    Some(words.get(lang))
}

/// `ctrl+x was pressed. Waiting for second key…`, as Claude Code says it.
pub(crate) fn pending(lang: Lang, keys: &str) -> String {
    PENDING.fill(lang, &[&keys])
}

/// A draft waits aside: ctrl+s, or the next send, brings it back.
pub(crate) fn stashed(lang: Lang) -> &'static str {
    STASHED.get(lang)
}

/// The title of the palette (Ctrl+K).
pub(crate) fn palette_title(lang: Lang) -> &'static str {
    PALETTE_TITLE.get(lang)
}

/// Where a session of the lists stands.
pub(crate) fn state(lang: Lang, state: crate::palette::State) -> &'static str {
    use crate::palette::State;
    match state {
        State::Waits => WAITS.get(lang),
        State::Works => WORKS.get(lang),
        State::DoneToday | State::Older => DONE.get(lang),
    }
}

/// The folded row of the sessions finished today.
pub(crate) fn done_today(lang: Lang, count: usize) -> String {
    DONE_TODAY.fill(lang, &[&count])
}

/// What Enter does on the folded row.
pub(crate) fn unfold(lang: Lang) -> &'static str {
    UNFOLD.get(lang)
}

/// An account of the palette.
pub(crate) fn account_kind(lang: Lang) -> &'static str {
    ACCOUNT_KIND.get(lang)
}

/// A model of the palette.
pub(crate) fn model_kind(lang: Lang) -> &'static str {
    MODEL_KIND.get(lang)
}

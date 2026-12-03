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
const PALETTE: Localized = Localized::new("palette", "palette");
const PALETTE_TITLE: Localized = Localized::new(
    "Palette : commandes, skills, sessions, modèles",
    "Palette: commands, skills, sessions, models",
);
const WAITS: Localized = Localized::new("attend", "waits");
const SESSION: Localized = Localized::new("session", "session");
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

/// A session of the palette that waits for the user.
pub(crate) fn waits(lang: Lang) -> &'static str {
    WAITS.get(lang)
}

/// A session of the palette.
pub(crate) fn session(lang: Lang) -> &'static str {
    SESSION.get(lang)
}

/// A model of the palette.
pub(crate) fn model_kind(lang: Lang) -> &'static str {
    MODEL_KIND.get(lang)
}

//! The words of the side panel (Ctrl+\).

use tmrw_config::{Lang, Localized};

const FILES: Localized = Localized::new("Fichiers modifiés", "Changed files");
const PLAN: Localized = Localized::new("Plan", "Plan");
const TEAM: Localized = Localized::new("Équipe", "Team");
const CONTEXT: Localized = Localized::new("Contexte", "Context");
const ACCOUNT: Localized = Localized::new("Compte", "Account");
const NONE: Localized = Localized::new("rien pour l'instant", "nothing yet");

pub(crate) fn files(lang: Lang) -> &'static str {
    FILES.get(lang)
}

pub(crate) fn plan(lang: Lang) -> &'static str {
    PLAN.get(lang)
}

pub(crate) fn team(lang: Lang) -> &'static str {
    TEAM.get(lang)
}

pub(crate) fn context(lang: Lang) -> &'static str {
    CONTEXT.get(lang)
}

pub(crate) fn account(lang: Lang) -> &'static str {
    ACCOUNT.get(lang)
}

/// An empty section.
pub(crate) fn none(lang: Lang) -> &'static str {
    NONE.get(lang)
}

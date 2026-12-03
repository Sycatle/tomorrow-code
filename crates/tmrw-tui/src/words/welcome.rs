//! The words of the welcome: the panel of the first launch, the last sessions to take up again and
//! the keys under them.

use tmrw_config::{Lang, Localized};

const TITLE: Localized = Localized::new("Bienvenue dans tmrw", "Welcome to tmrw");
const PANEL_KEYS: Localized = Localized::new(
    "Entrée accepte · c ajuste dans /config · Échap ferme",
    "Enter accepts · c adjusts in /config · Esc closes",
);
const ONBOARDING_KEYS: Localized = Localized::new(
    "Entrée importe et connecte · Espace coche · ↑↓ choisit · c ajuste · Échap passe",
    "Enter imports and logs in · Space checks · ↑↓ choose · c adjusts · Esc skips",
);
const IMPORT: Localized = Localized::new("À importer", "To import");
const LOGIN: Localized = Localized::new(
    "Se connecter avec l'abonnement Claude",
    "Log in with your Claude subscription",
);
const NOTES: [Localized; 2] = [
    Localized::new(
        "Les valeurs « auto » sont recalculées à chaque démarrage.",
        "The `auto` values are worked out again at each start.",
    ),
    Localized::new(
        "Une valeur posée à la main l'emporte. `tmrw doctor` redonne ce profil.",
        "A value set by hand wins. `tmrw doctor` shows this profile again.",
    ),
];
const INTENT_SESSIONS: Localized = Localized::new("{} session(s) en 24 h", "{} session(s) in 24 h");
const INTENT_WAITING: Localized = Localized::new("{} attend", "{} waiting");

/// The intent line: what moved in the folder in the last day, what waits for the person.
pub(crate) fn intent(lang: Lang, sessions: u64, waiting: usize, cost_micro_usd: u64) -> String {
    let mut parts = vec![INTENT_SESSIONS.fill(lang, &[&sessions])];
    if waiting > 0 {
        parts.push(INTENT_WAITING.fill(lang, &[&waiting]));
    }
    if cost_micro_usd > 0 {
        parts.push(format!("${:.2}", cost_micro_usd as f64 / 1_000_000.0));
    }
    parts.join(" · ")
}

const RESUME: Localized = Localized::new("Reprendre", "Resume");
const RESUME_KEYS: Localized = Localized::new(
    "entrée reprend · ↑↓ choisit · /resume toutes",
    "enter resume · ↑↓ choose · /resume all",
);
const HELP: [Localized; 3] = [
    Localized::new(
        "Entrée envoie · Maj+Entrée ou Alt+Entrée ajoute une ligne · Échap interrompt · Ctrl+C \
         deux fois quitte",
        "Enter sends · Shift+Enter or Alt+Enter adds a line · Esc interrupts · Ctrl+C twice quits",
    ),
    Localized::new(
        "Maj+Tab change le mode de permission : default, acceptEdits, plan",
        "Shift+Tab changes the permission mode: default, acceptEdits, plan",
    ),
    Localized::new(
        "/ commandes (/help) · @ cite un fichier · ! lance une commande shell · Ctrl+V colle une \
         image",
        "/ commands (/help) · @ mentions a file · ! runs a shell command · Ctrl+V pastes an image",
    ),
];

/// The title of the panel of the first launch.
pub(crate) fn title(lang: Lang) -> &'static str {
    TITLE.get(lang)
}

/// The keys of the panel of the first launch.
pub(crate) fn panel_keys(lang: Lang) -> &'static str {
    PANEL_KEYS.get(lang)
}

/// The keys of the panel of the first launch when it offers imports or the login.
pub(crate) fn onboarding_keys(lang: Lang) -> &'static str {
    ONBOARDING_KEYS.get(lang)
}

/// The heading of what the other tools have to import.
pub(crate) fn import(lang: Lang) -> &'static str {
    IMPORT.get(lang)
}

/// The row of the login, when no account is found.
pub(crate) fn login(lang: Lang) -> &'static str {
    LOGIN.get(lang)
}

/// What the panel of the first launch says under the profile.
pub(crate) fn notes(lang: Lang) -> impl Iterator<Item = &'static str> {
    NOTES.iter().map(move |note| note.get(lang))
}

/// The title of the last sessions under the welcome.
pub(crate) fn resume(lang: Lang) -> &'static str {
    RESUME.get(lang)
}

/// The keys of the last sessions under the welcome.
pub(crate) fn resume_keys(lang: Lang) -> &'static str {
    RESUME_KEYS.get(lang)
}

/// The lines that tell the keys at the foot of the welcome.
pub(crate) fn help(lang: Lang) -> impl Iterator<Item = &'static str> {
    HELP.iter().map(move |line| line.get(lang))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_help_has_its_lines_in_both_languages() {
        assert_eq!(help(Lang::En).count(), help(Lang::Fr).count());
        assert!(help(Lang::Fr).next().unwrap().starts_with("Entrée envoie"));
        assert_eq!(title(Lang::En), "Welcome to tmrw");
    }
}

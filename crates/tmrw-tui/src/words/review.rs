//! The words of the review of a turn: its title, its keys, the state of each hunk.

use tmrw_config::{Lang, Localized};

const TURN_REVIEW: Localized = Localized::new("Revue du dernier tour", "Review of the last turn");
const EARLIER_REVIEW: Localized =
    Localized::new("Revue d'un tour passé", "Review of an earlier turn");
const KEYS: Localized = Localized::new(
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

/// The title of the review of a turn: the last one that changed files, or an `earlier` one.
pub(crate) fn title(lang: Lang, earlier: bool) -> &'static str {
    match earlier {
        true => EARLIER_REVIEW.get(lang),
        false => TURN_REVIEW.get(lang),
    }
}

/// The keys of the review of a turn.
pub(crate) fn keys(lang: Lang) -> &'static str {
    KEYS.get(lang)
}

/// A hunk of the review left as the turn wrote it.
pub(crate) fn kept(lang: Lang) -> &'static str {
    KEPT.get(lang)
}

/// A hunk of the review taken back.
pub(crate) fn undone(lang: Lang) -> &'static str {
    UNDONE.get(lang)
}

/// How many hunks of the review were taken back.
pub(crate) fn undone_count(lang: Lang, count: usize) -> String {
    UNDONE_COUNT.fill(lang, &[&count])
}

/// The review asked for while no turn changed files.
pub(crate) fn no_review(lang: Lang) -> &'static str {
    NO_REVIEW.get(lang)
}

/// `d` in Ctrl+O on a turn that took no snapshot.
pub(crate) fn turn_unchanged(lang: Lang) -> &'static str {
    TURN_UNCHANGED.get(lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_follow_the_language() {
        assert_eq!(title(Lang::Fr, true), "Revue d'un tour passé");
        assert_eq!(undone_count(Lang::Fr, 2), "2 annulés");
        assert_eq!(undone_count(Lang::En, 2), "2 undone");
    }
}

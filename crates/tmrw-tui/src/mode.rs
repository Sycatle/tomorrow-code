//! The permission mode at the left of the footer, in Claude Code's words: `⏵⏵ accept edits on
//! (shift+tab to cycle)`; the default mode is `⏸ manual mode`, in grey (Claude Code 2.1.331).

use std::time::Duration;

use ratatui::style::Color;
use tmrw_config::{Lang, Localized};
use tmrw_core::AutoUnavailable;

use crate::theme::Theme;

const ACCEPT_EDITS: Localized = Localized::new("éditions acceptées", "accept edits on");
const PLAN: Localized = Localized::new("mode plan", "plan mode on");
const AUTO: Localized = Localized::new("mode auto", "auto mode on");
const DONT_ASK: Localized = Localized::new("sans demander", "don't ask on");
const MANUAL: Localized = Localized::new("mode manuel", "manual mode");
const BYPASS: Localized = Localized::new("permissions contournées", "bypass permissions on");
const CYCLE: Localized = Localized::new("(shift+tab pour changer)", "(shift+tab to cycle)");
const UNAVAILABLE: Localized = Localized::new("auto indisponible : ", "auto unavailable: ");
const FAST_MODE: Localized = Localized::new("le mode rapide est actif", "fast mode is on");
const NO_CLASSIFIER: Localized = Localized::new(
    "aucun classifieur (judge.backend)",
    "no classifier (judge.backend)",
);
const CLASSIFIER_OFF: Localized = Localized::new(
    "le classifieur est coupé (judge.mode)",
    "the classifier is off (judge.mode)",
);

/// How long the footer says why Shift+Tab passed the auto mode by.
pub(crate) const SKIPPED_FOR: Duration = Duration::from_secs(4);

pub(crate) const CONSENT_TITLE: Localized =
    Localized::new("Passer en mode auto ?", "Turn on auto mode?");
pub(crate) const CONSENT: Localized = Localized::new(
    "Un classifieur décide des appels qu'aucune règle ne tranche. Une évasion du sandbox reste à \
     vous. Les refus sont dans /permissions > Recently blocked.",
    "A classifier decides the calls no rule settles. A sandbox escape stays yours to approve. \
     What it refuses is in /permissions > Recently blocked.",
);
pub(crate) const ACCEPT: Localized = Localized::new("Accepter", "Accept");
pub(crate) const REFUSE: Localized = Localized::new("Refuser", "Decline");

/// `auto unavailable: fast mode is on`, what the footer says when Shift+Tab passes auto by.
pub(crate) fn unavailable(why: AutoUnavailable, lang: Lang) -> String {
    let reason = match why {
        AutoUnavailable::FastMode => FAST_MODE,
        AutoUnavailable::NoClassifier => NO_CLASSIFIER,
        AutoUnavailable::ClassifierOff => CLASSIFIER_OFF,
    };
    format!("{}{}", UNAVAILABLE.get(lang), reason.get(lang))
}

/// The mode, as the footer shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModeBadge {
    /// The default mode: each edit and command is approved.
    Manual,
    AcceptEdits,
    Plan,
    Auto,
    DontAsk,
    Bypass,
}

impl ModeBadge {
    /// The badge of the mode called `name`; `None` for a name unknown.
    pub(crate) fn of(name: &str) -> Option<Self> {
        Some(match name {
            "default" => Self::Manual,
            "acceptEdits" => Self::AcceptEdits,
            "plan" => Self::Plan,
            "auto" => Self::Auto,
            "dontAsk" => Self::DontAsk,
            "bypassPermissions" => Self::Bypass,
            _ => return None,
        })
    }

    /// `⏵⏵ accept edits on`, glyph and words.
    pub(crate) fn label(self, lang: Lang) -> String {
        let (glyph, words) = match self {
            Self::Manual => ("⏸", MANUAL),
            Self::AcceptEdits => ("⏵⏵", ACCEPT_EDITS),
            Self::Plan => ("⏸", PLAN),
            Self::Auto => ("⏵⏵", AUTO),
            Self::DontAsk => ("⏵⏵", DONT_ASK),
            Self::Bypass => ("⏵⏵", BYPASS),
        };
        format!("{glyph} {}", words.get(lang))
    }

    /// `(shift+tab to cycle)`, after the label.
    pub(crate) fn cycle(lang: Lang) -> &'static str {
        CYCLE.get(lang)
    }

    pub(crate) fn color(self, theme: Theme) -> Color {
        match self {
            Self::Manual => theme.dim,
            Self::AcceptEdits => theme.accept_edits,
            Self::Plan => theme.plan_mode,
            Self::Auto => theme.warn,
            Self::DontAsk | Self::Bypass => theme.error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mode_has_claude_codes_words() {
        assert_eq!(ModeBadge::of("unknown"), None);
        let label = |name| ModeBadge::of(name).map(|badge| badge.label(Lang::En));
        assert_eq!(label("default").as_deref(), Some("⏸ manual mode"));
        assert_eq!(label("acceptEdits").as_deref(), Some("⏵⏵ accept edits on"));
        assert_eq!(label("plan").as_deref(), Some("⏸ plan mode on"));
        assert_eq!(
            label("bypassPermissions").as_deref(),
            Some("⏵⏵ bypass permissions on")
        );
        assert_eq!(ModeBadge::cycle(Lang::En), "(shift+tab to cycle)");
    }
}

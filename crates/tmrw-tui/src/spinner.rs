//! The sign of the wait and what goes with it: the verbs that stand for a wait nothing explains
//! (`spinnerVerbs` of Claude Code, decision L11-6), the tips under it (`spinnerTipsEnabled`,
//! `spinnerTipsOverride`), and the motion the person can turn off (`prefersReducedMotion`,
//! `CLAUDE_CODE_ACCESSIBILITY`).

use serde_json::Value;

/// The edges of a framed panel: none for a screen reader (`CLAUDE_CODE_ACCESSIBILITY`), which
/// reads a border as noise, all of them otherwise.
pub(crate) fn panel_edges() -> ratatui::widgets::Borders {
    let flat = std::env::var("CLAUDE_CODE_ACCESSIBILITY").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    match flat {
        true => ratatui::widgets::Borders::NONE,
        false => ratatui::widgets::Borders::ALL,
    }
}

/// Claude Code's verbs, for a wait the session cannot explain.
const VERBS: &[&str] = &[
    "Accomplishing",
    "Actioning",
    "Actualizing",
    "Baking",
    "Brewing",
    "Calculating",
    "Cerebrating",
    "Churning",
    "Clauding",
    "Coalescing",
    "Cogitating",
    "Computing",
    "Conjuring",
    "Considering",
    "Cooking",
    "Crafting",
    "Creating",
    "Crunching",
    "Deliberating",
    "Determining",
    "Doing",
    "Effecting",
    "Finagling",
    "Forging",
    "Forming",
    "Generating",
    "Hatching",
    "Herding",
    "Honking",
    "Hustling",
    "Ideating",
    "Inferring",
    "Manifesting",
    "Marinating",
    "Moseying",
    "Mulling",
    "Mustering",
    "Musing",
    "Noodling",
    "Percolating",
    "Pondering",
    "Processing",
    "Puttering",
    "Reticulating",
    "Ruminating",
    "Schlepping",
    "Shucking",
    "Simmering",
    "Smooshing",
    "Spinning",
    "Stewing",
    "Synthesizing",
    "Thinking",
    "Transmuting",
    "Vibing",
    "Working",
];

/// What tmrw has that a person coming from Claude Code may not know.
const TIPS: &[&str] = &[
    "Ctrl+K on an empty input opens the palette: commands, skills, sessions, models",
    "/btw asks a side question while the turn goes on",
    "Ctrl+O shows the whole transcript; o in it shows a call's full output",
    "/focus keeps only your prompts, the summaries and the responses",
    "Ctrl+\\ opens the side panel: files changed, plan, team, context",
    "Ctrl+Q keeps your message for the end of the turn instead of steering it",
    "/usage shows each window of your plan and when it resets",
    "/theme changes the colours, /vim turns vim mode on",
    "/statusline sets up your own status line",
    "↓ on the last line of the input reaches the team and the tasks",
    "/recap tells the session in one line",
    "/tasks lists what runs in the background",
];

/// The same tips in French, for a screen in French.
const TIPS_FR: &[&str] = &[
    "Ctrl+K sur une saisie vide ouvre la palette : commandes, skills, sessions, modèles",
    "/btw pose une question à part pendant que le tour continue",
    "Ctrl+O montre toute la transcription ; o y montre la sortie complète d'un appel",
    "/focus ne garde que vos prompts, les résumés et les réponses",
    "Ctrl+\\ ouvre le panneau latéral : fichiers modifiés, plan, équipe, contexte",
    "Ctrl+Q garde votre message pour la fin du tour au lieu de le diriger",
    "/usage montre chaque fenêtre de votre forfait et sa réinitialisation",
    "/theme change les couleurs, /vim active le mode vim",
    "/statusline configure votre propre ligne d'état",
    "↓ sur la dernière ligne de la saisie atteint l'équipe et les tâches",
    "/recap résume la session en une ligne",
    "/tasks liste ce qui tourne en arrière-plan",
];

/// The spinner of the screen: its verbs, its tips, and whether it moves.
#[derive(Debug, Clone)]
pub struct Spinner {
    verbs: Vec<String>,
    tips: Vec<String>,
    /// The tips of tmrw in French; empty once the person chose their own or turned tips off.
    tips_fr: Vec<String>,
    /// `prefersReducedMotion` or `CLAUDE_CODE_ACCESSIBILITY`: the sign stays still.
    still: bool,
    /// `CLAUDE_CODE_ACCESSIBILITY`: plain words for a screen reader, no signs that turn.
    flat: bool,
    /// The person chose the verbs: they apply in every language.
    custom_verbs: bool,
}

impl Default for Spinner {
    fn default() -> Self {
        Self {
            verbs: VERBS.iter().map(|verb| (*verb).to_owned()).collect(),
            tips: TIPS.iter().map(|tip| (*tip).to_owned()).collect(),
            tips_fr: TIPS_FR.iter().map(|tip| (*tip).to_owned()).collect(),
            still: false,
            flat: false,
            custom_verbs: false,
        }
    }
}

impl Spinner {
    /// `spinnerVerbs`: `{ "mode": "append" | "replace", "verbs": [...] }`.
    #[must_use]
    pub fn with_verbs(mut self, setting: Option<&Value>) -> Self {
        let Some(setting) = setting else {
            return self;
        };
        let verbs: Vec<String> = setting
            .get("verbs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|verb| !verb.is_empty())
            .map(str::to_owned)
            .collect();
        if verbs.is_empty() {
            return self;
        }
        if setting.get("mode").and_then(Value::as_str) == Some("replace") {
            self.verbs = verbs;
        } else {
            self.verbs.extend(verbs);
        }
        self.custom_verbs = true;
        self
    }

    /// `spinnerTipsEnabled` (`enabled`) and `spinnerTipsOverride`:
    /// `{ "tips": [...], "excludeDefault": true }`.
    #[must_use]
    pub fn with_tips(mut self, enabled: bool, setting: Option<&Value>) -> Self {
        if !enabled {
            self.tips.clear();
            self.tips_fr.clear();
            return self;
        }
        let Some(setting) = setting else {
            return self;
        };
        let tips = setting
            .get("tips")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|tip| !tip.trim().is_empty())
            .map(str::to_owned);
        if setting.get("excludeDefault").and_then(Value::as_bool) == Some(true) {
            self.tips.clear();
            self.tips_fr.clear();
        }
        let tips: Vec<String> = tips.collect();
        self.tips.extend(tips.iter().cloned());
        if !self.tips_fr.is_empty() {
            self.tips_fr.extend(tips);
        }
        self
    }

    /// `prefersReducedMotion` (`still`) and `CLAUDE_CODE_ACCESSIBILITY` (`flat`).
    #[must_use]
    pub fn with_motion(mut self, still: bool, flat: bool) -> Self {
        self.still = still || flat;
        self.flat = flat;
        self
    }

    /// No sign turns, nothing blinks.
    pub(crate) fn still(&self) -> bool {
        self.still
    }

    /// Plain words for a screen reader.
    pub(crate) fn flat(&self) -> bool {
        self.flat
    }

    /// The sign of the wait at `frame`.
    pub(crate) fn sign(&self, frame: usize) -> &'static str {
        const TURNING: [&str; 4] = ["◐", "◓", "◑", "◒"];
        match (self.flat, self.still) {
            (true, _) => "*",
            (false, true) => "◒",
            (false, false) => TURNING[frame % TURNING.len()],
        }
    }

    /// The verb of turn `turn`, one for the whole turn, when the verbs apply in `english`.
    pub(crate) fn verb(&self, turn: usize, english: bool) -> Option<&str> {
        if !english && !self.custom_verbs {
            return None;
        }
        let at = turn.wrapping_mul(2_654_435_761) % self.verbs.len().max(1);
        self.verbs.get(at).map(String::as_str)
    }

    /// The tip of turn `turn`, if tips are on.
    pub(crate) fn tip(&self, turn: usize, english: bool) -> Option<&str> {
        let tips = if english || self.tips_fr.is_empty() {
            &self.tips
        } else {
            &self.tips_fr
        };
        (!tips.is_empty()).then(|| tips[turn % tips.len()].as_str())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn verbs_and_tips_follow_the_settings_of_claude_code() {
        let spinner = Spinner::default()
            .with_verbs(Some(&json!({ "mode": "replace", "verbs": ["Shipping"] })))
            .with_tips(
                true,
                Some(&json!({ "tips": ["Mine"], "excludeDefault": true })),
            );
        assert_eq!(spinner.verb(7, false), Some("Shipping"));
        assert_eq!(spinner.tip(3, true), Some("Mine"));
        assert_eq!(Spinner::default().with_tips(false, None).tip(0, true), None);
        assert_eq!(Spinner::default().verb(0, false), None);
    }

    #[test]
    fn reduced_motion_keeps_the_sign_still() {
        let spinner = Spinner::default().with_motion(true, false);
        assert_eq!(spinner.sign(0), spinner.sign(1));
        assert_eq!(Spinner::default().with_motion(false, true).sign(2), "*");
    }
}

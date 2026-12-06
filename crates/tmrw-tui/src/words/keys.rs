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
const PILOT: Localized = Localized::new("pilote", "pilot");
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
const LIST_KEYS: Localized = Localized::new(
    "{} · ↑↓ déplace · Entrée choisit · Échap ferme",
    "{} · ↑↓ move · Enter chooses · Esc closes",
);
const DIRECT: Localized = Localized::new(
    "Mode direct : ce dossier, sans ticket ni worktree. /depth passe en autonome.",
    "Direct mode: this directory, no ticket or worktree. /depth switches to autonomous.",
);
const AUTONOMOUS: Localized = Localized::new(
    "Mode autonome : cadrage, puis travail en autonomie. /depth passe en direct.",
    "Autonomous mode: framing, then work on its own. /depth switches to direct.",
);
const UNKNOWN: Localized = Localized::new(
    "Commande inconnue /{}. Commandes : {}",
    "Unknown command /{}. Commands: {}",
);
const UNKNOWN_HELP: Localized = Localized::new("Commande inconnue : /{}", "Unknown command: /{}");
const COMMANDS: Localized = Localized::new("Commandes :", "Commands:");
const HELP_KEYS: Localized = Localized::new(
    "Tape @ et une partie d'un nom pour citer un fichier : il part avec le prompt.\n\
     Tab ou Entrée prend une suggestion, Échap ferme la liste.\n\
     Commence une ligne par ! pour lancer toi-même une commande shell : la sortie s'affiche ici \
     et le modèle l'apprend avec ton prochain prompt.\n\
     Ctrl+V colle une image du presse-papiers.",
    "Type @ and part of a name to mention a file: it goes with the prompt.\n\
     Tab or Enter picks a suggestion, Esc closes the list.\n\
     Start a line with ! to run a shell command yourself: the output shows here and the \
     model hears of it with your next prompt.\n\
     Ctrl+V pastes an image from the clipboard.",
);
const BUILT_IN: Localized = Localized::new("intégrée", "built-in");

/// The title of a list over the conversation, with its keys.
pub(crate) fn list_title(lang: Lang, title: &str) -> String {
    LIST_KEYS.fill(lang, &[&title])
}

/// The line that announces the depth an intention starts at.
pub(crate) fn depth(lang: Lang, depth: tmrw_core::Depth) -> &'static str {
    match depth {
        tmrw_core::Depth::Direct => DIRECT.get(lang),
        tmrw_core::Depth::Autonomous => AUTONOMOUS.get(lang),
    }
}

/// A line that names no command, with the commands there are.
pub(crate) fn unknown_command(lang: Lang, name: &str, known: &str) -> String {
    UNKNOWN.fill(lang, &[&name, &known])
}

/// `/help <name>` for a name that is no command.
pub(crate) fn unknown_help(lang: Lang, name: &str) -> String {
    UNKNOWN_HELP.fill(lang, &[&name])
}

/// The head of `/help` and its foot on the keys.
pub(crate) fn help(lang: Lang) -> (&'static str, &'static str) {
    (COMMANDS.get(lang), HELP_KEYS.get(lang))
}

/// The origin of a command in the menus; the others are names.
pub(crate) fn origin(lang: Lang, origin: crate::skills::Origin) -> &'static str {
    match origin {
        crate::skills::Origin::BuiltIn => BUILT_IN.get(lang),
        other => other.label(),
    }
}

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
        Action::TogglePilot => PILOT,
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

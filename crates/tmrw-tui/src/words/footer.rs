//! The words of the footer and of the line over the input: what the agent does, the keys of the
//! moment, the hints, the other sessions that wait.

use tmrw_config::{Lang, Localized};

const INTERRUPT: Localized = Localized::new("échap pour interrompre", "esc to interrupt");
const QUEUE_KEY: Localized = Localized::new(
    "ctrl+q en file après le tour",
    "ctrl+q queue after the turn",
);
const QUEUED_KEYS: Localized = Localized::new(
    "↑ pour modifier les messages en file, entrée pour les envoyer maintenant",
    "Press up to edit queued messages, Enter to send them now",
);
const PREPARING: Localized = Localized::new(
    "Un message se prépare : attends-le",
    "A message is being prepared: wait for it",
);
const SERVICE_OFFER: Localized = Localized::new(
    "Le démon tourne sans service : un redémarrage l'arrête. i + entrée l'installe · n + entrée refuse",
    "The daemon runs without the service: a reboot stops it. i + enter installs it · n + enter declines",
);
const SERVICE_INSTALLING: Localized = Localized::new(
    "Installation du service : 'tmrw daemon status' dit quand il tourne",
    "Installing the service: 'tmrw daemon status' tells when it runs",
);
const SERVICE_DECLINED: Localized = Localized::new(
    "Service non installé ; 'tmrw daemon install' le fait plus tard",
    "Not installed; 'tmrw daemon install' does it later",
);
const COPIED: Localized = Localized::new("Copié dans le presse-papiers", "Copied to clipboard");
const SESSION_WAITS: Localized = Localized::new("{} t'attend", "{} waits");
const WAKES: Localized = Localized::new("réveil à {}", "wakes at {}");
const RESUMES: Localized = Localized::new("reprise à {}", "resumes at {}");
const STANDING: Localized = Localized::new(
    "{} · 5h reste {}% · 7j reste {}%",
    "{} · 5h {}% left · 7d {}% left",
);
const SESSIONS_WAIT: Localized = Localized::new("{} sessions t'attendent", "{} sessions wait");
const TRANSCRIPT_KEYS: Localized = Localized::new(
    "↑↓ j/k élément · [ ] tours · n/N échecs · entrée replie · e édite · y copie · r relance · o sortie · d revue · ctrl+o ferme",
    "↑↓ j/k item · [ ] turns · n/N failures · enter folds · e edits · y copies · r reruns · o output · d reviews · ctrl+o closes",
);
const QUIT_ARMED: Localized = Localized::new(
    "Appuie encore sur Ctrl-C pour quitter",
    "Press Ctrl-C again to exit",
);
const TURN_RUNNING: Localized = Localized::new(
    "Un tour est en cours : attends-le ou appuie sur Échap",
    "A turn is running: wait for it or press Esc",
);
const FILES_BUSY: Localized = Localized::new(
    "Les fichiers sont en cours de lecture : attends pour /undo ou /diff",
    "The files are being read: wait for /undo or /diff",
);
const SHELL_RUNNING: Localized = Localized::new(
    "Une commande ! tourne : attends-la ou appuie sur Échap",
    "A ! command is running: wait for it or press Esc",
);

/// The key that stops the turn, on the line of what the agent does.
pub(crate) fn interrupt(lang: Lang) -> &'static str {
    INTERRUPT.get(lang)
}

/// The key that holds the input for the end of the turn, while the agent works.
pub(crate) fn queue_key(lang: Lang) -> &'static str {
    QUEUE_KEY.get(lang)
}

/// While prompts wait in the queue of the turn that runs: how to take them back or send them.
pub(crate) fn queued_keys(lang: Lang) -> &'static str {
    QUEUED_KEYS.get(lang)
}

/// A command or a prompt with mentions is still prepared: another one waits for it.
pub(crate) fn preparing(lang: Lang) -> &'static str {
    PREPARING.get(lang)
}

/// The mouse selection went to the clipboard.
pub(crate) fn copied(lang: Lang) -> &'static str {
    COPIED.get(lang)
}

/// `fix the date parser waits`: another session waits for the user.
pub(crate) fn session_waits(lang: Lang, title: &str) -> String {
    SESSION_WAITS.fill(lang, &[&title])
}

/// `wakes at 16:40`: the next wakeup of the session.
pub(crate) fn wakes(lang: Lang, clock: &str) -> String {
    WAKES.fill(lang, &[&clock])
}

/// `resumes at 17:40`: the queue « after the reopening » takes the work back then.
pub(crate) fn resumes(lang: Lang, clock: &str) -> String {
    RESUMES.fill(lang, &[&clock])
}

/// `perso · 5h 38% left · 7d 71% left`: the account of the session and what its windows leave.
pub(crate) fn standing(lang: Lang, account: &str, five_hour: u8, seven_day: u8) -> String {
    STANDING.fill(lang, &[&account, &five_hour, &seven_day])
}

/// `2 sessions wait`.
pub(crate) fn sessions_wait(lang: Lang, count: usize) -> String {
    SESSIONS_WAIT.fill(lang, &[&count])
}

/// The keys of Ctrl+O, while it is open.
pub(crate) fn transcript_keys(lang: Lang) -> &'static str {
    TRANSCRIPT_KEYS.get(lang)
}

/// A first Ctrl+C: a second one quits.
pub(crate) fn quit_armed(lang: Lang) -> &'static str {
    QUIT_ARMED.get(lang)
}

/// A command asked for while a turn runs.
pub(crate) fn turn_running(lang: Lang) -> &'static str {
    TURN_RUNNING.get(lang)
}

/// `/undo` or `/diff` while the snapshots of the files are read.
pub(crate) fn files_busy(lang: Lang) -> &'static str {
    FILES_BUSY.get(lang)
}

/// A command asked for while a `!` command runs.
pub(crate) fn shell_running(lang: Lang) -> &'static str {
    SHELL_RUNNING.get(lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_english_words_are_claude_codes() {
        assert_eq!(quit_armed(Lang::En), "Press Ctrl-C again to exit");
        assert_eq!(interrupt(Lang::En), "esc to interrupt");
    }

    #[test]
    fn the_french_words_fill_their_places() {
        assert_eq!(sessions_wait(Lang::Fr, 2), "2 sessions t'attendent");
        assert_eq!(
            session_waits(Lang::En, "fix the parser"),
            "fix the parser waits"
        );
        assert_eq!(
            quit_armed(Lang::Fr),
            "Appuie encore sur Ctrl-C pour quitter"
        );
    }
}

/// The offer of the service, over the input, with its keys.
pub(crate) fn service_offer(lang: Lang) -> &'static str {
    SERVICE_OFFER.get(lang)
}

/// What the answer to the offer of the service did.
pub(crate) fn service_answered(lang: Lang, install: bool) -> &'static str {
    match install {
        true => SERVICE_INSTALLING.get(lang),
        false => SERVICE_DECLINED.get(lang),
    }
}

//! The French words of the built-in commands, by name. Their English words are Claude Code's and
//! stay where they are defined; a command without a line here keeps them.

use tmrw_config::Lang;

const FRENCH: &[(&str, &str)] = &[
    ("add-dir", "Ajoute un dossier de travail"),
    (
        "advisor",
        "pose ou retire le conseiller, un second modèle que le principal peut consulter",
    ),
    ("agents", "Gère les configurations d'agents"),
    ("archive", "cache cette session des listes et la quitte"),
    (
        "auto-review",
        "montre le dernier appel refusé par le juge, pour trancher toi-même",
    ),
    (
        "autocompact",
        "on, off ou une taille en jetons (150k) : quand le contexte se réécrit seul",
    ),
    (
        "background",
        "Passe cette session en arrière-plan et libère le terminal",
    ),
    (
        "branch",
        "crée une branche de la conversation ; /branch [--turns N] [nom] garde ses N premiers prompts",
    ),
    ("btw", "pose une question à côté sans interrompre le tour"),
    (
        "cd",
        "Déplace cette session dans un autre dossier de travail",
    ),
    ("checkup", "Alias de /doctor"),
    (
        "chrome",
        "Intégration au navigateur (/chrome enable|disable|reconnect)",
    ),
    (
        "clear",
        "démarre une nouvelle session, nommée si un nom suit (l'ancienne reste pour /resume)",
    ),
    (
        "cockpit",
        "à décider, en cours, livré, coût, avancée par objectif et digest depuis ta dernière visite",
    ),
    (
        "compact",
        "Libère du contexte en résumant la conversation jusqu'ici",
    ),
    (
        "config",
        "parcourt et modifie les réglages (/config clé=valeur en enregistre un)",
    ),
    (
        "context",
        "la répartition du contexte, le taux de cache du prompt et le coût évité",
    ),
    (
        "copy",
        "copie la dernière réponse dans le presse-papiers (/copy 2 pour la précédente)",
    ),
    ("cost", "jetons utilisés et coût de la session"),
    (
        "debug",
        "Active le journal de débogage de cette session et aide à diagnostiquer",
    ),
    (
        "debug-config",
        "les fichiers de réglages et les valeurs que chacun décide",
    ),
    ("delete", "efface cette session du journal et la quitte"),
    ("depth", "bascule entre mode direct et mode autonome"),
    (
        "desktop",
        "Continue la session dans l'application de bureau",
    ),
    (
        "diff",
        "revoit le dernier tour qui a changé des fichiers (/diff session : toute la session)",
    ),
    (
        "doctor",
        "Diagnostique et vérifie l'installation et les réglages",
    ),
    (
        "effort",
        "choisit l'effort de raisonnement du modèle (low, medium, high…)",
    ),
    ("exit", "quitte tmrw"),
    (
        "experimental",
        "les options expérimentales (/experimental clé=on|off en pose une)",
    ),
    (
        "export",
        "exporte la conversation dans un fichier ou le presse-papiers",
    ),
    (
        "fast",
        "bascule le mode rapide : même modèle, sortie plus rapide",
    ),
    (
        "fewer-permission-prompts",
        "Pré-autorise les commandes sûres en lecture seule d'après ton usage",
    ),
    (
        "focus",
        "bascule la vue concentrée : ton prompt, le résumé et la réponse",
    ),
    (
        "fork",
        "Copie cette conversation dans une session de fond et continue ici",
    ),
    (
        "full",
        "revient du résumé à l'historique complet et refait le tour",
    ),
    ("help", "liste les commandes"),
    ("hooks", "Affiche la configuration des hooks des outils"),
    ("ide", "Les IDE détectés et la connexion à chacun"),
    (
        "import",
        "Importe config, instructions, serveurs MCP, commandes, agents et skills de Codex, Gemini CLI, Cursor ou opencode",
    ),
    ("init", "Crée un fichier CLAUDE.md qui documente le code"),
    (
        "insights",
        "rapport des sessions des 30 derniers jours : coût, cache, Router",
    ),
    (
        "install-github-app",
        "Écrit le workflow GitHub Actions qui répond à @tmrw",
    ),
    ("keybindings", "Ouvre le fichier de raccourcis clavier"),
    (
        "list-agents",
        "Liste les autres sessions vivantes de cette machine",
    ),
    ("login", "se connecte avec ton abonnement Claude"),
    ("logout", "oublie la connexion de tmrw"),
    (
        "mcp",
        "Serveurs MCP (/mcp reconnect|enable|disable <serveur>|all)",
    ),
    ("memory", "Modifie les fichiers de mémoire"),
    ("model", "choisit le modèle des prochains tours"),
    (
        "output-style",
        "Choisit le style de sortie, directement ou dans un menu",
    ),
    (
        "permissions",
        "Gère les règles d'autorisation et de refus des outils",
    ),
    (
        "pin",
        "garde un fait mot pour mot à travers les compactions",
    ),
    (
        "plugin",
        "Gère plugins et marketplaces (/plugin install|enable|disable|uninstall|update|marketplace …)",
    ),
    (
        "project",
        "new <nom> · add [chemin] · clone <dépôt> · list · remove [projet]",
    ),
    ("pwd", "Affiche le dossier de travail"),
    (
        "rate-limit-options",
        "que faire quand une fenêtre de l'abonnement est épuisée",
    ),
    (
        "raw",
        "bascule le mode brut : réponses telles quelles, sans marge ni retour à la ligne",
    ),
    ("recap", "résume la session en une ligne, maintenant"),
    ("redo", "reprend le dernier /undo ou /rewind des fichiers"),
    ("release-notes", "Affiche les notes de la dernière version"),
    ("reload-plugins", "Recharge les plugins depuis le disque"),
    ("reload-skills", "Recharge les skills depuis le disque"),
    (
        "rename",
        "nomme cette session (/resume et -r <nom> la retrouvent)",
    ),
    (
        "restart",
        "Relance le service de fond sur le binaire actuel",
    ),
    (
        "resume",
        "rouvre une session de ce projet (/resume <id ou recherche>)",
    ),
    (
        "rewind",
        "ramène le code et/ou la conversation à un point antérieur (/rewind [context])",
    ),
    (
        "rollout",
        "affiche le chemin du journal qui contient cette session",
    ),
    ("sandbox", "Configure le bac à sable"),
    (
        "scroll-speed",
        "Règle la vitesse de défilement de la molette",
    ),
    (
        "share",
        "lien en lecture seule vers cette session sur le réseau privé, `revoke` pour le fermer",
    ),
    (
        "skill-doctor",
        "Rapport sur l'usage des skills et leur coût en jetons",
    ),
    ("skills", "Liste les skills disponibles"),
    (
        "stats",
        "la session (tours, durée, jetons, taux de cache), puis les 30 derniers jours du journal",
    ),
    ("status", "modèle, session, permissions et dossier"),
    ("statusline", "Configure la ligne d'état"),
    (
        "stop",
        "Arrête cette session de fond ; récit et worktree sont gardés",
    ),
    (
        "subtask",
        "envoie un sous-agent avec tout ton contexte ; son résultat revient ici",
    ),
    (
        "tasks",
        "Affiche et gère le travail de fond de cette session",
    ),
    (
        "teleport",
        "Envoie cette session sur un autre hôte ; le terminal se ferme",
    ),
    (
        "terminal-setup",
        "Installe le raccourci Maj+Entrée pour les retours à la ligne",
    ),
    ("theme", "Change le thème"),
    (
        "ticket",
        "repos <ticket> <dépôt…> : choisit les dépôts du groupe que touche un ticket",
    ),
    ("tui", "affiche le rendu du terminal (plein écran)"),
    ("update", "Installe la dernière version signée du canal"),
    ("usage", "les fenêtres de l'abonnement et leur rythme"),
    ("vim", "Bascule entre les modes d'édition Vim et normal"),
    ("voice", "Bascule la dictée vocale"),
    ("warnings", "les avertissements et erreurs de cette session"),
    (
        "worktree",
        "Travaille dans un worktree git isolé, ou le quitte",
    ),
];

/// What the menus say of the built-in command `name`, whose English words are `english`.
pub(crate) fn summary<'a>(lang: Lang, name: &str, english: &'a str) -> &'a str {
    match lang {
        Lang::En => english,
        Lang::Fr => FRENCH
            .iter()
            .find(|(known, _)| *known == name)
            .map_or(english, |(_, french)| french),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_built_in_command_has_its_french_words() {
        let names: Vec<String> = crate::slash::catalog(Vec::new(), Lang::En)
            .into_iter()
            .map(|command| command.name)
            .collect();
        let missing: Vec<&String> = names
            .iter()
            .filter(|name| !FRENCH.iter().any(|(known, _)| known == name))
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
        assert_eq!(
            summary(Lang::Fr, "help", "list the commands"),
            "liste les commandes"
        );
        assert_eq!(
            summary(Lang::En, "help", "list the commands"),
            "list the commands"
        );
    }
}

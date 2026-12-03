//! The words of the permission dialogs: a call to allow, plan mode to enter or leave, the rule
//! that allows from now on, and the keys of each.

use tmrw_config::{Lang, Localized};
use tmrw_core::RuleScope;

const ENTER_PLAN_TITLE: Localized = Localized::new("Passer en mode plan ?", "Enter plan mode?");
const EXIT_PLAN_TITLE: Localized = Localized::new("Prêt à coder ?", "Ready to code?");
const PLACE: Localized = Localized::new("{} sur {}", "{} of {}");
const IRREVERSIBLE: Localized = Localized::new("Irréversible · {}", "Irreversible · {}");
const YES: Localized = Localized::new("Oui", "Yes");
const NO: Localized = Localized::new(
    "Non, et dire à tmrw quoi faire autrement",
    "No, and tell tmrw what to do differently",
);
const ENTER_PLAN: Localized = Localized::new("Oui, passer en mode plan", "Yes, enter plan mode");
const DECLINE_PLAN: Localized = Localized::new(
    "Non, commencer l'implémentation",
    "No, start implementing now",
);
const ACCEPT_EDITS: Localized = Localized::new(
    "Oui, accepter les éditions d'office",
    "Yes, auto-accept edits",
);
const MANUAL: Localized = Localized::new(
    "Oui, approuver chaque édition",
    "Yes, manually approve edits",
);
const KEEP_PLANNING: Localized = Localized::new("Non, continuer à planifier", "No, keep planning");
const COMMANDS: Localized = Localized::new("les commandes {}", "{} commands");
const ALWAYS_HERE: Localized = Localized::new(
    "Oui, et ne plus demander pour {} dans {}",
    "Yes, and don't ask again for {} in {}",
);
const ALWAYS: Localized = Localized::new(
    "Oui, et ne plus demander pour {}",
    "Yes, and don't ask again for {}",
);
const ALWAYS_EVERYWHERE: Localized = Localized::new(
    "Oui, et ne plus demander pour {} dans aucun projet (réglages utilisateur)",
    "Yes, and don't ask again for {} in any project (user settings)",
);
const ALWAYS_SESSION: Localized = Localized::new(
    "Oui, et ne plus demander pour {} pendant cette session",
    "Yes, and don't ask again for {} during this session",
);
const LOCAL_SCOPE: Localized = Localized::new(
    "Réglages du projet (local) · Gardée dans .tmrw/tmrw.local.jsonc",
    "Project settings (local) · Saved in .tmrw/tmrw.local.jsonc",
);
const USER_SCOPE: Localized = Localized::new(
    "Réglages utilisateur · Gardée dans ~/.config/tmrw/tmrw.jsonc",
    "User settings · Saved in ~/.config/tmrw/tmrw.jsonc",
);
const SESSION_SCOPE: Localized = Localized::new(
    "Cette session seulement · Pas gardée",
    "This session only · Not saved",
);
const RULE: Localized = Localized::new("Règle : ", "Rule: ");
const RULE_KEYS: Localized = Localized::new(
    "Tab change où elle est gardée · Entrée enregistre · Échap revient",
    "Tab changes where it is saved · Enter saves · Esc goes back",
);
const CHANGE: Localized =
    Localized::new("Dis à tmrw quoi changer : ", "Tell tmrw what to change: ");
const INSTEAD: Localized = Localized::new(
    "Dis à tmrw quoi faire à la place : ",
    "Tell tmrw what to do instead: ",
);
const INSTRUCTION_KEYS: Localized = Localized::new(
    "Entrée envoie · Échap refuse sans un mot",
    "Enter sends · Esc refuses without a word",
);
const PLAN_KEYS: Localized = Localized::new(
    "↑/↓ ou un chiffre choisit · Entrée confirme · PgUp/PgDn fait défiler le plan · Échap \
     continue à planifier",
    "↑/↓ or a number choose · Enter confirms · PgUp/PgDn scroll the plan · Esc keeps planning",
);
const CHOOSE: Localized = Localized::new("↑/↓ choisit", "↑/↓ choose");
const EDIT_RULE: Localized = Localized::new("Tab modifie la règle", "Tab edits the rule");
const REWRITE: Localized = Localized::new("e retoucher dans l'éditeur", "e edit in your editor");
const CONFIRM: Localized = Localized::new("Entrée confirme", "Enter confirms");
const SAY_NO: Localized = Localized::new("Échap dit non", "Esc says no");
const ENTER_PLAN_BODY: [Localized; 7] = [
    Localized::new(
        "Le modèle veut passer en mode plan pour explorer et concevoir une approche \
         d'implémentation.",
        "The model wants to enter plan mode to explore and design an implementation approach.",
    ),
    Localized::new(
        "En mode plan, le modèle va :",
        "In plan mode, the model will:",
    ),
    Localized::new(
        " · Explorer le code en profondeur",
        " · Explore the codebase thoroughly",
    ),
    Localized::new(
        " · Repérer les motifs existants",
        " · Identify existing patterns",
    ),
    Localized::new(
        " · Concevoir une stratégie d'implémentation",
        " · Design an implementation strategy",
    ),
    Localized::new(
        " · Présenter un plan à ton approbation",
        " · Present a plan for your approval",
    ),
    Localized::new(
        "Aucun code ne changera avant que tu approuves le plan.",
        "No code changes will be made until you approve the plan.",
    ),
];
const EXIT_PLAN_LEAD: Localized = Localized::new(
    "Le modèle a rédigé un plan et est prêt à l'exécuter. Veux-tu continuer ?",
    "The model has written up a plan and is ready to execute. Would you like to proceed?",
);
const HERE_IS_THE_PLAN: Localized = Localized::new("Voici le plan :", "Here is the plan:");
const NO_PLAN: Localized = Localized::new(
    "Aucun plan trouvé. Écris d'abord ton plan dans le fichier du plan.",
    "No plan found. Please write your plan to the plan file first.",
);
const THE_PLAN_FILE: Localized = Localized::new("le fichier du plan", "the plan file");
const LINES_ABOVE: Localized =
    Localized::new("… {} lignes au-dessus · {}", "… {} lines above · {}");
const MORE_LINES: Localized =
    Localized::new("… {} lignes de plus dans {}", "… {} more lines in {}");

pub(crate) fn enter_plan_title(lang: Lang) -> &'static str {
    ENTER_PLAN_TITLE.get(lang)
}

pub(crate) fn exit_plan_title(lang: Lang) -> &'static str {
    EXIT_PLAN_TITLE.get(lang)
}

/// `2 of 5`, after the title, when several requests wait.
pub(crate) fn place(lang: Lang, place: usize, total: usize) -> String {
    PLACE.fill(lang, &[&place, &total])
}

/// `Irreversible · Note: may overwrite remote history`, under a call that cannot be taken back.
pub(crate) fn irreversible(lang: Lang, why: &str) -> String {
    IRREVERSIBLE.fill(lang, &[&why])
}

pub(crate) fn yes(lang: Lang) -> &'static str {
    YES.get(lang)
}

pub(crate) fn no(lang: Lang) -> &'static str {
    NO.get(lang)
}

pub(crate) fn enter_plan(lang: Lang) -> &'static str {
    ENTER_PLAN.get(lang)
}

pub(crate) fn decline_plan(lang: Lang) -> &'static str {
    DECLINE_PLAN.get(lang)
}

pub(crate) fn accept_edits(lang: Lang) -> &'static str {
    ACCEPT_EDITS.get(lang)
}

pub(crate) fn manual(lang: Lang) -> &'static str {
    MANUAL.get(lang)
}

pub(crate) fn keep_planning(lang: Lang) -> &'static str {
    KEEP_PLANNING.get(lang)
}

/// `npm run commands`: what a rule on a prefix of commands allows.
pub(crate) fn commands(lang: Lang, prefix: &str) -> String {
    COMMANDS.fill(lang, &[&prefix])
}

/// The choice that allows `what` from now on, in Claude Code's words for the `scope` it is kept
/// in; `project`, where the rule names the folder it holds for.
pub(crate) fn always(lang: Lang, what: &str, scope: RuleScope, project: Option<&str>) -> String {
    match (scope, project) {
        (RuleScope::LocalSettings, Some(project)) => ALWAYS_HERE.fill(lang, &[&what, &project]),
        (RuleScope::LocalSettings, None) => ALWAYS.fill(lang, &[&what]),
        (RuleScope::UserSettings, _) => ALWAYS_EVERYWHERE.fill(lang, &[&what]),
        (RuleScope::Session, _) => ALWAYS_SESSION.fill(lang, &[&what]),
    }
}

/// Where a rule of the scope is kept, in the words of Claude Code's rule dialog.
pub(crate) fn scope(lang: Lang, scope: RuleScope) -> &'static str {
    match scope {
        RuleScope::LocalSettings => LOCAL_SCOPE,
        RuleScope::UserSettings => USER_SCOPE,
        RuleScope::Session => SESSION_SCOPE,
    }
    .get(lang)
}

/// What leads the rule being edited.
pub(crate) fn rule(lang: Lang) -> &'static str {
    RULE.get(lang)
}

pub(crate) fn rule_keys(lang: Lang) -> &'static str {
    RULE_KEYS.get(lang)
}

/// What leads the instruction typed with a no: what to change in the plan, or what to do instead.
pub(crate) fn instruction(lang: Lang, plan: bool) -> &'static str {
    match plan {
        true => CHANGE.get(lang),
        false => INSTEAD.get(lang),
    }
}

pub(crate) fn instruction_keys(lang: Lang) -> &'static str {
    INSTRUCTION_KEYS.get(lang)
}

/// The keys of the dialog that ends plan mode.
pub(crate) fn plan_keys(lang: Lang) -> &'static str {
    PLAN_KEYS.get(lang)
}

/// The keys of a call to allow: `↑/↓ choose · Tab edits the rule · e edit in your editor · Enter
/// confirms · Esc says no`, the rule only when one can be kept, the editor only for an edit.
pub(crate) fn call_keys(lang: Lang, rule: bool, rewrite: bool) -> String {
    let mut keys = vec![CHOOSE.get(lang)];
    if rule {
        keys.push(EDIT_RULE.get(lang));
    }
    if rewrite {
        keys.push(REWRITE.get(lang));
    }
    keys.extend([CONFIRM.get(lang), SAY_NO.get(lang)]);
    keys.join(" · ")
}

/// What the dialog says when the model asks to plan, in Claude Code's words.
pub(crate) fn enter_plan_body(lang: Lang) -> impl Iterator<Item = &'static str> {
    ENTER_PLAN_BODY.iter().map(move |line| line.get(lang))
}

/// The question under the plan the model wants to carry out.
pub(crate) fn exit_plan_lead(lang: Lang) -> &'static str {
    EXIT_PLAN_LEAD.get(lang)
}

pub(crate) fn here_is_the_plan(lang: Lang) -> &'static str {
    HERE_IS_THE_PLAN.get(lang)
}

pub(crate) fn no_plan(lang: Lang) -> &'static str {
    NO_PLAN.get(lang)
}

/// The plan file, when the core did not name it.
pub(crate) fn the_plan_file(lang: Lang) -> &'static str {
    THE_PLAN_FILE.get(lang)
}

/// The last row of a plan that does not fit: `… 5 more lines in plan.md`, or, at its end, `… 12
/// lines above · plan.md`.
pub(crate) fn plan_rest(lang: Lang, above: usize, below: usize, file: &str) -> String {
    match below {
        0 => LINES_ABOVE.fill(lang, &[&above, &file]),
        below => MORE_LINES.fill(lang, &[&below, &file]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::words::claude_code;

    #[test]
    fn the_english_words_are_claude_codes() {
        let tmrw = |text| claude_code(text, "tmrw");
        let model = |text| claude_code(text, "the model");
        assert_eq!(
            no(Lang::En),
            tmrw("No, and tell Claude what to do differently")
        );
        assert_eq!(enter_plan_title(Lang::En), "Enter plan mode?");
        assert_eq!(exit_plan_title(Lang::En), "Ready to code?");
        assert_eq!(enter_plan(Lang::En), "Yes, enter plan mode");
        assert_eq!(decline_plan(Lang::En), "No, start implementing now");
        assert_eq!(accept_edits(Lang::En), "Yes, auto-accept edits");
        assert_eq!(manual(Lang::En), "Yes, manually approve edits");
        assert_eq!(keep_planning(Lang::En), "No, keep planning");
        assert_eq!(
            instruction(Lang::En, true),
            format!("{}: ", tmrw("Tell Claude what to change"))
        );
        assert_eq!(
            no_plan(Lang::En),
            "No plan found. Please write your plan to the plan file first."
        );
        assert_eq!(
            exit_plan_lead(Lang::En),
            claude_code(
                "Claude has written up a plan and is ready to execute. Would you like to proceed?",
                "The model"
            )
        );
        let body = enter_plan_body(Lang::En).collect::<Vec<_>>();
        assert_eq!(
            body[0],
            claude_code(
                "Claude wants to enter plan mode to explore and design an implementation approach.",
                "The model"
            )
        );
        assert_eq!(body[1], model("In plan mode, Claude will:"));
        assert_eq!(
            body[2..],
            [
                " · Explore the codebase thoroughly",
                " · Identify existing patterns",
                " · Design an implementation strategy",
                " · Present a plan for your approval",
                "No code changes will be made until you approve the plan.",
            ]
        );
        assert_eq!(
            always(
                Lang::En,
                "npm run commands",
                RuleScope::LocalSettings,
                Some("~/app")
            ),
            "Yes, and don't ask again for npm run commands in ~/app"
        );
        assert!(scope(Lang::En, RuleScope::LocalSettings).starts_with("Project settings (local)"));
        assert!(scope(Lang::En, RuleScope::UserSettings).starts_with("User settings"));
    }

    #[test]
    fn the_french_words_fill_their_places() {
        assert_eq!(
            always(
                Lang::Fr,
                &commands(Lang::Fr, "npm run"),
                RuleScope::Session,
                None
            ),
            "Oui, et ne plus demander pour les commandes npm run pendant cette session"
        );
        assert_eq!(place(Lang::Fr, 2, 5), "2 sur 5");
        assert_eq!(
            call_keys(Lang::Fr, true, false),
            "↑/↓ choisit · Tab modifie la règle · Entrée confirme · Échap dit non"
        );
        assert_eq!(
            plan_rest(Lang::En, 0, 5, "plan.md"),
            "… 5 more lines in plan.md"
        );
    }
}

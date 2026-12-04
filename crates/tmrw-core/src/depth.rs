//! The depth an intention starts at: direct (a small task, in the current directory, with no
//! ticket, worktree or framing) or autonomous (a big task: framing, then autonomous work).

/// Words that say a task spans a project, not a spot of it, in English and in French.
const BIG: &[&str] = &[
    "refactor",
    "migrate",
    "migration",
    "rewrite",
    "implement",
    "redesign",
    "overhaul",
    "build",
    "feature",
    "integrate",
    "across",
    "every",
    "system",
    "tests",
    "application",
    "service",
    "authentication",
    "refactorise",
    "refactoriser",
    "migre",
    "migrer",
    "réécris",
    "réécrire",
    "implémente",
    "implémenter",
    "refonte",
    "construis",
    "construire",
    "fonctionnalité",
    "intègre",
    "intégrer",
    "partout",
    "chaque",
    "système",
    "authentification",
];

/// An intention longer than this, in words, is a big task whatever it says.
const LONG_WORDS: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Direct,
    Autonomous,
}

impl Depth {
    /// The depth chosen for an intention: autonomous when it is long, lists several steps, or
    /// names a project-wide change (two such words, or one in a long sentence), direct otherwise.
    pub fn choose(intention: &str) -> Self {
        let words = intention
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty());
        let (count, big) = words.fold((0, 0), |(count, big), word| {
            let word = word.to_lowercase();
            (count + 1, big + usize::from(BIG.contains(&word.as_str())))
        });
        let steps = intention.lines().filter(|line| is_step(line)).count();
        if count > LONG_WORDS || steps >= 3 || big >= 2 || big == 1 && count > 12 {
            Self::Autonomous
        } else {
            Self::Direct
        }
    }

    /// The other depth: the key switches both ways.
    pub fn toggled(self) -> Self {
        match self {
            Self::Direct => Self::Autonomous,
            Self::Autonomous => Self::Direct,
        }
    }

    /// The line that announces the choice.
    pub fn announcement(self) -> &'static str {
        match self {
            Self::Direct => {
                "Direct mode: this directory, no ticket or worktree. /depth switches to autonomous."
            }
            Self::Autonomous => {
                "Autonomous mode: framing, then work on its own. /depth switches to direct."
            }
        }
    }
}

fn is_step(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("- ")
        || line.starts_with("* ")
        || line.split_once(['.', ')']).is_some_and(|(number, _)| {
            !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::Depth;

    #[test]
    fn a_small_task_is_direct_and_a_list_is_autonomous() {
        assert_eq!(Depth::choose("fix the typo in the readme"), Depth::Direct);
        assert_eq!(Depth::choose("- a\n- b\n- c"), Depth::Autonomous);
        assert_eq!(
            Depth::choose("ajoute un système de comptes avec tests"),
            Depth::Autonomous
        );
        assert_eq!(Depth::choose("renomme la variable x en y"), Depth::Direct);
        assert_eq!(Depth::choose("fix the failing tests"), Depth::Direct);
        assert_eq!(Depth::Direct.toggled(), Depth::Autonomous);
    }
}

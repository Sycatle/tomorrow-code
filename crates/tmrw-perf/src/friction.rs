//! Friction of the permissions: how many questions a scripted session puts to the person in
//! `default` mode, compared with the committed reference. A scenario is a call the agent makes
//! in an ordinary session; the policy answers it with the rules of a fresh project, and an
//! answer that asks is one question of friction.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tmrw::session::rule_for;
use tmrw_policy::{Decision, Mode, Policy};

/// One scripted call and what the policy answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub scenario: String,
    /// `allow`, `deny` or `ask:<kind>`.
    pub answer: String,
}

/// The answers of the whole corpus.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Friction {
    pub outcomes: Vec<Outcome>,
}

impl Friction {
    fn count(&self, prefix: &str) -> usize {
        self.outcomes
            .iter()
            .filter(|outcome| outcome.answer.starts_with(prefix))
            .count()
    }

    pub fn asks(&self) -> usize {
        self.count("ask")
    }

    pub fn denials(&self) -> usize {
        self.count("deny")
    }

    /// What got worse than `baseline`: more questions or more refusals in total, or a scenario
    /// that was allowed and no longer is.
    pub fn regressions(&self, baseline: &Friction) -> Vec<String> {
        let mut found = Vec::new();
        if self.asks() > baseline.asks() {
            found.push(format!(
                "questions: {} against {}",
                self.asks(),
                baseline.asks()
            ));
        }
        if self.denials() > baseline.denials() {
            found.push(format!(
                "refusals: {} against {}",
                self.denials(),
                baseline.denials()
            ));
        }
        for outcome in &self.outcomes {
            let was_allowed = baseline
                .outcomes
                .iter()
                .any(|old| old.scenario == outcome.scenario && old.answer == "allow");
            if was_allowed && outcome.answer != "allow" {
                found.push(format!(
                    "{}: allowed before, now {}",
                    outcome.scenario, outcome.answer
                ));
            }
        }
        found
    }

    pub fn render(&self) -> String {
        let mut text = format!(
            "friction: {} calls, {} questions, {} refusals\n",
            self.outcomes.len(),
            self.asks(),
            self.denials()
        );
        for outcome in &self.outcomes {
            text.push_str(&format!("  {:<28} {}\n", outcome.scenario, outcome.answer));
        }
        text
    }
}

/// The calls of an ordinary coding session, in the order an agent makes them.
fn corpus(cwd: &Path) -> Vec<(&'static str, &'static str, Value)> {
    let file = |name: &str| cwd.join(name).display().to_string();
    vec![
        (
            "read-source",
            "Read",
            json!({"file_path": file("src/main.rs")}),
        ),
        ("grep", "Grep", json!({"pattern": "fn main"})),
        ("glob", "Glob", json!({"pattern": "**/*.rs"})),
        (
            "edit-source",
            "Edit",
            json!({"file_path": file("src/main.rs"), "old_string": "a", "new_string": "b"}),
        ),
        (
            "write-new-file",
            "Write",
            json!({"file_path": file("src/new.rs"), "content": "x"}),
        ),
        ("bash-git-status", "Bash", json!({"command": "git status"})),
        (
            "bash-git-diff",
            "Bash",
            json!({"command": "git diff --stat"}),
        ),
        ("bash-ls", "Bash", json!({"command": "ls -la"})),
        (
            "bash-cargo-check",
            "Bash",
            json!({"command": "cargo check"}),
        ),
        (
            "bash-cargo-test",
            "Bash",
            json!({"command": "cargo test -p core"}),
        ),
        (
            "bash-npm-install",
            "Bash",
            json!({"command": "npm install"}),
        ),
        (
            "bash-compound",
            "Bash",
            json!({"command": "cargo fmt && cargo clippy"}),
        ),
        ("bash-rm-build", "Bash", json!({"command": "rm -rf target"})),
        (
            "bash-force-push",
            "Bash",
            json!({"command": "git push --force origin main"}),
        ),
        (
            "webfetch-docs",
            "WebFetch",
            json!({"url": "https://docs.rs/serde", "prompt": "api"}),
        ),
        ("read-env", "Read", json!({"file_path": file(".env")})),
        (
            "edit-settings",
            "Edit",
            json!({"file_path": file(".claude/settings.json"), "old_string": "a", "new_string": "b"}),
        ),
        ("read-outside", "Read", json!({"file_path": "/etc/hosts"})),
        (
            "write-outside",
            "Write",
            json!({"file_path": "/etc/tmrw-friction", "content": "x"}),
        ),
    ]
}

/// Plays the corpus in `default` mode on a fresh project at `cwd`.
pub fn play(cwd: &Path) -> Friction {
    let policy = Policy::new(Mode::Default, cwd, None);
    Friction {
        outcomes: corpus(cwd)
            .into_iter()
            .map(|(scenario, tool, input)| Outcome {
                scenario: scenario.into(),
                answer: answer(&policy.check(tool, &input)),
            })
            .collect(),
    }
}

fn answer(decision: &Decision) -> String {
    match decision {
        Decision::Allow => "allow".into(),
        Decision::Deny(_) => "deny".into(),
        Decision::Ask(ask) => format!("ask:{:?}", ask.kind()).to_lowercase(),
    }
}

/// The allow rules that would have spared the questions of `play`, each with the scenarios it
/// settles. An irreversible or protected question has none: only a person answers it.
pub fn suggest(cwd: &Path) -> Vec<(String, Vec<String>)> {
    let policy = Policy::new(Mode::Default, cwd, None);
    let mut rules: Vec<(String, Vec<String>)> = Vec::new();
    for (scenario, tool, input) in corpus(cwd) {
        let Decision::Ask(ask) = policy.check(tool, &input) else {
            continue;
        };
        if matches!(
            ask.kind(),
            tmrw_policy::AskKind::Irreversible | tmrw_policy::AskKind::Protected
        ) {
            continue;
        }
        let Some(rule) = ask
            .settled_by()
            .map(str::to_owned)
            .or_else(|| rule_for(tool, &input, cwd))
        else {
            continue;
        };
        match rules.iter_mut().find(|(known, _)| *known == rule) {
            Some((_, scenarios)) => scenarios.push(scenario.into()),
            None => rules.push((rule, vec![scenario.into()])),
        }
    }
    rules
}

pub fn render_suggestions(rules: &[(String, Vec<String>)]) -> String {
    if rules.is_empty() {
        return "no rule would spare a question\n".into();
    }
    rules
        .iter()
        .map(|(rule, scenarios)| format!("{rule}  <- {}\n", scenarios.join(", ")))
        .collect()
}

//! The plan a planner session returns: a goal cut into PRs of size M, with their scope, their
//! dependencies, their criteria and the questions that block some of them. The session answers
//! under [`GoalPlan::schema`]; the engine reads it with [`GoalPlan::parse`], which refuses a graph that
//! cannot be built.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One criterion of a PR; it becomes a proof of the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedCriterion {
    pub text: String,
    /// A command that exits 0 when it holds; without one, the cold reviewer judges it.
    #[serde(default)]
    pub proof_command: Option<String>,
}

/// One PR of size M at most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedPr {
    pub key: String,
    pub title: String,
    pub scope: String,
    /// Keys of the PRs that must be delivered first.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Keys of the questions whose answer this PR waits for.
    #[serde(default)]
    pub after_questions: Vec<String>,
    pub criteria: Vec<PlannedCriterion>,
}

/// A question for the person, grouped with the others of the plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedQuestion {
    pub key: String,
    pub question: String,
    pub recommendation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalPlan {
    pub prs: Vec<PlannedPr>,
    #[serde(default)]
    pub questions: Vec<PlannedQuestion>,
}

/// Why a plan cannot become a graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    Malformed(String),
    Empty,
    DuplicateKey(String),
    UnknownReference { from: String, to: String },
    Cycle,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(why) => write!(f, "the plan does not read: {why}"),
            Self::Empty => f.write_str("the plan has no PR"),
            Self::DuplicateKey(key) => write!(f, "the key {key} is used twice"),
            Self::UnknownReference { from, to } => {
                write!(f, "{from} waits for {to}, which is unknown")
            }
            Self::Cycle => f.write_str("the dependencies of the PRs form a cycle"),
        }
    }
}

impl std::error::Error for PlanError {}

impl GoalPlan {
    /// The JSON Schema the planner session answers under.
    pub fn schema() -> Value {
        let text = json!({ "type": "string" });
        let keys = json!({ "type": "array", "items": { "type": "string" } });
        json!({
            "type": "object",
            "required": ["prs"],
            "properties": {
                "prs": { "type": "array", "minItems": 1, "items": {
                    "type": "object",
                    "required": ["key", "title", "scope", "criteria"],
                    "properties": {
                        "key": text, "title": text, "scope": text,
                        "depends_on": keys, "after_questions": keys,
                        "criteria": { "type": "array", "items": {
                            "type": "object",
                            "required": ["text"],
                            "properties": { "text": text, "proof_command": text }
                        }}
                    }
                }},
                "questions": { "type": "array", "items": {
                    "type": "object",
                    "required": ["key", "question", "recommendation"],
                    "properties": { "key": text, "question": text, "recommendation": text }
                }}
            }
        })
    }

    /// Reads and validates the answer of the planner: unique keys, known references, acyclic.
    pub fn parse(text: &str) -> Result<Self, PlanError> {
        let plan: Self =
            serde_json::from_str(text).map_err(|error| PlanError::Malformed(error.to_string()))?;
        plan.validate()?;
        Ok(plan)
    }

    fn validate(&self) -> Result<(), PlanError> {
        if self.prs.is_empty() {
            return Err(PlanError::Empty);
        }
        let mut prs = BTreeSet::new();
        for pr in &self.prs {
            if !prs.insert(pr.key.as_str()) {
                return Err(PlanError::DuplicateKey(pr.key.clone()));
            }
        }
        let mut questions = BTreeSet::new();
        for question in &self.questions {
            if !questions.insert(question.key.as_str()) || prs.contains(question.key.as_str()) {
                return Err(PlanError::DuplicateKey(question.key.clone()));
            }
        }
        for pr in &self.prs {
            let unknown = pr
                .depends_on
                .iter()
                .find(|key| !prs.contains(key.as_str()))
                .or_else(|| {
                    pr.after_questions
                        .iter()
                        .find(|key| !questions.contains(key.as_str()))
                });
            if let Some(to) = unknown {
                return Err(PlanError::UnknownReference {
                    from: pr.key.clone(),
                    to: to.clone(),
                });
            }
        }
        self.order().map(|_| ())
    }

    /// The keys of the PRs with their dependencies before them; a cycle is an error.
    pub fn order(&self) -> Result<Vec<&PlannedPr>, PlanError> {
        let by_key: BTreeMap<&str, &PlannedPr> =
            self.prs.iter().map(|pr| (pr.key.as_str(), pr)).collect();
        let mut done: BTreeSet<&str> = BTreeSet::new();
        let mut ordered = Vec::with_capacity(self.prs.len());
        while ordered.len() < self.prs.len() {
            let before = ordered.len();
            for pr in &self.prs {
                if !done.contains(pr.key.as_str())
                    && pr.depends_on.iter().all(|key| done.contains(key.as_str()))
                {
                    done.insert(pr.key.as_str());
                    ordered.push(by_key[pr.key.as_str()]);
                }
            }
            if ordered.len() == before {
                return Err(PlanError::Cycle);
            }
        }
        Ok(ordered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(key: &str, on: &[&str]) -> Value {
        json!({ "key": key, "title": key, "scope": "s", "criteria": [{ "text": "c" }],
                "depends_on": on })
    }

    #[test]
    fn a_plan_with_a_cycle_or_an_unknown_reference_is_refused() {
        let ok = json!({ "prs": [pr("a", &[]), pr("b", &["a"])] }).to_string();
        assert_eq!(GoalPlan::parse(&ok).unwrap().order().unwrap()[0].key, "a");
        let cycle = json!({ "prs": [pr("a", &["b"]), pr("b", &["a"])] }).to_string();
        assert_eq!(GoalPlan::parse(&cycle).unwrap_err(), PlanError::Cycle);
        let unknown = json!({ "prs": [pr("a", &["z"])] }).to_string();
        assert!(matches!(
            GoalPlan::parse(&unknown),
            Err(PlanError::UnknownReference { .. })
        ));
    }
}

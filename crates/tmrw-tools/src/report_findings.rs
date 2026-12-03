//! `ReportFindings`, Claude Code 2.1.330's tool through which a code review hands its findings to
//! the host as a typed list, ranked from the most severe. Name, description and schema are Claude
//! Code's (`specs/report_findings.json`). The tool only checks the list: the core reads it from the
//! call and tells the host ([`Findings::of`]).

use std::sync::OnceLock;

use futures::future::BoxFuture;
use jsonschema::Validator;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_provider::ToolSpec;

use crate::Tool;

const SPEC: &str = include_str!("specs/report_findings.json");

/// What the model reads once its list is taken.
const REPORTED: &str = "Findings reported.";

fn spec() -> &'static Value {
    static PARSED: OnceLock<Value> = OnceLock::new();
    PARSED.get_or_init(|| serde_json::from_str(SPEC).expect("specs/report_findings.json is JSON"))
}

/// The tool, deferred behind `ToolSearch` as in Claude Code.
pub struct ReportFindings {
    validator: Validator,
}

impl ReportFindings {
    pub const NAME: &str = "ReportFindings";

    pub fn new() -> Self {
        Self {
            validator: jsonschema::validator_for(&spec()["input_schema"])
                .expect("the schema of ReportFindings is valid"),
        }
    }
}

impl Default for ReportFindings {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for ReportFindings {
    fn spec(&self) -> ToolSpec {
        let spec = spec();
        ToolSpec {
            defer_loading: false,
            name: Self::NAME.to_owned(),
            description: spec["description"].as_str().unwrap_or_default().to_owned(),
            input_schema: spec["input_schema"].clone(),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let errors = self
                .validator
                .iter_errors(&input)
                .map(|error| {
                    let path = error.instance_path().as_str();
                    let path = if path.is_empty() { "root" } else { path };
                    format!("{path}: {error}")
                })
                .collect::<Vec<_>>();
            match errors.is_empty() {
                true => Ok(REPORTED.to_owned()),
                false => Err(format!("InputValidationError: {}", errors.join(", "))),
            }
        })
    }
}

/// The findings of one review, most severe first, as the model reported them: once per review,
/// and again with an [`FixOutcome`] on each after `--fix`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Findings {
    findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    level: Option<ReviewLevel>,
}

impl Findings {
    /// The list a call of `name` with `input` reports, when it is a `ReportFindings` call whose
    /// input reads as one.
    pub fn of(name: &str, input: &Value) -> Option<Self> {
        (name == ReportFindings::NAME)
            .then(|| Self::deserialize(input).ok())
            .flatten()
    }

    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    /// The effort the review ran at.
    pub fn level(&self) -> Option<ReviewLevel> {
        self.level
    }

    /// The list carries the outcome of a fix: it is the report after `--fix`.
    pub fn after_fix(&self) -> bool {
        self.findings
            .iter()
            .any(|finding| finding.outcome.is_some())
    }
}

/// One finding: where, what, and how it fails.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<i64>,
    summary: String,
    failure_scenario: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    severity: Option<FindingSeverity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    short_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verdict: Option<Verdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<FixOutcome>,
}

impl Finding {
    pub fn file(&self) -> &str {
        &self.file
    }

    /// The line it anchors to, from 1; a line below 1 is none.
    pub fn line(&self) -> Option<u64> {
        self.line
            .and_then(|line| u64::try_from(line).ok())
            .filter(|line| *line > 0)
    }

    /// `file:line`, or the file alone.
    pub fn location(&self) -> String {
        match self.line() {
            Some(line) => format!("{}:{line}", self.file),
            None => self.file.clone(),
        }
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn failure_scenario(&self) -> &str {
        &self.failure_scenario
    }

    pub fn category(&self) -> Option<&str> {
        self.category.as_deref()
    }

    pub fn severity(&self) -> Option<FindingSeverity> {
        self.severity
    }

    /// What a compact list shows: the short summary, or the first line of the summary.
    pub fn label(&self) -> &str {
        self.short_summary
            .as_deref()
            .filter(|short| !short.trim().is_empty())
            .unwrap_or_else(|| self.summary.lines().next().unwrap_or_default())
    }

    pub fn verdict(&self) -> Option<Verdict> {
        self.verdict
    }

    pub fn outcome(&self) -> Option<FixOutcome> {
        self.outcome
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    /// A bug the change adds or makes worse.
    Important,
    /// A bug that was there before the change.
    PreExisting,
    Nit,
}

impl FindingSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Important => "important",
            Self::PreExisting => "pre-existing",
            Self::Nit => "nit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Verdict {
    Confirmed,
    Plausible,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Plausible => "plausible",
        }
    }
}

/// What became of a finding once fixes were applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixOutcome {
    Fixed,
    Skipped,
    NoChangeNeeded,
}

impl FixOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Skipped => "skipped",
            Self::NoChangeNeeded => "no change needed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewLevel {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReviewLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn input() -> Value {
        json!({
            "findings": [{
                "file": "src/a.rs",
                "line": 12,
                "summary": "Off by one",
                "failure_scenario": "len 0 → panic",
                "severity": "important",
                "verdict": "CONFIRMED",
            }],
            "level": "high",
        })
    }

    #[tokio::test]
    async fn a_list_is_taken_and_read_back() {
        let tool = ReportFindings::new();
        assert_eq!(tool.call(input()).await.unwrap(), REPORTED);
        let findings = Findings::of(ReportFindings::NAME, &input()).unwrap();
        let first = &findings.findings()[0];
        assert_eq!(first.location(), "src/a.rs:12");
        assert_eq!(first.severity(), Some(FindingSeverity::Important));
        assert_eq!(first.label(), "Off by one");
        assert_eq!(findings.level(), Some(ReviewLevel::High));
        assert!(!findings.after_fix());
        assert!(Findings::of("Other", &input()).is_none());
    }

    #[tokio::test]
    async fn a_list_off_the_schema_is_refused() {
        let error = ReportFindings::new()
            .call(json!({ "findings": [{ "file": "a" }] }))
            .await
            .unwrap_err();
        assert!(error.starts_with("InputValidationError: "), "{error}");
    }
}

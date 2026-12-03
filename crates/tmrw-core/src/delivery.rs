//! The cold reviewers before delivery (`tomorrow.role`, spec 3): when the main conversation ends
//! a turn that did work, the agents of role `reviewer` (then `security`) judge the diff in a fresh
//! context. A `VERDICT: block`, or a report that opens on no verdict, sends the model back to work
//! with the report.

use std::sync::Weak;

use tmrw_tools::{APPROVER, CALLER, Caller, Steering};

use crate::agent::Session;

/// How many times in a row reviewers may send the model back before the turn ends anyway.
const ROUNDS: u32 = 3;

const TASK: &str = "Review the change made in this repository since its base: the diff from the \
merge-base with the target branch (`git diff $(git merge-base HEAD origin/main)`, plus untracked \
files). You know nothing of how it was made. Your final report starts with one line, \
`VERDICT: ok` or `VERDICT: block`, followed by the findings.";

/// Whether a report opens on `VERDICT: ok`.
fn approves(report: &str) -> bool {
    report
        .lines()
        .find(|line| !line.trim().is_empty())
        .and_then(|line| line.trim().strip_prefix("VERDICT:"))
        .is_some_and(|word| word.trim().eq_ignore_ascii_case("ok"))
}

impl Session {
    /// The reports that block delivery, `None` when every judge approves or none applies.
    pub(crate) async fn cold_review(&mut self, worked: bool) -> Option<String> {
        if self.depth > 0 || !worked {
            self.reviews = 0;
            return None;
        }
        let forker = self.forker.as_ref().and_then(Weak::upgrade)?;
        let judges = forker.judges();
        if judges.is_empty() {
            return None;
        }
        if self.reviews >= ROUNDS {
            self.reviews = 0;
            return None;
        }
        let mut blocking = Vec::new();
        for judge in judges {
            let caller = Caller {
                session: self.caller.0.clone(),
                model: self.caller.1.clone(),
                depth: self.depth,
                call: format!("delivery-{judge}").into(),
                prompt_id: self.hooks.prompt_id().cloned(),
                effort: self.effort.in_force(),
                agent_type: self.hooks.agent_type().map(Into::into),
            };
            let run = CALLER.scope(
                caller,
                forker.fork(
                    &judge,
                    "Review before delivery",
                    TASK.into(),
                    Steering::default(),
                ),
            );
            let report = match &self.approver {
                Some(approver) => APPROVER.scope(approver.clone(), run).await,
                None => run.await,
            };
            match report {
                Ok(report) if approves(&report) => {}
                Ok(report) => blocking.push(format!("The `{judge}` agent reported:\n{report}")),
                Err(error) => blocking.push(format!("The `{judge}` agent failed: {error}")),
            }
        }
        if blocking.is_empty() {
            self.reviews = 0;
            return None;
        }
        self.reviews += 1;
        Some(format!(
            "Before delivery, cold reviewers blocked the change. Fix what they found, then finish.\n\n{}",
            blocking.join("\n\n")
        ))
    }
}

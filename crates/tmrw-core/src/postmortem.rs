//! The post-mortem of a PR (decision P44-MEMOIRE): the issue of each step is logged as a failure
//! motif, and at the end of the PR a motif that came back twice or more is written to the auto
//! memory of the project, once, with its secrets masked. Each write is told to the journal.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use tmrw_context::{AutoMemory, INDEX};
use tmrw_hooks::{Judge, Judgement};

use crate::{Journal, SessionId};

use crate::masking::mask;
use crate::route::StepEnd;

/// How many times a motif must come back to be worth a memory.
const REPEATS: u32 = 2;

/// What went wrong in a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Failure {
    Interrupted,
    Error,
    Cancelled,
    ProofsFailed,
    ReviewerBlocked,
    Escalated,
    Stagnated,
}

impl Failure {
    pub fn as_str(self) -> &'static str {
        match self {
            Failure::Interrupted => "interrupted",
            Failure::Error => "error",
            Failure::Cancelled => "cancelled",
            Failure::ProofsFailed => "proofs-failed",
            Failure::ReviewerBlocked => "reviewer-blocked",
            Failure::Escalated => "escalated",
            Failure::Stagnated => "stagnated",
        }
    }

    /// The failure a step end stands for; a step that ended done, or was rewound, has none.
    pub fn of_end(end: StepEnd) -> Option<Self> {
        match end {
            StepEnd::Interrupted => Some(Failure::Interrupted),
            StepEnd::Error => Some(Failure::Error),
            StepEnd::Cancelled => Some(Failure::Cancelled),
            StepEnd::ProofsFailed => Some(Failure::ProofsFailed),
            StepEnd::Done | StepEnd::Rewound => None,
        }
    }
}

/// A failure motif that came back, ready for the small model to word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Motif {
    pub failure: Failure,
    pub detail: String,
    pub times: u32,
}

/// The failures of one PR, and the memory they are written to at its end.
#[derive(Debug)]
pub struct Postmortem {
    memory: AutoMemory,
    seen: HashMap<(Failure, String), u32>,
}

impl Postmortem {
    pub fn new(memory: AutoMemory) -> Self {
        Self {
            memory,
            seen: HashMap::new(),
        }
    }

    /// Logs one failure of a step; `detail` is what sets the motif apart (the proof that failed,
    /// the tool that looped), the same words each time it comes back.
    pub fn record(&mut self, failure: Failure, detail: &str) {
        *self
            .seen
            .entry((failure, detail.trim().to_owned()))
            .or_default() += 1;
    }

    /// The motifs that came back at least twice, most frequent first.
    pub fn repeated(&self) -> Vec<Motif> {
        let mut motifs: Vec<Motif> = self
            .seen
            .iter()
            .filter(|(_, times)| **times >= REPEATS)
            .map(|((failure, detail), times)| Motif {
                failure: *failure,
                detail: detail.clone(),
                times: *times,
            })
            .collect();
        motifs.sort_by(|a, b| b.times.cmp(&a.times).then_with(|| a.detail.cmp(&b.detail)));
        motifs
    }

    /// What the small model is asked at the end of the PR: word each motif as a lesson.
    pub fn prompt(&self) -> Option<String> {
        let motifs = self.repeated();
        if motifs.is_empty() {
            return None;
        }
        let list = motifs
            .iter()
            .map(|m| format!("- {} x{}: {}", m.failure.as_str(), m.times, m.detail))
            .collect::<Vec<_>>()
            .join("\n");
        Some(format!(
            "These failures came back during this PR. For each, write one short lesson that would \
             avoid it next time (what to do, why), nothing the code already says. Answer one line \
             per failure, in the same order, with no numbering:\n{list}"
        ))
    }

    /// Words the repeated motifs with the small model and writes each lesson; every file written
    /// is told to the journal. Nothing happens when no motif came back or the model fails.
    pub async fn conclude(&self, judge: &dyn Judge, session: &SessionId, journal: &dyn Journal) {
        let Some(prompt) = self.prompt() else {
            return;
        };
        let asking = judge.judge(Judgement {
            system: "You write lessons for the memory of a coding assistant.".into(),
            prompt,
            model: Some("haiku".into()),
            investigate: false,
            jev: false,
            session: session.0.clone(),
            transcript: None,
            transcript_path: String::new(),
        });
        let Ok(answer) = asking.await else {
            return;
        };
        let lessons = answer
            .lines()
            .map(|line| line.trim().trim_start_matches(['-', '*']).trim())
            .filter(|line| !line.is_empty());
        for (motif, lesson) in self.repeated().iter().zip(lessons) {
            if let Ok(Some(path)) = self.write(motif, lesson) {
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                let label = format!("{}: {}", motif.failure.as_str(), motif.detail);
                journal.memory_written(session, &file, &label).await;
            }
        }
    }

    /// Writes `lesson` for `motif` in the memory folder: one file per motif, its index line
    /// added once. A motif already written is not written again. Secrets are masked first.
    /// Returns the file written, `None` when the motif already had one.
    ///
    /// # Errors
    /// The folder or its index cannot be written.
    pub fn write(&self, motif: &Motif, lesson: &str) -> io::Result<Option<PathBuf>> {
        let name = format!(
            "postmortem-{}-{:016x}.md",
            motif.failure.as_str(),
            fnv(&motif.detail)
        );
        let path = self.memory.dir().join(&name);
        if path.exists() {
            return Ok(None);
        }
        let mut lesson = lesson.trim().to_owned();
        let mut detail = motif.detail.clone();
        mask(&mut lesson);
        mask(&mut detail);
        let title = format!("Recurring failure: {}", motif.failure.as_str());
        std::fs::write(
            &path,
            format!(
                "---\nname: {title}\ndescription: {detail}\ntype: feedback\n---\n\n{lesson}\n\nSeen {} times in one PR.\n",
                motif.times
            ),
        )?;
        let index = self.memory.dir().join(INDEX);
        let mut text = std::fs::read_to_string(&index).unwrap_or_default();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let hook: String = detail.chars().take(100).collect();
        text.push_str(&format!("- [{title}]({name}) — {hook}\n"));
        std::fs::write(index, text)?;
        Ok(Some(path))
    }
}

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

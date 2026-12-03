//! The detector of stagnation of a session (decision « stagnation » of the P3-6 framing): a
//! deterministic watch over the steps of the model, a step being one of its messages that calls
//! tools. Two signals: the same call (tool, normalized arguments, same result) made again and
//! again, and steps in a row that change nothing useful (no file edited, no proof turned green).
//! At a threshold the session tells the model to replan, once, and the count starts over.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tmrw_provider::ContentBlock;

/// The tools whose successful call changes the worktree.
const EDITING_TOOLS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// The reminder the model gets when it is stuck, as a system message cleared after one step.
const REPLAN: &str = "You appear to be stuck: {why}. Stop repeating what has not worked. Step \
                      back, rewrite your plan or your todo list (TodoWrite) with a different \
                      approach, then go on with it.";

/// When the detector speaks (`stagnation` in `tmrw.jsonc`, recalibrated on the bench).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagnationThresholds {
    /// Identical calls, with the same result, that make a loop.
    pub repeats: u32,
    /// Steps in a row without a useful change.
    pub idle_steps: u32,
}

impl Default for StagnationThresholds {
    fn default() -> Self {
        Self {
            repeats: 3,
            idle_steps: 8,
        }
    }
}

/// What made a session stuck.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "signal", rename_all = "snake_case")]
pub enum StagnationSignal {
    /// `tool` was called with the same arguments and got the same result, `steps` times.
    RepeatedCalls { tool: String },
    /// `steps` steps in a row changed no file and turned no proof green.
    NoProgress,
    /// The same command failed again and again, whatever it printed: the tests stay red.
    TestsFailing,
    /// The edits of the model were refused or cancelled, again and again.
    EditsUndone,
}

/// A threshold reached: what the journal keeps and the host shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stuck {
    #[serde(flatten)]
    pub signal: StagnationSignal,
    pub steps: u32,
}

impl Stuck {
    /// Why the session is stuck, in a few words: what the host shows after `stuck: `.
    pub fn reason(&self) -> String {
        match &self.signal {
            StagnationSignal::RepeatedCalls { tool } => {
                format!("{tool} called {} times with the same result", self.steps)
            }
            StagnationSignal::NoProgress => {
                format!("{} steps without a change", self.steps)
            }
            StagnationSignal::TestsFailing => {
                format!("the same command failed {} times", self.steps)
            }
            StagnationSignal::EditsUndone => {
                format!("{} edits refused or cancelled in a row", self.steps)
            }
        }
    }

    /// What the model is told.
    pub(crate) fn reminder(&self) -> String {
        REPLAN.replace("{why}", &self.reason())
    }
}

/// The calls of the step in progress, by id, until their results come.
struct Pending {
    tool: String,
    arguments: String,
}

/// The watch of one session.
pub(crate) struct Stagnation {
    thresholds: StagnationThresholds,
    pending: HashMap<String, Pending>,
    /// How many times each (tool, arguments, result) came since the count started over.
    repeats: HashMap<u64, u32>,
    /// Steps in a row without a useful change.
    idle: u32,
    /// The Bash commands whose last run failed: one that passes again is a proof turned green.
    failing: HashMap<String, u32>,
    /// Edits in a row that failed.
    undone: u32,
}

impl Stagnation {
    pub(crate) fn new(thresholds: StagnationThresholds) -> Self {
        Self {
            thresholds,
            pending: HashMap::new(),
            repeats: HashMap::new(),
            idle: 0,
            failing: HashMap::new(),
            undone: 0,
        }
    }

    /// A prompt of the person starts the count over.
    pub(crate) fn prompted(&mut self) {
        self.pending.clear();
        self.repeats.clear();
        self.idle = 0;
        self.undone = 0;
    }

    /// The model calls `tool` with `input`, as the call `id`.
    pub(crate) fn called(&mut self, id: &str, tool: &str, input: &Value) {
        self.pending.insert(
            id.to_owned(),
            Pending {
                tool: tool.to_owned(),
                arguments: normalized(input),
            },
        );
    }

    /// The results of the calls of the step: the threshold it reaches, if any. Reaching one
    /// starts the count over.
    pub(crate) fn answered(&mut self, results: &[ContentBlock]) -> Option<Stuck> {
        let mut progress = false;
        let mut looped: Option<(String, u32)> = None;
        let mut red: Option<u32> = None;
        let mut refused = false;
        for block in results {
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } = block
            else {
                continue;
            };
            let Some(call) = self.pending.remove(tool_use_id) else {
                continue;
            };
            if EDITING_TOOLS.contains(&call.tool.as_str()) {
                match is_error {
                    true => refused = true,
                    false => {
                        progress = true;
                        self.undone = 0;
                    }
                }
            }
            if call.tool == "Bash" {
                match is_error {
                    true => {
                        let failures = self.failing.entry(call.arguments.clone()).or_default();
                        *failures += 1;
                        red = red.max(Some(*failures));
                    }
                    false => progress |= self.failing.remove(&call.arguments).is_some(),
                }
            }
            let mut hasher = DefaultHasher::new();
            call.tool.hash(&mut hasher);
            call.arguments.hash(&mut hasher);
            serde_json::to_string(content)
                .unwrap_or_default()
                .hash(&mut hasher);
            is_error.hash(&mut hasher);
            let count = self.repeats.entry(hasher.finish()).or_default();
            *count += 1;
            if *count >= self.thresholds.repeats
                && looped.as_ref().is_none_or(|(_, most)| *count > *most)
            {
                looped = Some((call.tool, *count));
            }
        }
        self.pending.clear();
        if refused {
            self.undone += 1;
        }
        if progress {
            self.repeats.clear();
            self.idle = 0;
            return None;
        }
        self.idle += 1;
        let stuck = match looped {
            Some((tool, steps)) => Stuck {
                signal: StagnationSignal::RepeatedCalls { tool },
                steps,
            },
            None if red.is_some_and(|failures| failures >= self.thresholds.repeats) => Stuck {
                signal: StagnationSignal::TestsFailing,
                steps: red.unwrap_or_default(),
            },
            None if self.undone >= self.thresholds.repeats => Stuck {
                signal: StagnationSignal::EditsUndone,
                steps: self.undone,
            },
            None if self.idle >= self.thresholds.idle_steps => Stuck {
                signal: StagnationSignal::NoProgress,
                steps: self.idle,
            },
            None => return None,
        };
        self.repeats.clear();
        self.idle = 0;
        self.undone = 0;
        self.failing.clear();
        Some(stuck)
    }
}

/// The arguments of a call, the same whatever the order of their keys and the spaces around
/// their strings.
fn normalized(input: &Value) -> String {
    fn canonical(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys = map.keys().collect::<Vec<_>>();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key.clone(), canonical(&map[key])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
            Value::String(text) => Value::String(text.trim().to_owned()),
            other => other.clone(),
        }
    }
    canonical(input).to_string()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tmrw_provider::ToolContent;

    use super::*;

    fn result(id: &str, text: &str, is_error: bool) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.to_owned(),
            content: ToolContent::Text(text.to_owned()),
            is_error,
        }
    }

    #[test]
    fn the_same_call_with_the_same_result_three_times_is_a_loop() {
        let mut watch = Stagnation::new(StagnationThresholds::default());
        for (step, id) in ["a", "b"].iter().enumerate() {
            watch.called(
                id,
                "Bash",
                &json!({ "command": "cargo test", "timeout": step }),
            );
            assert_eq!(watch.answered(&[result(id, "1 failed", true)]), None);
        }
        watch.called("c", "Grep", &json!({ "pattern": "x" }));
        assert_eq!(watch.answered(&[result("c", "none", false)]), None);
        watch.called(
            "d",
            "Bash",
            &json!({ "timeout": 1, "command": " cargo test " }),
        );
        assert_eq!(watch.answered(&[result("d", "1 failed", true)]), None);
        watch.called(
            "e",
            "Bash",
            &json!({ "command": "cargo test", "timeout": 1 }),
        );
        let stuck = watch.answered(&[result("e", "1 failed", true)]).unwrap();
        assert_eq!(
            stuck.signal,
            StagnationSignal::RepeatedCalls {
                tool: "Bash".into()
            }
        );
        assert_eq!(stuck.steps, 3);
        assert_eq!(stuck.reason(), "Bash called 3 times with the same result");
    }

    #[test]
    fn steps_without_a_change_reach_the_threshold_and_an_edit_starts_over() {
        let mut watch = Stagnation::new(StagnationThresholds::default());
        let read = |watch: &mut Stagnation, n: u32| {
            let id = format!("r{n}");
            watch.called(&id, "Read", &json!({ "file_path": format!("/f{n}") }));
            watch.answered(&[result(&id, &format!("text {n}"), false)])
        };
        for n in 0..7 {
            assert_eq!(read(&mut watch, n), None);
        }
        watch.called("w", "Edit", &json!({ "file_path": "/f" }));
        assert_eq!(watch.answered(&[result("w", "ok", false)]), None);
        for n in 10..17 {
            assert_eq!(read(&mut watch, n), None);
        }
        let stuck = read(&mut watch, 17).unwrap();
        assert_eq!(stuck.signal, StagnationSignal::NoProgress);
        assert_eq!(stuck.steps, 8);
        assert_eq!(read(&mut watch, 18), None);
    }

    #[test]
    fn a_failing_command_that_passes_again_is_progress() {
        let mut watch = Stagnation::new(StagnationThresholds {
            repeats: 3,
            idle_steps: 2,
        });
        watch.called("a", "Bash", &json!({ "command": "cargo test" }));
        assert_eq!(watch.answered(&[result("a", "failed", true)]), None);
        watch.called("b", "Bash", &json!({ "command": "cargo test" }));
        assert_eq!(watch.answered(&[result("b", "ok", false)]), None);
    }
}

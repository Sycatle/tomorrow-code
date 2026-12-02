//! What the session tells the model after each step: the reminders of plan mode, those of the
//! instruction files, then the names of the deferred tools that have joined.

use std::path::PathBuf;

use serde_json::Value;
use tmrw_context::{Changes, Nested};
use tmrw_core::{Recalled, Reminders, Step};
use tmrw_provider::ContentBlock;
use tmrw_tools::DeferredAnnouncer;

/// The instruction files the session meets as it runs: those under the files the model reads or
/// writes, and the changes to those of the context message, told after the next prompt.
pub struct InstructionReminders {
    nested: Nested,
    changes: Changes,
    /// The files the calls of the last message touch, by call.
    calls: Vec<(String, PathBuf)>,
    /// The files the calls that succeeded touched, not told yet.
    touched: Vec<PathBuf>,
}

impl InstructionReminders {
    /// The reminders of a conversation whose past is `past`: what it delivered is not delivered
    /// again.
    pub fn new(mut nested: Nested, changes: Changes, past: &[Recalled]) -> Self {
        for recalled in past {
            if let Recalled::Notice(text) = recalled {
                nested.recall(text);
            }
        }
        Self {
            nested,
            changes,
            calls: Vec::new(),
            touched: Vec::new(),
        }
    }
}

impl Reminders for InstructionReminders {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        let mut parts = Vec::new();
        if let Step::Prompt(_) = step {
            parts.extend(self.changes.check());
        }
        for file in std::mem::take(&mut self.touched) {
            parts.extend(self.nested.read(&file));
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    fn called(&mut self, id: &str, tool: &str, input: &Value) {
        let key = match tool {
            "Read" | "Edit" | "Write" | "MultiEdit" => "file_path",
            "NotebookEdit" => "notebook_path",
            _ => return,
        };
        if let Some(path) = input.get(key).and_then(Value::as_str) {
            self.calls.push((id.to_owned(), PathBuf::from(path)));
        }
    }

    fn answered(&mut self, results: &[ContentBlock]) {
        for (id, path) in std::mem::take(&mut self.calls) {
            let succeeded = results.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { tool_use_id, is_error: false, .. }
                    if **tool_use_id == *id)
            });
            if succeeded {
                self.touched.push(path);
            }
        }
    }
}

/// The deferred tools the model can load with `ToolSearch`, named as they join, after a prompt
/// or the results of a call.
pub struct DeferredReminders(DeferredAnnouncer);

impl DeferredReminders {
    /// The reminders of a conversation whose past is `past`: a tool it was told of is not told
    /// again.
    pub fn new(mut announcer: DeferredAnnouncer, past: &[Recalled]) -> Self {
        for recalled in past {
            if let Recalled::Notice(text) = recalled {
                announcer.recall(text);
            }
        }
        Self(announcer)
    }
}

impl Reminders for DeferredReminders {
    fn after(&mut self, _step: Step<'_>) -> Option<String> {
        self.0.news()
    }
}

/// Reminders one after the other, in one system message.
pub struct Chained(pub Vec<Box<dyn Reminders>>);

impl Reminders for Chained {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        let parts = self
            .0
            .iter_mut()
            .filter_map(|reminders| reminders.after(step))
            .collect::<Vec<_>>();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    fn called(&mut self, id: &str, tool: &str, input: &Value) {
        for reminders in &mut self.0 {
            reminders.called(id, tool, input);
        }
    }

    fn answered(&mut self, results: &[ContentBlock]) {
        for reminders in &mut self.0 {
            reminders.answered(results);
        }
    }
}

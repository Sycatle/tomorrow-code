//! The tool calls a script started, for the report written when it is stopped.

use serde_json::Value;

/// How many calls the report lists one by one, the rest counted by state.
const LISTED: usize = 20;
/// The longest result quoted in the report.
const VALUE_CHARS: usize = 2_000;

#[derive(Debug, Clone)]
enum State {
    Running,
    Finished(Value),
    Failed(String),
    Declined,
}

#[derive(Debug, Clone)]
struct Call {
    tool: String,
    state: State,
}

#[derive(Debug, Default)]
pub(crate) struct CallLog(Vec<Call>);

impl CallLog {
    pub(crate) fn start(&mut self, tool: &str) -> usize {
        self.0.push(Call {
            tool: tool.to_owned(),
            state: State::Running,
        });
        self.0.len() - 1
    }

    pub(crate) fn finish(&mut self, index: usize, value: &Value) {
        self.set(index, State::Finished(value.clone()));
    }

    pub(crate) fn fail(&mut self, index: usize, error: &str) {
        self.set(index, State::Failed(error.to_owned()));
    }

    pub(crate) fn decline(&mut self, index: usize) {
        self.set(index, State::Declined);
    }

    pub(crate) fn tool(&self, index: usize) -> &str {
        self.0.get(index).map_or("", |call| call.tool.as_str())
    }

    fn set(&mut self, index: usize, state: State) {
        if let Some(call) = self.0.get_mut(index) {
            call.state = state;
        }
    }

    /// Each call's state at the stop, in Claude Code 2.1.330's words.
    pub(crate) fn report(&self) -> String {
        if self.0.is_empty() {
            return "The script had not started any tool calls.".to_owned();
        }
        let mut lines = vec!["Tool calls the script started, in order:".to_owned()];
        for (index, call) in self.0.iter().take(LISTED).enumerate() {
            lines.push(format!(
                "{}. {}{}",
                index + 1,
                call.tool,
                Self::describe(&call.state)
            ));
        }
        let rest = &self.0[self.0.len().min(LISTED)..];
        if rest.is_empty() {
            lines.push("That is every tool call the script started.".to_owned());
        } else {
            lines.push(Self::count(rest));
        }
        lines.join("\n")
    }

    fn describe(state: &State) -> String {
        match state {
            State::Running => " was still running when the script stopped. The script got no result, and the call \
                               may have run in part or in full."
                .to_owned(),
            State::Declined => " did not run. The user declined it.".to_owned(),
            State::Failed(error) if error.is_empty() => " failed with no error message.".to_owned(),
            State::Failed(error) => format!(" failed with this error:\n{error}"),
            State::Finished(value) => {
                let text = match value {
                    Value::String(text) => text.clone(),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                let length = text.chars().count();
                if text.is_empty() {
                    " finished. Its result is empty.".to_owned()
                } else if length > VALUE_CHARS {
                    format!(" finished. Its result ({length} characters) is not shown, to keep this report short.")
                } else {
                    format!(" finished. It returned:\n{text}")
                }
            }
        }
    }

    fn count(rest: &[Call]) -> String {
        let head = match rest.len() {
            1 => "1 more tool call is not listed: ".to_owned(),
            n => format!("{n} more tool calls are not listed: "),
        };
        let mut groups: Vec<(&str, usize)> = Vec::new();
        for call in rest {
            let key = match call.state {
                State::Running => "running",
                State::Declined => "declined",
                State::Failed(_) => "failed",
                State::Finished(_) => "finished",
            };
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, n)) => *n += 1,
                None => groups.push((key, 1)),
            }
        }
        let parts: Vec<String> = groups
            .into_iter()
            .map(|(key, n)| {
                let verb = match (key, n) {
                    ("running", 1) => "was still running",
                    ("running", _) => "were still running",
                    ("declined", 1) => "was declined",
                    ("declined", _) => "were declined",
                    (other, _) => other,
                };
                format!("{n} {verb}")
            })
            .collect();
        format!("{head}{}.", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reports_each_call_state() {
        assert_eq!(
            CallLog::default().report(),
            "The script had not started any tool calls."
        );
        let mut log = CallLog::default();
        let read = log.start("Read");
        log.finish(read, &json!("abc"));
        let bash = log.start("Bash");
        log.decline(bash);
        log.start("Grep");
        let report = log.report();
        assert!(report.starts_with(
            "Tool calls the script started, in order:\n1. Read finished. It returned:\nabc\n"
        ));
        assert!(report.contains("2. Bash did not run. The user declined it."));
        assert!(report.contains("3. Grep was still running when the script stopped."));
        assert!(report.ends_with("That is every tool call the script started."));
    }
}

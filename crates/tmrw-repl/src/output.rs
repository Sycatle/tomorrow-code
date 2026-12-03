use serde_json::{Map, Value, json};

/// Why a script stopped before its end, in Claude Code's `stoppedBy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoppedBy {
    /// Esc, or a Stop from another client.
    User,
    /// A No on one of its permission prompts.
    Refusal,
}

impl StoppedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Refusal => "refusal",
        }
    }
}

/// What a script came to, with the fields of Claude Code 2.1.330's REPL output.
#[derive(Debug, Clone, Default)]
pub struct EvalOutput {
    code: String,
    result: Option<String>,
    stdout: String,
    stderr: String,
    error: Option<String>,
    stopped_by: Option<StoppedBy>,
}

impl EvalOutput {
    pub(crate) fn new(code: &str, stdout: String, stderr: String) -> Self {
        Self {
            code: code.to_owned(),
            stdout,
            stderr,
            ..Self::default()
        }
    }

    pub(crate) fn returned(mut self, result: Option<String>) -> Self {
        self.result = result;
        self
    }

    pub(crate) fn failed(mut self, error: String) -> Self {
        self.error = Some(error);
        self
    }

    pub(crate) fn stopped(mut self, by: StoppedBy, error: String) -> Self {
        self.stopped_by = Some(by);
        self.error = Some(error);
        self
    }

    /// The code that was executed.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The last expression's value, as text (JSON for anything but a string).
    pub fn result(&self) -> Option<&str> {
        self.result.as_deref()
    }

    /// What the script logged with `self.log` (or `console.log`).
    pub fn stdout(&self) -> &str {
        &self.stdout
    }

    /// What the script wrote with `console.error` or `console.warn`.
    pub fn stderr(&self) -> &str {
        &self.stderr
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn stopped_by(&self) -> Option<StoppedBy> {
        self.stopped_by
    }

    /// The tool's output object: `code`, `result`, `stdout`, `stderr`, `error`, `stoppedBy`.
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("code".into(), json!(self.code));
        object.insert(
            "result".into(),
            self.result.as_ref().map_or(Value::Null, |r| json!(r)),
        );
        object.insert("stdout".into(), json!(self.stdout));
        object.insert("stderr".into(), json!(self.stderr));
        if let Some(error) = &self.error {
            object.insert("error".into(), json!(error));
        }
        if let Some(by) = self.stopped_by {
            object.insert("stoppedBy".into(), json!(by.as_str()));
        }
        Value::Object(object)
    }
}

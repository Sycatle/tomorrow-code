//! The diagnostics the servers publish, held until the model is told of them, as Claude Code
//! 2.1.330 does: those already told of a file are not told again until it is edited, at most 10
//! by file and 30 in all, the most severe first, in a `<new-diagnostics>` block.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, PoisonError};

use serde_json::Value;

use super::uri;

/// The diagnostics told of a file, at most, at once.
const PER_FILE: usize = 10;
/// The diagnostics told of all the files, at most, at once.
const IN_ALL: usize = 30;
/// The files whose told diagnostics are remembered; the oldest is forgotten past this.
const REMEMBERED_FILES: usize = 500;
/// The text past this many UTF-16 units is cut, as Claude Code cuts it.
const MAX_TEXT: usize = 4000;
const TRUNCATED: &str = "\u{2026}[truncated]";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Severity {
    Error,
    Warning,
    Info,
    Hint,
}

impl Severity {
    /// The LSP number of a severity; one that names none, or an unknown one, is an error.
    fn from_lsp(value: &Value) -> Self {
        match value.as_u64() {
            Some(2) => Self::Warning,
            Some(3) => Self::Info,
            Some(4) => Self::Hint,
            _ => Self::Error,
        }
    }

    /// Claude Code's figure: its plainer one under `TERM=linux`, the console's font.
    fn symbol(self, plain: bool) -> char {
        match (self, plain) {
            (Self::Error, false) => '\u{2718}',
            (Self::Error, true) => '\u{D7}',
            (Self::Warning, false) => '\u{26A0}',
            (Self::Warning, true) => '\u{203C}',
            (Self::Info, false) => '\u{2139}',
            (Self::Info, true) => 'i',
            (Self::Hint, false) => '\u{2605}',
            (Self::Hint, true) => '\u{2736}',
        }
    }
}

/// One problem a server found, 0-based as LSP counts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Diagnostic {
    message: String,
    severity: Severity,
    start: (u64, u64),
    end: (u64, u64),
    code: Option<String>,
    source: Option<String>,
}

impl Diagnostic {
    /// `None` for a diagnostic without a message or a start.
    fn from_lsp(value: &Value) -> Option<Self> {
        let position = |at: &Value| Some((at["line"].as_u64()?, at["character"].as_u64()?));
        let start = position(&value["range"]["start"])?;
        let text = |field: &str| match &value[field] {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        };
        Some(Self {
            message: value["message"].as_str()?.to_owned(),
            severity: Severity::from_lsp(&value["severity"]),
            start,
            end: position(&value["range"]["end"]).unwrap_or(start),
            code: text("code"),
            source: value["source"]
                .as_str()
                .filter(|source| !source.is_empty())
                .map(str::to_owned),
        })
    }

    fn line(&self) -> String {
        let mut line = format!(
            "  {} [Line {}:{}] {}",
            self.severity
                .symbol(std::env::var_os("TERM").is_some_and(|term| term == "linux")),
            self.start.0 + 1,
            self.start.1 + 1,
            self.message
        );
        if let Some(code) = &self.code {
            line.push_str(&format!(" [{code}]"));
        }
        if let Some(source) = &self.source {
            line.push_str(&format!(" ({source})"));
        }
        line
    }
}

/// The diagnostics of one file, by its path.
#[derive(Debug, Clone, PartialEq)]
struct FileDiagnostics {
    path: String,
    diagnostics: Vec<Diagnostic>,
}

/// What the servers published and the model was not told yet, and what it was told of each
/// file. Shared by the servers, which publish, and the session, which tells.
#[derive(Default)]
pub(super) struct Diagnostics(Mutex<State>);

#[derive(Default)]
struct State {
    pending: Vec<FileDiagnostics>,
    /// What was told of each file, the least recently told file first.
    told: VecDeque<(String, HashSet<Diagnostic>)>,
}

impl Diagnostics {
    /// Takes a `textDocument/publishDiagnostics` of a server: `version_of` gives the version of
    /// the document the server has, and a publication for an older one is dropped, as is one
    /// that holds no diagnostic.
    pub(super) fn publish(&self, params: &Value, version_of: impl Fn(&str) -> Option<i64>) {
        let Some(uri) = params["uri"].as_str() else {
            return;
        };
        if let (Some(published), Some(current)) = (params["version"].as_i64(), version_of(uri))
            && published < current
        {
            return;
        }
        let diagnostics = params["diagnostics"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(Diagnostic::from_lsp)
            .collect::<Vec<_>>();
        if diagnostics.is_empty() {
            return;
        }
        let path = match uri.starts_with("file://") {
            true => uri::to_path(uri),
            false => uri.to_owned(),
        };
        self.lock()
            .pending
            .push(FileDiagnostics { path, diagnostics });
    }

    /// The file at `path` was edited: what was told of it may be told again, and what was
    /// published of it before is dropped.
    pub(super) fn edited(&self, path: &str) {
        let mut state = self.lock();
        state.told.retain(|(told, _)| told != path);
        state.pending.retain(|file| file.path != path);
    }

    /// What the model was not told yet, as Claude Code tells it; `None` when nothing is new.
    pub(super) fn take(&self) -> Option<String> {
        let files = self.lock().take();
        (!files.is_empty()).then(|| render(&files))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn take(&mut self) -> Vec<FileDiagnostics> {
        let mut files: Vec<FileDiagnostics> = Vec::new();
        let mut seen: HashMap<String, HashSet<Diagnostic>> = HashMap::new();
        for published in std::mem::take(&mut self.pending) {
            let told = self.told_of(&published.path);
            let seen = seen.entry(published.path.clone()).or_default();
            let index = match files.iter().position(|file| file.path == published.path) {
                Some(index) => index,
                None => {
                    files.push(FileDiagnostics {
                        path: published.path.clone(),
                        diagnostics: Vec::new(),
                    });
                    files.len() - 1
                }
            };
            for diagnostic in published.diagnostics {
                if told.is_some_and(|told| told.contains(&diagnostic))
                    || !seen.insert(diagnostic.clone())
                {
                    continue;
                }
                files[index].diagnostics.push(diagnostic);
            }
        }
        let mut left = IN_ALL;
        for file in &mut files {
            file.diagnostics
                .sort_by_key(|diagnostic| diagnostic.severity);
            file.diagnostics.truncate(PER_FILE.min(left));
            left -= file.diagnostics.len();
        }
        files.retain(|file| !file.diagnostics.is_empty());
        for file in &files {
            self.remember(&file.path, &file.diagnostics);
        }
        files
    }

    fn told_of(&self, path: &str) -> Option<&HashSet<Diagnostic>> {
        self.told
            .iter()
            .find(|(told, _)| told == path)
            .map(|(_, diagnostics)| diagnostics)
    }

    fn remember(&mut self, path: &str, diagnostics: &[Diagnostic]) {
        let mut told = match self.told.iter().position(|(told, _)| told == path) {
            Some(at) => self
                .told
                .remove(at)
                .map(|(_, told)| told)
                .unwrap_or_default(),
            None => HashSet::new(),
        };
        told.extend(diagnostics.iter().cloned());
        self.told.push_back((path.to_owned(), told));
        while self.told.len() > REMEMBERED_FILES {
            self.told.pop_front();
        }
    }
}

/// The block Claude Code gives the model: each file by its name, then its diagnostics.
fn render(files: &[FileDiagnostics]) -> String {
    let body = files
        .iter()
        .map(|file| {
            let name = file
                .path
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or(&file.path);
            let lines = file
                .diagnostics
                .iter()
                .map(Diagnostic::line)
                .collect::<Vec<_>>()
                .join("\n");
            format!("{name}:\n{lines}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "<new-diagnostics>The following new diagnostic issues were detected:\n{}</new-diagnostics>",
        truncate(&body)
    )
}

/// `text` cut as JavaScript cuts it, in UTF-16 units.
fn truncate(text: &str) -> String {
    if text.encode_utf16().count() <= MAX_TEXT {
        return text.to_owned();
    }
    let keep = MAX_TEXT - TRUNCATED.encode_utf16().count();
    let mut units = 0;
    let mut cut = String::new();
    for character in text.chars() {
        units += character.len_utf16();
        if units > keep {
            break;
        }
        cut.push(character);
    }
    cut + TRUNCATED
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn diagnostic(line: u64, severity: u64, message: &str) -> Value {
        json!({
            "range": { "start": { "line": line, "character": 2 }, "end": { "line": line, "character": 5 } },
            "severity": severity,
            "message": message,
        })
    }

    fn publish(diagnostics: &Diagnostics, uri: &str, list: Vec<Value>) {
        diagnostics.publish(&json!({ "uri": uri, "diagnostics": list }), |_| None);
    }

    #[test]
    fn new_diagnostics_are_told_once_the_most_severe_first_in_claude_codes_words() {
        let diagnostics = Diagnostics::default();
        assert_eq!(diagnostics.take(), None);
        diagnostics.publish(
            &json!({ "uri": "file:///work/src/main.rs", "diagnostics": [
                diagnostic(4, 2, "unused variable"),
                { "range": { "start": { "line": 0, "character": 0 } }, "message": "expected `;`", "code": "E0001", "source": "rustc" },
                { "range": { "start": { "line": 9, "character": 0 } }, "severity": 3, "message": "note", "code": 12 },
                { "message": "no range" },
            ] }),
            |_| None,
        );
        publish(
            &diagnostics,
            "file:///work/lib.rs",
            vec![diagnostic(1, 4, "hint")],
        );
        assert_eq!(
            diagnostics.take().unwrap(),
            "<new-diagnostics>The following new diagnostic issues were detected:\n\
             main.rs:\n  \u{2718} [Line 1:1] expected `;` [E0001] (rustc)\n  \u{26A0} [Line 5:3] unused variable\n  \u{2139} [Line 10:1] note [12]\n\
             lib.rs:\n  \u{2605} [Line 2:3] hint</new-diagnostics>"
        );
        // Told already: the same diagnostic is not told again, a new one is.
        publish(
            &diagnostics,
            "file:///work/lib.rs",
            vec![diagnostic(1, 4, "hint"), diagnostic(3, 1, "new")],
        );
        assert_eq!(
            diagnostics.take().unwrap(),
            "<new-diagnostics>The following new diagnostic issues were detected:\n\
             lib.rs:\n  \u{2718} [Line 4:3] new</new-diagnostics>"
        );
        publish(
            &diagnostics,
            "file:///work/lib.rs",
            vec![diagnostic(1, 4, "hint")],
        );
        assert_eq!(diagnostics.take(), None);
        // Edited: what was told of the file may be told again, what was pending is dropped.
        publish(
            &diagnostics,
            "file:///work/lib.rs",
            vec![diagnostic(7, 1, "old")],
        );
        diagnostics.edited("/work/lib.rs");
        assert_eq!(diagnostics.take(), None);
        publish(
            &diagnostics,
            "file:///work/lib.rs",
            vec![diagnostic(1, 4, "hint")],
        );
        assert!(diagnostics.take().unwrap().contains("hint"));
    }

    #[test]
    fn a_stale_or_empty_publication_is_dropped() {
        let diagnostics = Diagnostics::default();
        diagnostics.publish(
            &json!({ "uri": "file:///a.rs", "version": 1, "diagnostics": [diagnostic(0, 1, "old")] }),
            |_| Some(2),
        );
        publish(&diagnostics, "file:///a.rs", Vec::new());
        assert_eq!(diagnostics.take(), None);
        diagnostics.publish(
            &json!({ "uri": "file:///a.rs", "version": 2, "diagnostics": [diagnostic(0, 1, "now")] }),
            |_| Some(2),
        );
        assert!(diagnostics.take().unwrap().contains("now"));
    }

    #[test]
    fn at_most_ten_by_file_and_thirty_in_all_are_told() {
        let diagnostics = Diagnostics::default();
        for file in 0..4 {
            publish(
                &diagnostics,
                &format!("file:///f{file}.rs"),
                (0..12).map(|line| diagnostic(line, 1, "e")).collect(),
            );
        }
        let told = diagnostics.take().unwrap();
        assert_eq!(told.matches("[Line").count(), 30);
        assert!(!told.contains("f3.rs"));
        assert_eq!(told.matches("[Line 11:3]").count(), 0);
    }

    #[test]
    fn a_long_text_is_cut_at_four_thousand_units() {
        let diagnostics = Diagnostics::default();
        publish(
            &diagnostics,
            "file:///a.rs",
            vec![diagnostic(0, 1, &"é".repeat(5000))],
        );
        let told = diagnostics.take().unwrap();
        let body = told
            .strip_prefix("<new-diagnostics>The following new diagnostic issues were detected:\n")
            .and_then(|body| body.strip_suffix("</new-diagnostics>"))
            .unwrap();
        assert_eq!(body.encode_utf16().count(), 4000);
        assert!(body.ends_with("\u{2026}[truncated]"));
    }
}

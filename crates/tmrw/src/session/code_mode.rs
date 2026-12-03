//! Code Mode, Claude Code 2.1.330's REPL mode (#85, L9-1): on opt-in, the model's one tool is
//! `REPL`, and every other tool of the session is a function its scripts call.
//! `CLAUDE_CODE_EXPERIMENTAL_CODE_MODE=1` asks for it; the terminal puts the caveats to the person
//! once. A session started in it is resumed only with it on.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// The variable that asks for the mode, as Claude Code names it.
pub const VAR: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";
/// What the prompt version of a session in the mode ends with: a resume reads it back.
pub(super) const VERSION_MARK: &str = "+repl";
/// The MCP servers Code Mode does not use: Claude in Chrome and computer use are off in it.
const UNUSED_SERVERS: [&str; 2] = ["claude-in-chrome", "computer-use"];

/// Whether the run's variables ask for the mode.
pub fn requested(vars: &HashMap<String, String>) -> bool {
    vars.get(VAR).is_some_and(|value| super::truthy(value))
}

/// Whether the person accepted the caveats of the mode: a marker in the data directory, as Claude
/// Code keeps `codeModeCaveatsAcceptedV1` in its config.
pub struct Caveats {
    marker: PathBuf,
}

impl Caveats {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            marker: data_dir.join("code-mode-caveats-v1"),
        }
    }

    pub fn accepted(&self) -> bool {
        self.marker.exists()
    }

    /// # Errors
    /// The marker cannot be written.
    pub fn accept(&self) -> std::io::Result<()> {
        if let Some(dir) = self.marker.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.marker, "")
    }
}

/// The servers the mode leaves out.
pub(super) fn unused_servers() -> BTreeSet<String> {
    UNUSED_SERVERS
        .iter()
        .map(|name| (*name).to_owned())
        .collect()
}

/// Claude Code's warning for a server the mode leaves out.
pub(super) fn unused_server_warning(name: &str) -> String {
    format!("MCP server \"{name}\" is not used in REPL mode.")
}

/// Whether the session, by the versions of the prompt it was opened with, was in the mode.
pub(super) fn was_on(versions: &[String]) -> bool {
    versions
        .iter()
        .any(|version| version.ends_with(VERSION_MARK))
}

/// What a resume does with the mode: `on` is whether this run asks for it, `was` whether the
/// session was started in it. `Ok(false)` takes the mode out with a notice for a session that
/// never used it.
///
/// # Errors
/// Claude Code's refusal: a session started in the mode is resumed only with it on.
pub(super) fn resume(
    id: &str,
    was: bool,
    on: bool,
    notices: &mut Vec<String>,
) -> Result<bool, String> {
    match (was, on) {
        (true, false) => Err(format!(
            "This session was started in Code Mode (experimental), which is off, so it can't be \
             resumed.\nTo resume it, run:\n  {VAR}=1 tmrw --resume {id}"
        )),
        (false, true) => {
            notices.push(
                "Code Mode is on, but this session isn't using it, so it continues with the \
                 ordinary tools. New sessions use Code Mode."
                    .to_owned(),
            );
            Ok(false)
        }
        _ => Ok(on),
    }
}

/// The part of the system prompt the mode adds, from Claude Code 2.1.330's REPL prompt.
pub(super) fn prompt(part_chars: usize) -> String {
    format!(
        "Your one tool is `REPL`; there are no other tools. Everything you do \u{2014} shell \
         commands, file reads and edits, code search, web fetches, MCP calls \u{2014} happens as \
         JavaScript inside a `REPL` call, through the globals below.\n\
         The REPL is one persistent JavaScript context: variables and functions you define in one \
         call are there in the next, so keep results in variables instead of re-reading a file or \
         re-running a command whose output you already hold. Those variables last between calls, \
         but not across a restart, a resume, a fork or a wake. Top-level `await` works. There is \
         no `import`, `require` or `process`: the context is sealed, and the globals are how it \
         reaches the machine. The REPL language is always JavaScript, whatever the codebase is \
         written in \u{2014} run the codebase's own tools (pytest, cargo, go test, \u{2026}) with \
         `$`.\n\
         A script's output is its last expression's value plus anything it `self.log(...)`s along \
         the way. What it returns is added to your context and stays there; the value itself stays \
         in the REPL whether you return it or not. So return what you want to read now, and keep \
         the rest in variables to slice or search later. Each part of what a script returns (each \
         key of a returned object, what it logged) is shown cut to about {} characters, head and \
         tail kept, with a marker where the middle went. In what a script returns, logs or throws, \
         `&`, `<` and `>` are shown to you as `&amp;`, `&lt;` and `&gt;`. That's only how output \
         is shown: your files and values aren't changed, so write the plain characters in your \
         code.\n\
         What a `REPL` call costs: each call is a full model round-trip \u{2014} the whole \
         conversation is re-read before your script runs, and you wait for the reply \u{2014} \
         while the work inside a script (shell commands, file reads, searches, tool calls) is \
         comparatively free, and runs concurrently when you fan it out with `Promise.all`. So the \
         expensive thing is coming back to decide, not doing more in one go: gather what a \
         decision could plausibly need in the script you are already writing, and come back for \
         another call when the next step depends on what this one shows you.",
        thousands(part_chars)
    )
}

/// `10000` as `10,000`, as `toLocaleString("en-US")` writes it.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_started_in_the_mode_needs_it_to_resume() {
        let mut notices = Vec::new();
        assert!(resume("s1", true, false, &mut notices).is_err());
        assert_eq!(resume("s1", false, true, &mut notices), Ok(false));
        assert_eq!(notices.len(), 1);
        assert_eq!(resume("s1", true, true, &mut notices), Ok(true));
        assert!(was_on(&["core-1/claude-2+repl".to_owned()]));
        assert_eq!(thousands(10_000), "10,000");
    }
}

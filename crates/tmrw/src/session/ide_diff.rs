//! The diff of an edit opened in the IDE while the person is asked, as Claude Code does with
//! `diffTool: "auto"`: the extension shows it in a tab (`openDiff`), and the first to answer, the
//! IDE or the screen, settles the call. Saved in the IDE, the file as the person left it is what
//! the call writes; rejected there, the call is refused; the tab closed, the call goes as asked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The IDE of the session, when it is joined and `diffTool` leaves the diffs to it.
pub(super) struct IdeDiff {
    roster: tmrw_mcp::Roster,
}

impl std::fmt::Debug for IdeDiff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IdeDiff")
    }
}

/// What the IDE answered.
#[derive(Debug, PartialEq)]
pub(super) enum Verdict {
    /// The call goes, with this input.
    Accepted(Value),
    Rejected,
}

/// One edit shown in a tab of the IDE.
pub(super) struct Proposal {
    roster: tmrw_mcp::Roster,
    tab: String,
    path: PathBuf,
    edit: Edit,
}

/// The file before and after the call, and the call.
#[derive(Debug)]
struct Edit {
    old: String,
    new: String,
    tool: String,
    input: Value,
}

impl IdeDiff {
    pub(super) fn new(roster: tmrw_mcp::Roster) -> Self {
        Self { roster }
    }

    /// Whether `diffTool` of Claude Code's `~/.claude.json` leaves the diffs to the IDE: `auto`,
    /// its default.
    pub(super) fn wanted(vars: &HashMap<String, String>) -> bool {
        let var = |name: &str| vars.get(name).filter(|value| !value.is_empty());
        let global = match var("CLAUDE_CONFIG_DIR") {
            Some(dir) => PathBuf::from(dir).join(".claude.json"),
            None => match var("HOME") {
                Some(home) => PathBuf::from(home).join(".claude.json"),
                None => return true,
            },
        };
        std::fs::read_to_string(global)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|config| config.get("diffTool")?.as_str().map(str::to_owned))
            .is_none_or(|tool| tool == "auto")
    }

    /// The edit `tool` makes with `input`, for the IDE to show, when the IDE is connected and the
    /// call writes a file (`Edit`, `Write`) whose new content is known.
    pub(super) fn propose(&self, tool: &str, input: &Value, cwd: &Path) -> Option<Proposal> {
        if self.roster.status(tmrw_mcp::IDE_SERVER) != Some(tmrw_mcp::Status::Connected) {
            return None;
        }
        let path = cwd.join(input["file_path"].as_str()?);
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        let new = proposed(tool, input, &old)?;
        let name = path.file_name()?.to_string_lossy().into_owned();
        let tag = &crate::session::uuid()[..6];
        Some(Proposal {
            roster: self.roster.clone(),
            tab: format!("\u{273B} [Claude Code] {name} ({tag}) \u{29C9}"),
            path,
            edit: Edit {
                old,
                new,
                tool: tool.to_owned(),
                input: input.clone(),
            },
        })
    }
}

/// The content the file would have once `tool` ran with `input` on `old`.
fn proposed(tool: &str, input: &Value, old: &str) -> Option<String> {
    match tool {
        "Write" => input["content"].as_str().map(str::to_owned),
        "Edit" => {
            let from = input["old_string"]
                .as_str()
                .filter(|from| !from.is_empty())?;
            let to = input["new_string"].as_str()?;
            if !old.contains(from) {
                return None;
            }
            Some(match input["replace_all"].as_bool() == Some(true) {
                true => old.replace(from, to),
                false => old.replacen(from, to, 1),
            })
        }
        _ => None,
    }
}

impl Proposal {
    /// Opens the tab and waits for the IDE's answer; `None` when the IDE could not show it, and
    /// the screen alone decides.
    pub(super) async fn open(&self) -> Option<Verdict> {
        let path = self.path.to_string_lossy();
        let args = json!({
            "old_file_path": path,
            "new_file_path": path,
            "new_file_contents": self.edit.new,
            "tab_name": self.tab,
        });
        let answer = self
            .roster
            .call_hook_tool(tmrw_mcp::IDE_SERVER, "openDiff", args)
            .await
            .ok()?;
        self.edit.verdict(&answer)
    }

    /// Closes the tab, whoever answered.
    pub(super) fn close(&self) {
        let roster = self.roster.clone();
        let args = json!({ "tab_name": self.tab });
        tokio::spawn(async move {
            let _ = roster
                .call_hook_tool(tmrw_mcp::IDE_SERVER, "close_tab", args)
                .await;
        });
    }
}

impl Edit {
    /// What the text of `openDiff`'s answer comes to: `FILE_SAVED` and the file as saved,
    /// `TAB_CLOSED`, or `DIFF_REJECTED`.
    fn verdict(&self, answer: &str) -> Option<Verdict> {
        let (word, rest) = answer.split_once('\n').unwrap_or((answer, ""));
        let new = match word.trim() {
            "FILE_SAVED" => rest,
            "TAB_CLOSED" => return Some(Verdict::Accepted(self.input.clone())),
            "DIFF_REJECTED" => return Some(Verdict::Rejected),
            _ => return None,
        };
        if new == self.old {
            return Some(Verdict::Rejected);
        }
        if new == self.new {
            return Some(Verdict::Accepted(self.input.clone()));
        }
        // The person changed the proposal in the IDE: the call writes the file as they left it.
        let mut input = self.input.clone();
        match self.tool.as_str() {
            "Write" => input["content"] = json!(new),
            _ => {
                input["old_string"] = json!(self.old);
                input["new_string"] = json!(new);
                input["replace_all"] = json!(false);
            }
        }
        Some(Verdict::Accepted(input))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal(tool: &str, input: Value, old: &str) -> Edit {
        Edit {
            old: old.into(),
            new: proposed(tool, &input, old).unwrap(),
            tool: tool.into(),
            input,
        }
    }

    #[test]
    fn the_new_content_is_what_the_call_would_write() {
        let edit = json!({ "file_path": "a", "old_string": "b", "new_string": "c" });
        assert_eq!(proposed("Edit", &edit, "abab").as_deref(), Some("acab"));
        let all =
            json!({ "file_path": "a", "old_string": "b", "new_string": "c", "replace_all": true });
        assert_eq!(proposed("Edit", &all, "abab").as_deref(), Some("acac"));
        assert_eq!(proposed("Edit", &edit, "xyz"), None);
        let write = json!({ "file_path": "a", "content": "new" });
        assert_eq!(proposed("Write", &write, "").as_deref(), Some("new"));
        assert_eq!(proposed("Bash", &json!({}), ""), None);
    }

    #[test]
    fn the_answer_of_the_ide_settles_the_call() {
        let input = json!({ "file_path": "a.rs", "old_string": "1", "new_string": "2" });
        let shown = proposal("Edit", input.clone(), "x = 1\n");
        assert_eq!(shown.verdict("DIFF_REJECTED"), Some(Verdict::Rejected));
        assert_eq!(
            shown.verdict("TAB_CLOSED"),
            Some(Verdict::Accepted(input.clone()))
        );
        assert_eq!(
            shown.verdict("FILE_SAVED\nx = 2\n"),
            Some(Verdict::Accepted(input.clone()))
        );
        assert_eq!(
            shown.verdict("FILE_SAVED\nx = 1\n"),
            Some(Verdict::Rejected)
        );
        let Some(Verdict::Accepted(changed)) = shown.verdict("FILE_SAVED\nx = 3\n") else {
            panic!("accepted");
        };
        assert_eq!(changed["old_string"], "x = 1\n");
        assert_eq!(changed["new_string"], "x = 3\n");
        assert_eq!(shown.verdict("something else"), None);
    }
}

//! `permissions.blockWritesOutsideWorkingDirectories` and
//! `permissions.blockReadsOutsideWorkingDirectories` of Claude Code: the working directories as a
//! wall that no mode and no allow rule opens.

use std::path::Path;

use serde_json::Value;

use crate::tool::ToolKind;
use crate::units::{Access, Subject, Unit};
use crate::workspace::Workspace;

const WRITES_BLOCKED: &str = "Writes outside the working directories are blocked \
     (permissions.blockWritesOutsideWorkingDirectories). Add the directory with /add-dir, or \
     remove that setting.";
const READS_BLOCKED: &str = "Reads outside the working directories are blocked \
     (permissions.blockReadsOutsideWorkingDirectories). Add the directory with /add-dir, or \
     remove that setting.";
const SETTINGS_BLOCKED: &str = "Writes to Claude Code settings files are blocked while \
     permissions.blockWritesOutsideWorkingDirectories is on, because a settings file can lift \
     that block.";

/// What the wall holds back. `true` in any settings file wins: no file turns it off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Boundary {
    writes: bool,
    reads: bool,
}

/// What the wall says about one part of a call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// Refused in every mode.
    Refused(&'static str),
    /// Asked about in every mode, bypass included, unless a `Read` allow rule covers it: a
    /// shell command that reads outside.
    Asked,
}

impl Boundary {
    /// The two keys of a `permissions` block; `Err` when one is not a boolean.
    pub(crate) fn parse(permissions: &serde_json::Map<String, Value>) -> Result<Self, String> {
        let flag = |key: &str| match permissions.get(key) {
            None => Ok(false),
            Some(Value::Bool(on)) => Ok(*on),
            Some(_) => Err(format!("`permissions.{key}` must be a boolean")),
        };
        Ok(Self {
            writes: flag("blockWritesOutsideWorkingDirectories")?,
            reads: flag("blockReadsOutsideWorkingDirectories")?,
        })
    }

    /// Adds what another settings file holds back.
    pub(crate) fn join(&mut self, other: Self) {
        self.writes |= other.writes;
        self.reads |= other.reads;
    }

    /// What the wall says about `unit` of a call of `tool`. A file tool is refused, a shell
    /// command that reads outside is asked about; a write by a shell command is the sandbox's
    /// business, as in Claude Code.
    pub(crate) fn holds(&self, workspace: &Workspace, tool: &str, unit: &Unit) -> Option<Held> {
        let kind = ToolKind::of(tool);
        let (access, requested, resolved) = match &unit.subject {
            Subject::Path {
                access,
                requested,
                resolved,
            } => (access, requested, resolved),
            // A redirect whose target cannot be told may read anything.
            Subject::Unanalyzable(_) if kind == ToolKind::Bash && self.reads => {
                return Some(Held::Asked);
            }
            _ => return None,
        };
        match (access, kind) {
            (Access::Edit, ToolKind::Edit(_)) if self.writes => {
                if is_settings_file(requested) || is_settings_file(resolved) {
                    return Some(Held::Refused(SETTINGS_BLOCKED));
                }
                let inside = |path: &Path| workspace.in_working_directories(path);
                (!(inside(requested) && inside(resolved))).then_some(Held::Refused(WRITES_BLOCKED))
            }
            (Access::Read, ToolKind::Read(_) | ToolKind::Bash) if self.reads => {
                let inside = |path: &Path| {
                    workspace.in_working_directories(path) || workspace.in_read_directories(path)
                };
                if inside(requested) && inside(resolved) {
                    return None;
                }
                Some(match kind {
                    ToolKind::Bash => Held::Asked,
                    _ => Held::Refused(READS_BLOCKED),
                })
            }
            _ => None,
        }
    }

    /// What the wall says about the raw paths of a call of a file tool: a `..` is folded on the
    /// text, where the kernel would go through a link before it, so a path that climbs is
    /// refused.
    pub(crate) fn holds_raw(&self, tool: &str, input: &Value) -> Option<Held> {
        let reason = match ToolKind::of(tool) {
            ToolKind::Edit(_) if self.writes => WRITES_BLOCKED,
            ToolKind::Read(_) if self.reads => READS_BLOCKED,
            _ => return None,
        };
        let fields = ["file_path", "notebook_path", "path", "filePath"]
            .into_iter()
            .filter_map(|field| input.get(field).and_then(Value::as_str));
        let patch = input
            .get("input")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().strip_prefix("***"));
        fields
            .chain(patch)
            .any(|raw| raw.split(['/', ' ']).any(|part| part.trim() == ".."))
            .then_some(Held::Refused(reason))
    }

    /// Whether a shell command must keep its reads inside: its read-only commands then lose
    /// the pass they have outside the working directories, in bypass too.
    pub(crate) fn blocks_reads(&self) -> bool {
        self.reads
    }

    /// The message for a shell command that reads outside.
    pub(crate) fn reads_message() -> &'static str {
        READS_BLOCKED
    }
}

/// A settings file of Claude Code or of tmrw, which could lift the wall: `settings.json` and
/// `settings.local.json` in a `.claude` folder, `tmrw.jsonc` and `tmrw.local.jsonc` in `.tmrw`,
/// and the user's `tmrw.jsonc` of `~/.config/tmrw`.
fn is_settings_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    let folder = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    matches!(
        (folder, name),
        (
            Some(".claude"),
            Some("settings.json" | "settings.local.json")
        ) | (Some(".tmrw"), Some("tmrw.jsonc" | "tmrw.local.jsonc"))
            | (Some("tmrw"), Some("tmrw.jsonc"))
    )
}

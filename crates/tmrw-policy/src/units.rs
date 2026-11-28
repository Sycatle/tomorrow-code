//! Cuts a tool call into the parts a rule is checked against.

use std::path::PathBuf;

use serde_json::Value;

use crate::path;
use crate::web;
use crate::{Policy, bash};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Edit,
}

#[derive(Debug)]
pub enum Subject {
    Command(bash::Command),
    Path {
        access: Access,
        requested: PathBuf,
        /// Where the path leads through symlinks.
        resolved: PathBuf,
    },
    Domain(String),
    /// A tool nothing is known about, such as an MCP tool.
    Opaque,
    /// The input lacks the field the tool acts on.
    Missing,
    /// Something that no allow rule may vouch for.
    Unanalyzable(&'static str),
}

#[derive(Debug)]
pub struct Unit {
    /// The name rules are matched against: the called tool, or `Read` / `Edit` for a redirect.
    pub tool: String,
    pub subject: Subject,
}

impl Policy {
    pub(crate) fn units(&self, tool: &str, input: &Value) -> Vec<Unit> {
        let field = |name: &str| input.get(name).and_then(Value::as_str);
        let one = |subject| {
            vec![Unit {
                tool: tool.to_string(),
                subject,
            }]
        };
        match tool {
            "Bash" => self.bash_units(tool, field("command")),
            "Read" => one(self.path_subject(Access::Read, field("file_path"))),
            "Grep" | "Glob" => {
                one(self.path_subject(Access::Read, Some(field("path").unwrap_or("."))))
            }
            "Edit" | "Write" | "MultiEdit" => {
                one(self.path_subject(Access::Edit, field("file_path")))
            }
            "apply_patch" => {
                let paths = patch_paths(field("input").unwrap_or_default());
                if paths.is_empty() {
                    return one(Subject::Missing);
                }
                paths
                    .into_iter()
                    .map(|path| Unit {
                        tool: tool.to_string(),
                        subject: self.path_subject(Access::Edit, Some(path)),
                    })
                    .collect()
            }
            "NotebookEdit" => one(self.path_subject(Access::Edit, field("notebook_path"))),
            "WebFetch" => one(field("url")
                .and_then(web::host)
                .map_or(Subject::Missing, Subject::Domain)),
            _ => one(Subject::Opaque),
        }
    }

    fn path_subject(&self, access: Access, raw: Option<&str>) -> Subject {
        let Some(raw) = raw else {
            return Subject::Missing;
        };
        let requested = path::absolute(raw, &self.cwd, self.home.as_deref());
        Subject::Path {
            access,
            resolved: path::resolve(&requested),
            requested,
        }
    }

    fn bash_units(&self, tool: &str, command: Option<&str>) -> Vec<Unit> {
        let unit = |tool: &str, subject| Unit {
            tool: tool.to_string(),
            subject,
        };
        let Some(command) = command else {
            return vec![unit(tool, Subject::Missing)];
        };
        let Some(parsed) = bash::parse(command) else {
            // Deny and ask rules still see the pieces; no allow rule vouches for the whole.
            return bash::fallback(command)
                .into_iter()
                .map(|piece| unit(tool, Subject::Command(piece)))
                .chain([unit(
                    tool,
                    Subject::Unanalyzable("the command cannot be fully parsed"),
                )])
                .collect();
        };
        let redirects = parsed
            .redirects
            .iter()
            .map(|redirect| {
                let target = redirect.target.as_str();
                let unresolvable = target.starts_with('~')
                    || target.contains(['$', '`', '*', '?', '['])
                    || (parsed.changes_dir && !target.starts_with('/'));
                if unresolvable {
                    return unit(
                        tool,
                        Subject::Unanalyzable("a redirect target cannot be resolved"),
                    );
                }
                let (name, access) = match redirect.write {
                    true => ("Edit", Access::Edit),
                    false => ("Read", Access::Read),
                };
                unit(name, self.path_subject(access, Some(target)))
            })
            .collect::<Vec<_>>();
        parsed
            .commands
            .into_iter()
            .map(|command| unit(tool, Subject::Command(command)))
            .chain(redirects)
            .collect()
    }
}

/// The files a patch adds, updates, deletes or moves to: each is a path the call edits.
fn patch_paths(patch: &str) -> Vec<&str> {
    patch
        .lines()
        .filter_map(|line| {
            [
                "*** Add File:",
                "*** Update File:",
                "*** Delete File:",
                "*** Move to:",
            ]
            .iter()
            .find_map(|header| line.trim().strip_prefix(header))
        })
        .map(str::trim)
        .collect()
}

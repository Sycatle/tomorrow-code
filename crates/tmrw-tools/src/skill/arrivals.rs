//! The skills that join a session after it started, as in Claude Code: a skill whose `paths`
//! match a file the session touched, and the skills of the `skills` folders of the subfolders of
//! the working directory, found as the session touches files under them. The listing of the
//! `Skill` tool is part of the cached prefix: the model hears of them in a reminder instead.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::{SkillDef, read_skills};

/// What the session learned of its skills since it started.
#[derive(Debug, Default)]
pub(crate) struct Later {
    /// The skills with `paths` a touched file made available, by name.
    activated: HashSet<String>,
    /// The skills found after the start, in the subfolders of the working directory.
    found: Vec<SkillDef>,
    /// The `skills` folders already looked at.
    scanned: HashSet<PathBuf>,
}

impl Later {
    pub(crate) fn is_activated(&self, name: &str) -> bool {
        self.activated.contains(name)
    }

    pub(crate) fn found(&self) -> &[SkillDef] {
        &self.found
    }

    /// Takes again what a past reminder said was available (`--continue`, `--resume`): the
    /// skills it listed, and those of the folders it found, read again without a word.
    pub(crate) fn recall(&mut self, notice: &str, cwd: &Path) {
        self.activated.extend(names_in(notice));
        for dir in dirs_in(notice) {
            let dir = cwd.join(dir);
            if self.scanned.insert(dir.clone()) {
                self.found_in(&dir, cwd);
            }
        }
    }

    /// What touching `file` brings: the skills with `paths` among `defs` that match it, and the
    /// skills of the folders between it and `cwd`.
    pub(crate) fn touch(&mut self, defs: &[SkillDef], file: &Path, cwd: &Path) -> Arrived {
        let file = cwd.join(file);
        let mut arrived = Arrived::default();
        for dir in self.skill_dirs(&file, cwd) {
            let skills = self.found_in(&dir, cwd);
            if skills.is_empty() {
                continue;
            }
            let shown = dir.strip_prefix(cwd).unwrap_or(&dir).display().to_string();
            arrived.dirs.push((
                shown,
                skills
                    .iter()
                    .filter(|def| def.is_model_invocable())
                    .map(|def| def.name().to_owned())
                    .collect(),
            ));
            arrived.skills.extend(skills);
        }
        if let Ok(relative) = file.strip_prefix(cwd) {
            for def in defs {
                if def.paths.is_empty() || self.activated.contains(def.name()) {
                    continue;
                }
                if paths_match(&def.paths, cwd, relative) {
                    self.activated.insert(def.name().to_owned());
                    arrived.skills.push(def.clone());
                }
            }
        }
        arrived
    }

    /// Reads the skills of the `skills` folder `dir` of a subfolder of `cwd`, named after that
    /// subfolder, and keeps them.
    fn found_in(&mut self, dir: &Path, cwd: &Path) -> Vec<SkillDef> {
        let Some(base) = dir.parent().and_then(Path::parent) else {
            return Vec::new();
        };
        let prefix = base
            .strip_prefix(cwd)
            .unwrap_or(base)
            .to_string_lossy()
            .into_owned();
        let skills = read_skills(dir)
            .into_iter()
            .map(|def| def.scoped(&prefix))
            .collect::<Vec<_>>();
        for def in &skills {
            self.found.retain(|known| known.name() != def.name());
            self.found.push(def.clone());
        }
        skills
    }

    /// The `skills` folders of `.tmrw`, `.agents` and `.claude` in the folders between `file` and
    /// `cwd`, `cwd` left out, not looked at yet and not ignored by git: the deepest first.
    fn skill_dirs(&mut self, file: &Path, cwd: &Path) -> Vec<PathBuf> {
        let Some(parent) = file.parent() else {
            return Vec::new();
        };
        let mut dirs = Vec::new();
        for dir in parent.ancestors() {
            if !dir.starts_with(cwd) || dir == cwd {
                break;
            }
            for root in [".tmrw", ".agents", ".claude"] {
                let skills = dir.join(root).join("skills");
                if !self.scanned.insert(skills.clone()) || !skills.is_dir() {
                    continue;
                }
                if !ignored_by_git(cwd, &skills) {
                    dirs.push(skills);
                }
            }
        }
        dirs
    }
}

/// Whether one of `paths`, read with the syntax of `.gitignore` from `cwd`, matches `relative`.
fn paths_match(paths: &[String], cwd: &Path, relative: &Path) -> bool {
    let mut builder = GitignoreBuilder::new(cwd);
    for path in paths {
        if builder.add_line(None, path).is_err() {
            return false;
        }
    }
    builder
        .build()
        .as_ref()
        .map(|globs: &Gitignore| {
            globs
                .matched_path_or_any_parents(relative, false)
                .is_ignore()
        })
        .unwrap_or(false)
}

/// Whether git ignores `dir` in the repository of `cwd`: Claude Code skips such folders. Outside
/// a repository, nothing is ignored.
fn ignored_by_git(cwd: &Path, dir: &Path) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["check-ignore", "-q"])
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// What a touched file brought.
#[derive(Debug, Default)]
pub struct Arrived {
    /// The folders found, as the working directory sees them, and the names of their skills the
    /// model may load.
    dirs: Vec<(String, Vec<String>)>,
    /// The skills that are available from now on.
    skills: Vec<SkillDef>,
}

impl Arrived {
    /// The skills that need approval before the model loads them.
    pub fn gated(&self) -> Vec<String> {
        self.skills
            .iter()
            .filter(|def| def.needs_approval())
            .map(|def| def.name().to_owned())
            .collect()
    }

    /// What the model is told, in Claude Code 2.1.330's words: the folders found, then the skills
    /// it may load from now on.
    pub fn reminder(&self) -> Option<String> {
        let mut parts = self
            .dirs
            .iter()
            .filter(|(_, names)| !names.is_empty())
            .map(|(dir, names)| {
                let names = names
                    .iter()
                    .map(|name| format!("- {name}"))
                    .collect::<Vec<_>>();
                format!(
                    "{DISCOVERED}{dir}, now available via the Skill tool:\n{}",
                    names.join("\n")
                )
            })
            .collect::<Vec<_>>();
        let listed = self
            .skills
            .iter()
            .filter(|def| def.is_model_invocable())
            .map(SkillDef::listing_line)
            .collect::<Vec<_>>();
        if !listed.is_empty() {
            parts.push(format!("{ALSO_AVAILABLE}\n{}", listed.join("\n")));
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
}

/// How Claude Code opens a listing that adds to the one the conversation began with.
pub(crate) const ALSO_AVAILABLE: &str = "The following skills are also available for use with \
the Skill tool. This list adds to the skills listed earlier in this conversation and is not the \
full list:";

/// How Claude Code opens the names of the skills of a folder it found.
const DISCOVERED: &str = "New skills discovered in ";

/// The folders a reminder of [`Arrived`] found.
fn dirs_in(notice: &str) -> Vec<String> {
    notice
        .lines()
        .filter_map(|line| line.strip_prefix(DISCOVERED))
        .filter_map(|line| line.strip_suffix(", now available via the Skill tool:"))
        .map(str::to_owned)
        .collect()
}

/// The names a reminder of [`Arrived`] made available.
fn names_in(notice: &str) -> Vec<String> {
    let Some((_, list)) = notice.split_once(ALSO_AVAILABLE) else {
        return Vec::new();
    };
    list.lines()
        .skip(1)
        .map_while(|line| line.strip_prefix("- "))
        .filter_map(|line| line.split_once(": ").map(|(name, _)| name))
        .map(|name| name.split(" (").next().unwrap_or(name).to_owned())
        .collect()
}

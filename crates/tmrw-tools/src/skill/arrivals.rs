//! The skills that join a session after it started, as in Claude Code: a skill whose `paths`
//! match a file the session touched, and the skills of the `skills` folders of the subfolders of
//! the working directory, found as the session touches files under them. The listing of the
//! `Skill` tool is part of the cached prefix: the model hears of them in a reminder instead.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use std::sync::Arc;

use super::{SkillDef, SkillOverrides, read_skills};

/// What the session learned of its skills since it started.
#[derive(Debug, Default)]
pub(crate) struct Later {
    /// The skills with `paths` a touched file made available, by name.
    activated: HashSet<String>,
    /// The skills found after the start, in the subfolders of the working directory.
    found: Vec<SkillDef>,
    /// The `skills` folders already looked at.
    scanned: HashSet<PathBuf>,
    /// The skills and commands read again by `/reload-skills`, in place of those of the start.
    reloaded: Option<Vec<SkillDef>>,
    /// The skills `/reload-skills` added, not told to the model yet.
    untold: Vec<SkillDef>,
}

impl Later {
    pub(crate) fn is_activated(&self, name: &str) -> bool {
        self.activated.contains(name)
    }

    pub(crate) fn found(&self) -> &[SkillDef] {
        &self.found
    }

    /// The skills and commands of the session: those of the start, `start`, until a reload.
    pub(crate) fn current<'a>(&'a self, start: &'a [SkillDef]) -> &'a [SkillDef] {
        self.reloaded.as_deref().unwrap_or(start)
    }

    /// Takes `fresh`, the skills and commands read again, in place of the current ones. A skill
    /// brings hooks only if the one of its name at the start, `start`, had some: hooks wait for
    /// the session to start again.
    pub(crate) fn reload(&mut self, start: &[SkillDef], fresh: Vec<SkillDef>) -> Reloaded {
        let fresh = fresh
            .into_iter()
            .map(|def| {
                let had_hooks = start
                    .iter()
                    .any(|known| known.name == def.name && known.hooks.is_some());
                match had_hooks {
                    true => def,
                    false => SkillDef { hooks: None, ..def },
                }
            })
            .collect::<Vec<_>>();
        let available = |defs: &[SkillDef], activated: &HashSet<String>| {
            defs.iter()
                .filter(|def| !def.is_conditional() || activated.contains(def.name()))
                .map(|def| def.name().to_owned())
                .collect::<HashSet<_>>()
        };
        let before = available(self.current(start), &self.activated);
        let after = available(&fresh, &self.activated);
        self.untold.retain(|def| after.contains(def.name()));
        self.untold.extend(
            fresh
                .iter()
                .filter(|def| after.contains(def.name()) && !before.contains(def.name()))
                .cloned(),
        );
        let reloaded = Reloaded {
            available: after.len(),
            added: after.difference(&before).count(),
            removed: before.difference(&after).count(),
        };
        self.reloaded = Some(fresh);
        reloaded
    }

    /// The skills an MCP server serves, `served`, named `server:skill`, in place of those it
    /// served before; those it did not serve before are told to the model.
    pub(crate) fn serve(&mut self, server: &str, served: Vec<SkillDef>) {
        let prefix = format!("{server}:");
        let before = self
            .found
            .iter()
            .filter(|def| def.name().starts_with(&prefix))
            .map(|def| def.name().to_owned())
            .collect::<HashSet<_>>();
        self.found.retain(|def| !def.name().starts_with(&prefix));
        self.untold.retain(|def| !def.name().starts_with(&prefix));
        self.untold.extend(
            served
                .iter()
                .filter(|def| !before.contains(def.name()))
                .cloned(),
        );
        self.found.extend(served);
    }

    /// The conversation was summarized: the skills told in reminders since the start, those not
    /// in the listing of the `Skill` tool, are told again.
    pub(crate) fn summarized(&mut self, start: &[SkillDef]) {
        let listed = start
            .iter()
            .filter(|def| !def.is_conditional())
            .map(SkillDef::name)
            .collect::<HashSet<_>>();
        let retold = self
            .current(start)
            .iter()
            .filter(|def| match def.is_conditional() {
                true => self.activated.contains(def.name()),
                false => !listed.contains(def.name()),
            })
            .chain(self.found.iter())
            .filter(|def| self.untold.iter().all(|told| told.name() != def.name()))
            .cloned()
            .collect::<Vec<_>>();
        self.untold.extend(retold);
    }

    /// The skills a reload added that the model has not been told of.
    pub(crate) fn untold(&mut self) -> Vec<SkillDef> {
        std::mem::take(&mut self.untold)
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
            for def in self.reloaded.as_deref().unwrap_or(defs) {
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

/// What `/reload-skills` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reloaded {
    available: usize,
    added: usize,
    removed: usize,
}

impl Reloaded {
    /// What `/reload-skills` answers, in Claude Code 2.1.330's words.
    pub fn message(&self) -> String {
        let changes = [(self.added, "added"), (self.removed, "removed")]
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, what)| format!("{count} {what}"))
            .collect::<Vec<_>>();
        let changes = match changes.is_empty() {
            true => "none added or removed".to_owned(),
            false => changes.join(", "),
        };
        let skills = match self.available {
            1 => "skill",
            _ => "skills",
        };
        format!(
            "Reloaded skills: {} {skills} available ({changes}).",
            self.available
        )
    }
}

/// What a touched file brought.
#[derive(Debug, Default)]
pub struct Arrived {
    /// The folders found, as the working directory sees them, and the names of their skills the
    /// model may load.
    dirs: Vec<(String, Vec<String>)>,
    /// The skills that are available from now on.
    skills: Vec<SkillDef>,
    /// How the settings show them.
    overrides: Arc<SkillOverrides>,
}

impl Arrived {
    pub(crate) fn shown_with(self, overrides: Arc<SkillOverrides>) -> Self {
        Self { overrides, ..self }
    }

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
            .map(|(dir, names)| {
                let names = names
                    .iter()
                    .filter(|name| self.overrides.shows(name))
                    .map(|name| format!("- {name}"))
                    .collect::<Vec<_>>();
                (dir, names)
            })
            .filter(|(_, names)| !names.is_empty())
            .map(|(dir, names)| {
                format!(
                    "{DISCOVERED}{dir}, now available via the Skill tool:\n{}",
                    names.join("\n")
                )
            })
            .collect::<Vec<_>>();
        let listed = self
            .skills
            .iter()
            .filter_map(|def| self.overrides.line(def))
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

//! The skills and commands of a plugin, named as Claude Code names them: `plugin:folder` for a
//! skill of its `skills` folder (its own `name` answers too), `plugin:sub:file` for a command.

use std::path::{Path, PathBuf};

use super::{Form, SkillDef, sorted_entries};
use crate::plugin::PluginParts;

/// The commands of the plugin, then its skills.
pub(super) fn read(parts: &PluginParts) -> Vec<SkillDef> {
    let mut defs = Vec::new();
    for path in &parts.folders().commands {
        match path.is_file() {
            true => defs.extend(command(parts, path, "")),
            false => commands(parts, path, "", &mut defs),
        }
    }
    for path in &parts.folders().skills {
        skills(parts, path, &mut defs);
    }
    defs
}

/// The names of the plugin's skills, and their aliases.
pub(crate) fn skill_names(parts: &PluginParts) -> Vec<String> {
    let mut defs = Vec::new();
    for path in &parts.folders().skills {
        skills(parts, path, &mut defs);
    }
    defs.iter()
        .flat_map(|def| [Some(def.name()), def.alias()])
        .flatten()
        .map(str::to_owned)
        .collect()
}

/// A folder of skill folders, or a skill folder itself.
fn skills(parts: &PluginParts, path: &Path, defs: &mut Vec<SkillDef>) {
    if path.join("SKILL.md").is_file() {
        // A folder named as a skill folder: its `name` names it, else its folder.
        if let Some(def) = parse(&path.join("SKILL.md"), &folder_name(path), Form::Skill) {
            let own = def.name().to_owned();
            let own = own
                .strip_prefix(&format!("{}:", parts.name()))
                .unwrap_or(&own);
            let name = parts.qualified(own);
            defs.push(def.of_plugin(name, None, parts.vars()));
        }
        return;
    }
    for dir in sorted_entries(path) {
        let folder = folder_name(&dir);
        if folder.starts_with('.') {
            continue;
        }
        let Some(def) = parse(&dir.join("SKILL.md"), &folder, Form::Skill) else {
            continue;
        };
        let alias = Some(parts.qualified(def.name()));
        defs.push(def.of_plugin(parts.qualified(&folder), alias, parts.vars()));
    }
}

/// The `.md` files of `dir` and of its subfolders, `a/b.md` named `plugin:a:b`; a subfolder that
/// holds a `SKILL.md` is a skill named by its path.
fn commands(parts: &PluginParts, dir: &Path, namespace: &str, defs: &mut Vec<SkillDef>) {
    for path in sorted_entries(dir) {
        let stem = folder_name(&path);
        if stem.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            let skill = path.join("SKILL.md");
            match skill.is_file() {
                true => defs.extend(parse(&skill, &stem, Form::Skill).map(|def| {
                    let name = format!("{}:{namespace}{stem}", parts.name());
                    def.of_plugin(name, None, parts.vars())
                })),
                false => commands(parts, &path, &format!("{namespace}{stem}:"), defs),
            }
        } else {
            defs.extend(command(parts, &path, namespace));
        }
    }
}

/// The command of a `.md` file.
fn command(parts: &PluginParts, path: &Path, namespace: &str) -> Option<SkillDef> {
    if path.extension().is_none_or(|ext| ext != "md") {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let name = format!("{}:{namespace}{stem}", parts.name());
    let def = parse(path, &name, Form::Command)?;
    Some(def.of_plugin(name, None, parts.vars()))
}

fn parse(file: &Path, name: &str, form: Form) -> Option<SkillDef> {
    let text = std::fs::read_to_string(file).ok()?;
    Some(SkillDef::parse(&text, name, PathBuf::from(file), form))
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

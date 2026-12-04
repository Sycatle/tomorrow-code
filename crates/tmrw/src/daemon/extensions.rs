//! The extensions of the web (`GET /api/extensions?p=`, `SetExtension`): the skills, agents, MCP
//! servers and instruction files the user's sessions load, the user's and one project's, and the
//! switch that turns a skill or a server off as `/skills` and `/mcp disable` do.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tmrw_tools::{ExtensionRoots, SkillOverrides, Skills, Visibility, load_agents};
use tmrw_web_types::{Extension, ExtensionKind, Extensions};

/// The scope of what the user brings, for every project.
const USER: &str = "user";

/// Where the extensions are read from: the user's folders of tmrw and Claude Code.
pub(super) struct ExtensionsPage {
    /// `~/.config/tmrw`.
    tmrw: PathBuf,
    /// `~/.claude`, or `$CLAUDE_CONFIG_DIR`.
    claude: PathBuf,
    home: Option<PathBuf>,
    env: HashMap<String, String>,
}

impl ExtensionsPage {
    pub(super) fn new(tmrw: PathBuf, claude: PathBuf, home: Option<PathBuf>) -> Self {
        Self {
            tmrw,
            claude,
            home,
            env: std::env::vars().collect(),
        }
    }

    /// The user's folders of agents, commands and skills, the one that wins first.
    fn user_roots(&self) -> Vec<PathBuf> {
        std::iter::once(self.tmrw.clone())
            .chain(self.home.iter().map(|home| home.join(".agents")))
            .chain([self.claude.clone()])
            .collect()
    }

    /// The folder the project's files are read from; the root, which holds none, without one.
    fn root(project: Option<&str>) -> PathBuf {
        PathBuf::from(project.unwrap_or("/"))
    }

    /// What the sessions of `project` load, the user's included; only the user's without one.
    pub(super) fn list(&self, project: Option<&str>) -> Extensions {
        let root = Self::root(project);
        let scope = |file: Option<&Path>| match (project, file) {
            (Some(id), Some(file)) if file.starts_with(&root) => id.to_owned(),
            _ => USER.to_owned(),
        };
        let item = |kind, name: &str, scope: String, description: &str, enabled| Extension {
            kind,
            name: name.to_owned(),
            scope,
            model: None,
            description: description.to_owned(),
            uses_7d: None,
            tokens_7d: None,
            enabled,
        };
        let roots = ExtensionRoots::new(&root, &self.user_roots());
        let overrides = self.overrides(&root);
        let mut items: Vec<Extension> = Skills::load(&roots)
            .iter()
            .filter(|def| !def.is_bundled() && !def.is_mcp() && !def.is_plugin())
            .map(|def| {
                item(
                    ExtensionKind::Skill,
                    def.name(),
                    scope(Some(def.file())),
                    def.description(),
                    overrides.of(def) != Visibility::Off,
                )
            })
            .collect();
        items.extend(load_agents(&roots).into_iter().filter_map(|agent| {
            let file = agent.file.as_deref()?;
            Some(Extension {
                model: agent.model.clone(),
                ..item(
                    ExtensionKind::Agent,
                    &agent.name,
                    scope(Some(file)),
                    &agent.description,
                    true,
                )
            })
        }));
        let paths = tmrw_mcp::Paths::from_env(root.clone(), &self.env);
        items.extend(
            tmrw_mcp::listed(&paths)
                .into_iter()
                .filter_map(|(name, at, off)| {
                    let scope = match (at, project) {
                        (tmrw_mcp::Scope::User, _) => USER.to_owned(),
                        (tmrw_mcp::Scope::Project | tmrw_mcp::Scope::Local, Some(id)) => {
                            id.to_owned()
                        }
                        _ => return None,
                    };
                    Some(item(ExtensionKind::Mcp, &name, scope, at.describe(), !off))
                }),
        );
        let instructions = std::iter::once((self.claude.join("CLAUDE.md"), USER.to_owned())).chain(
            project.into_iter().flat_map(|id| {
                ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"]
                    .map(|name| (root.join(name), id.to_owned()))
            }),
        );
        items.extend(
            instructions
                .filter(|(file, _)| file.is_file())
                .map(|(file, scope)| {
                    let name = file
                        .strip_prefix(&root)
                        .or_else(|_| file.strip_prefix(&self.claude))
                        .unwrap_or(&file)
                        .display()
                        .to_string();
                    item(
                        ExtensionKind::Instruction,
                        &name,
                        scope,
                        &file.display().to_string(),
                        true,
                    )
                }),
        );
        Extensions {
            items,
            suggestion: None,
        }
    }

    /// The `skillOverrides` of the settings of `root` and of the user, the most specific first.
    fn overrides(&self, root: &Path) -> SkillOverrides {
        let found = tmrw_policy::SettingsFiles::read(root, &self.claude);
        let settings: Vec<Value> = found
            .files()
            .iter()
            .rev()
            .filter_map(|file| serde_json::from_str(file.json()).ok())
            .collect();
        SkillOverrides::from_settings(
            settings
                .iter()
                .filter_map(|file| file.get("skillOverrides")),
        )
    }

    /// `SetExtension`: a skill is hidden (`skillOverrides`, `off`) or shown again, in the
    /// project's local settings or the user's; a server is cut or connected again for the project.
    pub(super) fn set(
        &self,
        name: &str,
        project: Option<&str>,
        enabled: bool,
    ) -> Result<(), String> {
        let listed = self.list(project);
        let found = listed
            .items
            .iter()
            .filter(|item| item.name == name)
            .max_by_key(|item| item.scope != USER)
            .ok_or_else(|| format!("{name} is not an extension of these sessions"))?;
        let root = Self::root(project);
        match found.kind {
            ExtensionKind::Skill => {
                let file = match project {
                    Some(_) => root.join(".claude").join("settings.local.json"),
                    None => self.claude.join("settings.json"),
                };
                set_override(&file, name, enabled)
            }
            ExtensionKind::Mcp if project.is_some() => {
                let paths = tmrw_mcp::Paths::from_env(root, &self.env);
                tmrw_mcp::set_off(&paths, name, !enabled)
            }
            ExtensionKind::Mcp => Err("a server is turned off for one project".to_owned()),
            ExtensionKind::Plugin => Err(format!(
                "{name} is turned on and off with `tmrw plugin enable` and `tmrw plugin disable`"
            )),
            _ => Err(format!("{name} cannot be turned off")),
        }
    }
}

/// Writes `skillOverrides.<name>: "off"` in `file`, or takes the entry out to show the skill again.
fn set_override(file: &Path, name: &str, enabled: bool) -> Result<(), String> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) if !text.trim().is_empty() => text,
        Ok(_) => "{}".to_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => return Err(error.to_string()),
    };
    let mut document = tmrw_config::Document::new(text);
    let path = ["skillOverrides", name];
    if enabled {
        document.remove(&path).map_err(|error| error.to_string())?;
    } else {
        document
            .set(&path, &Value::from(Visibility::Off.name()))
            .map_err(|error| error.to_string())?;
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    std::fs::write(file, document.text()).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_skill_is_listed_then_turned_off_and_on() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let skill = project.path().join(".claude/skills/deploy");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: deploy\ndescription: Ships it\n---\nDo it.\n",
        )
        .unwrap();
        std::fs::write(project.path().join("CLAUDE.md"), "Rules.\n").unwrap();
        let page = ExtensionsPage {
            tmrw: home.path().join("tmrw"),
            claude: home.path().join(".claude"),
            home: Some(home.path().to_path_buf()),
            env: HashMap::from([("HOME".to_owned(), home.path().display().to_string())]),
        };
        let id = project.path().display().to_string();

        let listed = page.list(Some(&id));
        let deploy = listed
            .items
            .iter()
            .find(|item| item.name == "deploy")
            .expect("the project's skill is listed");
        assert_eq!(deploy.scope, id);
        assert!(deploy.enabled);
        assert!(
            listed.items.iter().any(|item| {
                item.kind == ExtensionKind::Instruction && item.name == "CLAUDE.md"
            })
        );
        assert!(page.list(None).items.iter().all(|item| item.scope == USER));

        page.set("deploy", Some(&id), false).unwrap();
        let off = page.list(Some(&id));
        assert!(
            !off.items
                .iter()
                .find(|item| item.name == "deploy")
                .unwrap()
                .enabled
        );
        page.set("deploy", Some(&id), true).unwrap();
        let on = page.list(Some(&id));
        assert!(
            on.items
                .iter()
                .find(|item| item.name == "deploy")
                .unwrap()
                .enabled
        );
        assert!(page.set("CLAUDE.md", Some(&id), false).is_err());
        assert!(page.set("nothing", Some(&id), false).is_err());
    }
}

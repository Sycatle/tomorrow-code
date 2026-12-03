//! What a Claude Code plugin brings to the skills, commands and agents of a session: its folders,
//! the name that prefixes theirs (`plugin:skill`), and the variables its files use.

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `${CLAUDE_PLUGIN_ROOT}` and `${CLAUDE_PLUGIN_DATA}` of one plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginVars {
    root: String,
    data: String,
}

impl PluginVars {
    pub fn new(root: &Path, data: &Path) -> Self {
        Self {
            root: root.display().to_string(),
            data: data.display().to_string(),
        }
    }

    /// `text` with the plugin's variables in place.
    pub fn expand(&self, text: &str) -> String {
        text.replace("${CLAUDE_PLUGIN_ROOT}", &self.root)
            .replace("${CLAUDE_PLUGIN_DATA}", &self.data)
    }
}

/// The folders, or files, a plugin keeps its definitions in: what its manifest names, else its
/// `skills`, `commands` and `agents` folders.
#[derive(Debug, Clone, Default)]
pub struct PluginFolders {
    /// Folders of skill folders, or skill folders themselves (with a `SKILL.md`).
    pub skills: Vec<PathBuf>,
    /// Folders of commands, or `.md` files.
    pub commands: Vec<PathBuf>,
    /// Folders of agents, or `.md` files.
    pub agents: Vec<PathBuf>,
}

/// A plugin, as the skills, commands and agents read it.
#[derive(Debug, Clone)]
pub struct PluginParts {
    name: String,
    vars: Arc<PluginVars>,
    folders: PluginFolders,
}

impl PluginParts {
    /// `name` is the plugin's, which prefixes the names of its definitions.
    pub fn new(name: &str, vars: PluginVars, folders: PluginFolders) -> Self {
        Self {
            name: name.to_owned(),
            vars: Arc::new(vars),
            folders,
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Whether the plugin has the skill `plugin:skill`, by its folder or its own `name`.
    pub fn has_skill(&self, name: &str) -> bool {
        crate::skill::plugin_skill_names(self)
            .iter()
            .any(|known| known == name)
    }

    pub(crate) fn vars(&self) -> &Arc<PluginVars> {
        &self.vars
    }

    pub(crate) fn folders(&self) -> &PluginFolders {
        &self.folders
    }

    /// `plugin:part`, the part cleaned as Claude Code cleans a skill's: what is not a letter, a
    /// digit, `_` or `-` becomes `-`.
    pub(crate) fn qualified(&self, part: &str) -> String {
        let part = part
            .chars()
            .map(
                |ch| match ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                    true => ch,
                    false => '-',
                },
            )
            .collect::<String>();
        format!("{}:{part}", self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variables_are_the_root_and_the_data_folder() {
        let vars = PluginVars::new(Path::new("/p/root"), Path::new("/p/data"));
        assert_eq!(
            vars.expand("${CLAUDE_PLUGIN_ROOT}/bin and ${CLAUDE_PLUGIN_DATA} ${OTHER}"),
            "/p/root/bin and /p/data ${OTHER}"
        );
    }

    #[test]
    fn a_qualified_name_is_cleaned_as_claude_code_cleans_it() {
        let parts = PluginParts::new(
            "demo",
            PluginVars::new(Path::new("/r"), Path::new("/d")),
            PluginFolders::default(),
        );
        assert_eq!(parts.qualified("hello world.v2"), "demo:hello-world-v2");
    }
}

//! `tmrw agent`: the catalogue of the subagent definitions, and the creation of one.

use std::io::Write;
use std::path::{Path, PathBuf};

use tmrw_tools::{ExtensionRoots, load_agents};

use crate::cli::{AgentCommand, AgentScope};

/// The folder an agent definition is created in, and the directories it is read from.
pub struct AgentCatalogue {
    cwd: PathBuf,
    config: PathBuf,
    home: Option<PathBuf>,
}

impl AgentCatalogue {
    pub fn new(cwd: PathBuf, config: &Path) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self {
            cwd,
            config: config.to_path_buf(),
            home,
        }
    }

    /// Runs `command`.
    ///
    /// # Errors
    /// The output cannot be written, or the definition cannot be created.
    pub fn run(&self, command: &AgentCommand, out: &mut impl Write) -> Result<(), String> {
        match command {
            AgentCommand::List => self.list(out),
            AgentCommand::Create {
                name,
                description,
                prompt,
                scope,
            } => self.create(name, description, prompt, *scope, out),
        }
        .map_err(|error| error.to_string())
    }

    fn list(&self, out: &mut impl Write) -> std::io::Result<()> {
        let dirs: Vec<PathBuf> = std::iter::once(self.config.clone())
            .chain(
                self.home
                    .iter()
                    .flat_map(|home| [home.join(".agents"), home.join(".claude")]),
            )
            .collect();
        for def in load_agents(&ExtensionRoots::new(&self.cwd, &dirs)) {
            let origin = def
                .file
                .as_ref()
                .map_or("built-in".into(), |file| file.display().to_string());
            writeln!(out, "{}: {} ({origin})", def.name, def.description)?;
        }
        Ok(())
    }

    fn create(
        &self,
        name: &str,
        description: &str,
        prompt: &str,
        scope: AgentScope,
        out: &mut impl Write,
    ) -> std::io::Result<()> {
        let valid = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(std::io::Error::other(
                "the name holds letters, digits, - and _ only",
            ));
        }
        let root = match scope {
            AgentScope::Project => self.cwd.join(".tmrw"),
            AgentScope::User => self.config.clone(),
        };
        let file = root.join("agents").join(format!("{name}.md"));
        if file.exists() {
            return Err(std::io::Error::other(format!(
                "{} already exists",
                file.display()
            )));
        }
        std::fs::create_dir_all(root.join("agents"))?;
        let description = description.replace('\n', " ");
        std::fs::write(
            &file,
            format!("---\nname: {name}\ndescription: {description:?}\n---\n\n{prompt}\n"),
        )?;
        writeln!(out, "Created {}", file.display())
    }
}

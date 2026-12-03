//! The agents of the `/agents` dialog: those of the session by source, and the files it writes
//! and deletes in `.claude/agents` of the project or of the user, as Claude Code does.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tmrw_tools::{AgentDef, builtin_agents, parse_agent};
use tmrw_tui::{AgentDraft, AgentRow, AgentSource};

#[derive(Debug, Clone)]
pub(crate) struct AgentFiles {
    agents: Arc<Mutex<Vec<AgentDef>>>,
    project_dir: PathBuf,
    user_dir: Option<PathBuf>,
}

impl AgentFiles {
    /// The agents of the session; new ones go to `.claude/agents` of `project_root`, or to
    /// `agents` of `config_dir` (`~/.claude`).
    pub(crate) fn new(
        agents: Vec<AgentDef>,
        project_root: &Path,
        config_dir: Option<&Path>,
    ) -> Self {
        Self {
            agents: Arc::new(Mutex::new(agents)),
            project_dir: project_root.join(".claude").join("agents"),
            user_dir: config_dir.map(|dir| dir.join("agents")),
        }
    }

    pub(crate) fn dir(&self, personal: bool) -> Option<PathBuf> {
        match personal {
            true => self.user_dir.clone(),
            false => Some(self.project_dir.clone()),
        }
    }

    pub(crate) fn rows(&self) -> Vec<AgentRow> {
        let builtin: Vec<String> = builtin_agents()
            .into_iter()
            .map(|agent| agent.name)
            .collect();
        self.agents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|agent| AgentRow {
                name: agent.name.clone(),
                description: agent.description.clone(),
                source: self.source(agent, &builtin),
                file: agent.file.clone(),
                tools: agent.tools.clone(),
                model: agent.model.clone(),
                color: agent.color.clone(),
                prompt: agent.prompt.clone(),
            })
            .collect()
    }

    fn source(&self, agent: &AgentDef, builtin: &[String]) -> AgentSource {
        match &agent.file {
            None if builtin.contains(&agent.name) => AgentSource::BuiltIn,
            None => AgentSource::Cli,
            Some(_) if agent.name.contains(':') => AgentSource::Plugin,
            Some(file)
                if self
                    .user_dir
                    .as_ref()
                    .is_some_and(|dir| file.starts_with(dir)) =>
            {
                AgentSource::User
            }
            Some(_) => AgentSource::Project,
        }
    }

    /// Writes `<name>.md` with the frontmatter of `draft` and a system prompt to fill in.
    pub(crate) fn create(&self, draft: &AgentDraft) -> Result<PathBuf, String> {
        let dir = self
            .dir(draft.personal)
            .ok_or("no user configuration folder")?;
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let file = dir.join(format!("{}.md", draft.name));
        if file.exists() {
            return Err(format!("{} already exists", file.display()));
        }
        let description = serde_json::to_string(&draft.description).map_err(|e| e.to_string())?;
        let text = format!(
            "---\nname: {}\ndescription: {description}\n---\n\nYou are {}. Describe here what the agent does, how and what it returns.\n",
            draft.name, draft.name
        );
        std::fs::write(&file, &text).map_err(|error| error.to_string())?;
        if let Some(agent) = parse_agent(&text) {
            self.agents
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(AgentDef {
                    file: Some(file.clone()),
                    ..agent
                });
        }
        Ok(file)
    }

    /// Deletes the file of the agent `name`.
    pub(crate) fn delete(&self, name: &str) -> Result<(), String> {
        let mut agents = self.agents.lock().unwrap_or_else(PoisonError::into_inner);
        let at = agents
            .iter()
            .position(|agent| agent.name == name)
            .ok_or_else(|| format!("no agent {name}"))?;
        let file = agents[at].file.clone().ok_or("the agent has no file")?;
        std::fs::remove_file(&file).map_err(|error| error.to_string())?;
        agents.remove(at);
        Ok(())
    }
}

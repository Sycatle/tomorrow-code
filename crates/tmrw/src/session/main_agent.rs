//! `--agent`: the main conversation runs as one of the session's agents, with its prompt, its
//! tools and its model, as in Claude Code 2.1.330.

use std::path::Path;

use tmrw_context::AgentMemory;
use tmrw_provider::{ANTHROPIC, ClaudeModel, route};
use tmrw_tools::{AgentDef, StructuredOutput, ToolRegistry};

use clap::ValueEnum;

use crate::cli::PermissionMode;

/// The agent the main conversation runs as.
#[derive(Debug, Clone)]
pub(crate) struct MainAgent(AgentDef);

impl MainAgent {
    /// The agent the main conversation runs as: `--agent`, else the `agent` of the settings
    /// files `layers` reads, the most specific first.
    pub(crate) fn chosen(
        flag: Option<&str>,
        root: &Path,
        config_dir: Option<&Path>,
        layers: &tmrw_policy::SettingLayers,
    ) -> Option<(String, bool)> {
        if let Some(name) = flag {
            return Some((name.to_owned(), true));
        }
        let found = layers.apply(tmrw_policy::SettingsFiles::read(root, config_dir?));
        found.files().iter().rev().find_map(|file| {
            let json = serde_json::from_str::<serde_json::Value>(file.json()).ok()?;
            let name = json.get("agent")?.as_str()?.trim();
            (!name.is_empty()).then(|| (name.to_owned(), false))
        })
    }

    /// The agent `name` among `agents`: its own name, or the last part of a plugin's
    /// (`plugin:name`), as Claude Code finds it.
    ///
    /// # Errors
    /// Claude Code's message when no agent answers to `name`.
    pub(crate) fn pick(agents: &[AgentDef], name: &str) -> Result<Self, String> {
        let suffix = format!(":{name}");
        agents
            .iter()
            .find(|agent| agent.name == name)
            .or_else(|| agents.iter().find(|agent| agent.name.ends_with(&suffix)))
            .map(|agent| Self(agent.clone()))
            .ok_or_else(|| {
                let names = agents
                    .iter()
                    .map(|agent| agent.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let names = if names.is_empty() { "(none)" } else { &names };
                format!("--agent '{name}' not found. Available agents: {names}")
            })
    }

    /// The system prompt of the main conversation: the agent's, then the memory it keeps
    /// (`memory:`), read from `config_dir` or the project of `cwd`.
    pub(crate) fn prompt(&self, config_dir: Option<&Path>, cwd: &Path) -> String {
        let memory = self.0.memory.and_then(|scope| {
            let dir = scope.dir(&self.0.name, config_dir, cwd)?;
            Some(AgentMemory::new(dir, scope.guideline()).prompt())
        });
        self.0.instructions(memory.as_deref())
    }

    /// The model the agent names, when the session's provider serves it: a Claude alias under a
    /// Claude model, or a full name of the same provider. `None` keeps the session's model.
    pub(crate) fn model(&self, session: &str) -> Option<String> {
        let named = self.0.model.as_deref().map(str::trim)?;
        if named.is_empty() || named == "inherit" {
            return None;
        }
        let provider = route(session);
        match ClaudeModel::alias(named) {
            Some(alias) => (provider == ANTHROPIC).then(|| alias.to_owned()),
            None => (route(named) == provider).then(|| named.to_owned()),
        }
    }

    /// The agent's name.
    pub(crate) fn name(&self) -> &str {
        &self.0.name
    }

    /// `initialPrompt`: the first user turn of a new session, before what the person typed.
    pub(crate) fn initial_prompt(&self) -> Option<&str> {
        self.0.initial_prompt.as_deref()
    }

    /// `permissionMode`: the mode the session starts in, unless the command line names one.
    pub(crate) fn permission_mode(&self) -> Option<PermissionMode> {
        PermissionMode::from_str(self.0.permission_mode.as_deref()?, false).ok()
    }

    /// The `hooks` of the agent as `agents` hold it now, once the hooks of an untrusted folder
    /// are held back: they run for the whole session.
    pub(crate) fn hooks_in<'a>(&self, agents: &'a [AgentDef]) -> Option<&'a serde_json::Value> {
        agents
            .iter()
            .find(|agent| agent.name == self.0.name)?
            .hooks
            .as_ref()
    }

    /// Takes out of `tools` those the agent may not use; the structured output of
    /// `--json-schema` stays.
    pub(crate) fn restrict(&self, tools: &mut ToolRegistry) {
        let agent = self.0.clone();
        tools.retain(move |name| name == StructuredOutput::NAME || agent.allows(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str, model: Option<&str>) -> AgentDef {
        AgentDef {
            name: name.into(),
            description: "d".into(),
            prompt: format!("You are {name}."),
            model: model.map(Into::into),
            ..AgentDef::default()
        }
    }

    #[test]
    fn an_agent_is_found_by_its_name_or_the_end_of_a_plugins() {
        let agents = [agent("reviewer", None), agent("tools:linter", None)];
        assert_eq!(
            MainAgent::pick(&agents, "reviewer").unwrap().0.name,
            "reviewer"
        );
        assert_eq!(
            MainAgent::pick(&agents, "linter").unwrap().0.name,
            "tools:linter"
        );
        assert_eq!(
            MainAgent::pick(&agents, "nobody").unwrap_err(),
            "--agent 'nobody' not found. Available agents: reviewer, tools:linter"
        );
        assert_eq!(
            MainAgent::pick(&[], "nobody").unwrap_err(),
            "--agent 'nobody' not found. Available agents: (none)"
        );
    }

    #[test]
    fn the_agents_model_is_taken_when_the_sessions_provider_serves_it() {
        let model = |named| MainAgent(agent("a", named)).model("claude-opus-5-5");
        assert_eq!(model(Some("haiku")).as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(
            model(Some("claude-sonnet-5-5")).as_deref(),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(model(Some("inherit")), None);
        assert_eq!(model(None), None);
        assert_eq!(model(Some("gpt-5.5")), None, "another provider");
        let gpt = MainAgent(agent("a", Some("haiku")));
        assert_eq!(gpt.model("gpt-5.5"), None);
    }

    #[test]
    fn the_prompt_is_the_agents_without_the_briefing_of_task() {
        let main = MainAgent(agent("a", None));
        assert_eq!(main.prompt(None, Path::new("/work")), "You are a.");
    }
}

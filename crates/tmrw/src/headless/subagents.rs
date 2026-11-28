//! The tools of a headless session and what its subagents need from the host: their journal and
//! the same guarded tools as the main conversation, so that the parent's permissions apply to
//! every call a subagent makes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use tmrw_core::{Child, SubagentHost, Subagents};
use tmrw_mcp::McpTool;
use tmrw_provider::Provider;
use tmrw_store::Journal;
use tmrw_tools::{
    Background, Bash, Edit, FileState, Glob, Grep, NotebookEdit, Read, Shells, Skill, SkillDef,
    SubagentRun, Task, TaskStop, TodoList, TodoWrite, Tool, ToolRegistry, WebFetch, WebSearch,
    load_agents, load_skills,
};

use super::permissions::{Guarded, Permissions};
use super::recorder::Recorder;

/// The small model WebFetch uses to read a page.
const FETCH_MODEL: &str = "claude-haiku-4-5";

/// The tools of the main conversation, `Task` then `ToolSearch` last, and the deferred `mcp` tools
/// after them. Subagents get the same tools, in the same order, from [`Host::tools`], so that one
/// with all of them reads the parent's cached prefix; the `mcp` tools they inherit are deferred too.
/// `config_dir` is where the user's skills live. The commands that Bash starts in the background
/// run in the returned [`Shells`]: the caller kills what is left when the session ends.
pub fn registry(
    cwd: &Path,
    config_dir: Option<&Path>,
    journal: &Path,
    provider: &Arc<dyn Provider>,
    permissions: &Permissions,
    bash: Bash,
    mcp: Vec<McpTool>,
) -> (ToolRegistry, Arc<Shells>) {
    let background = Background::new();
    let shells = Shells::announced(tmrw_tools::scratch_dir().join("tasks"), background.clone());
    let host = Arc::new(Host {
        cwd: cwd.to_path_buf(),
        journal: journal.to_path_buf(),
        provider: provider.clone(),
        permissions: permissions.clone(),
        bash: bash.with_shells(shells.clone()),
        shells: shells.clone(),
        skills: load_skills(cwd, config_dir),
        mcp,
    });
    let runner = Subagents::new(host.clone(), background.clone());
    let agents = load_agents(cwd, config_dir);
    let task: Arc<dyn Tool> = Arc::new(Guarded::new(
        Task::new(background.clone(), runner.clone(), agents),
        permissions,
    ));
    runner.install(&task);
    let mut tools = host.tools();
    tools.register_shared(task);
    tools.enable_tool_search();
    tools.set_background(background);
    (tools, shells)
}

struct Host {
    cwd: PathBuf,
    journal: PathBuf,
    provider: Arc<dyn Provider>,
    permissions: Permissions,
    /// Built once from the permissions, so that subagents run in the parent's sandbox.
    bash: Bash,
    shells: Arc<Shells>,
    skills: Vec<SkillDef>,
    mcp: Vec<McpTool>,
}

impl SubagentHost for Host {
    fn tools(&self) -> ToolRegistry {
        let mut tools = ToolRegistry::new();
        let files = FileState::default();
        tools.register(Guarded::new(Read::new(files.clone()), &self.permissions));
        tools.register(Guarded::new(Grep::new(self.cwd.clone()), &self.permissions));
        tools.register(Guarded::new(Glob::new(self.cwd.clone()), &self.permissions));
        tools.register(Guarded::new(self.bash.clone(), &self.permissions));
        tools.register(Guarded::new(Edit::new(files.clone()), &self.permissions));
        tools.register(Guarded::new(
            tmrw_tools::Write::new(files.clone()),
            &self.permissions,
        ));
        tools.register(Guarded::new(
            TodoWrite::new(TodoList::default()),
            &self.permissions,
        ));
        // The page reader calls the raw provider: its tokens stay out of the run's turn statistics.
        tools.register(Guarded::new(
            WebFetch::new(self.provider.clone(), FETCH_MODEL),
            &self.permissions,
        ));
        // WebSearch runs on the API side: the policy decides here whether the request carries it,
        // as nobody could answer a prompt later. It sits before `Task` and `ToolSearch`, which
        // carry the cache breakpoint, so that the position of every tool is the same all session.
        if self.permissions.check("WebSearch", &json!({})).is_ok() {
            tools.register(WebSearch::new(self.permissions.blocked_search_domains()));
        }
        tools.register(Guarded::new(NotebookEdit::new(files), &self.permissions));
        tools.register(Guarded::new(
            TaskStop::new(self.shells.clone()),
            &self.permissions,
        ));
        let skill = Skill::new(self.skills.clone());
        if !skill.is_empty() && self.permissions.check("Skill", &json!({})).is_ok() {
            tools.register(Guarded::new(skill, &self.permissions));
        }
        for tool in &self.mcp {
            tools.register_deferred(Guarded::new(tool.clone(), &self.permissions));
        }
        tools
    }

    fn open(&self, run: &SubagentRun) -> Result<Child, String> {
        let id = super::uuid();
        let cwd = self.cwd.to_string_lossy();
        // One connection per subagent: the journal of the run is not shared between tasks.
        let journal = Journal::open(&self.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        journal
            .open_child_session(&id, &run.parent.session, &cwd)
            .map_err(|error| format!("cannot write the journal: {error}"))?;
        let recorder = Recorder::new(self.provider.clone(), 0, None);
        let session = id.clone();
        let journaled = recorder.clone();
        Ok(Child {
            id,
            provider: recorder,
            system: format!("{}\n\nWorking directory: {cwd}", run.agent.prompt),
            finish: Box::new(move || {
                // A subagent cannot warn the run about a journal that stopped: the main
                // conversation's own writes report it.
                let _ = journaled
                    .take_unjournaled()
                    .iter()
                    .try_for_each(|message| journal.append(&session, message));
            }),
        })
    }
}

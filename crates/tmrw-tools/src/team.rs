//! Agent teams of Claude Code 2.1.330, in-process mode: `TeamCreate` and `TeamDelete`, the team
//! file `teams/<team>/config.json` and the task directory `tasks/<team>/` of the config
//! directory. The teammates are the named subagents the leader launches with `team_name`; they
//! share its task board and write to each other with `SendMessage`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::{Tool, parse_input};

/// The team of the leader, and its files.
pub struct Teams {
    root: PathBuf,
    current: Mutex<Option<String>>,
}

impl Teams {
    /// The teams kept under `root`, `~/.claude` or `$CLAUDE_CONFIG_DIR`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            current: Mutex::new(None),
        }
    }

    /// The config directory of Claude Code.
    pub fn open() -> Option<Self> {
        let root = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".claude")))?;
        Some(Self::new(root))
    }

    /// The team the leader leads now.
    pub fn current(&self) -> Option<String> {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn config(&self, team: &str) -> PathBuf {
        self.root.join("teams").join(team).join("config.json")
    }

    fn create(&self, input: &CreateInput) -> Result<Value, String> {
        let name = input.team_name.trim();
        if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
            return Err(format!("Invalid team name \"{name}\"."));
        }
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(team) = current.as_deref() {
            return Err(format!(
                "Already leading team \"{team}\". A leader can only manage one team at a time. \
                 Use TeamDelete to end the current team before creating a new one."
            ));
        }
        let lead = format!("team-lead@{name}");
        let config = self.config(name);
        let file = json!({
            "name": name,
            "description": input.description,
            "createdAt": now_ms(),
            "leadAgentId": lead,
            "members": [{
                "agentId": lead,
                "name": "team-lead",
                "agentType": input.agent_type.as_deref().unwrap_or("team-lead"),
                "joinedAt": now_ms(),
            }],
        });
        write(&config, &file)?;
        std::fs::create_dir_all(self.root.join("tasks").join(name)).map_err(|e| e.to_string())?;
        *current = Some(name.to_owned());
        Ok(json!({
            "team_name": name,
            "team_file_path": config,
            "lead_agent_id": lead,
        }))
    }

    /// `name` joins the current team as a teammate of `agent_type`.
    pub(crate) fn join(&self, team: &str, name: &str, agent_type: &str) -> Result<(), String> {
        if self.current().as_deref() != Some(team) {
            return Err(format!(
                "Team \"{team}\" does not exist. Call TeamCreate first to create the team."
            ));
        }
        let path = self.config(team);
        let mut file: Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .ok_or_else(|| format!("Team \"{team}\" has no team file."))?;
        let members = file["members"].as_array_mut().ok_or("Bad team file.")?;
        if members.iter().any(|member| member["name"] == name) {
            return Err(format!(
                "A teammate named \"{name}\" is already in team \"{team}\"."
            ));
        }
        members.push(json!({
            "agentId": format!("{name}@{team}"),
            "name": name,
            "agentType": agent_type,
            "joinedAt": now_ms(),
        }));
        write(&path, &file)
    }

    fn delete(&self) -> Result<Value, String> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(team) = current.take() else {
            return Ok(
                json!({"success": true, "message": "No team name found, nothing to clean up"}),
            );
        };
        for dir in ["teams", "tasks"] {
            let _ = std::fs::remove_dir_all(self.root.join(dir).join(&team));
        }
        Ok(json!({
            "success": true,
            "message": format!("Cleaned up directories and worktrees for team \"{team}\""),
            "team_name": team,
        }))
    }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

fn write(path: &Path, file: &Value) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(
        path,
        serde_json::to_string_pretty(file).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct CreateInput {
    team_name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    agent_type: Option<String>,
}

pub struct TeamCreate {
    teams: std::sync::Arc<Teams>,
}

impl TeamCreate {
    pub fn new(teams: std::sync::Arc<Teams>) -> Self {
        Self { teams }
    }
}

impl Tool for TeamCreate {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "TeamCreate".into(),
            description: "Create a team to coordinate multiple agents working on a project. \
                Teams have a 1:1 correspondence with task lists (Team = TaskList).\n\nThis \
                writes the team file and the shared task directory. Then spawn teammates with \
                the Task tool by passing `team_name` and `name`; they share the task list \
                (TaskCreate, TaskList, TaskUpdate) and message each other with SendMessage. A \
                leader manages one team at a time; end it with TeamDelete."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "team_name": {"type": "string", "description": "Name for the new team to create."},
                    "description": {"type": "string", "description": "Team description/purpose."},
                    "agent_type": {"type": "string", "description": "Type/role of the team lead (e.g., \"researcher\", \"test-runner\"). Used for team file and inter-agent coordination."}
                },
                "required": ["team_name"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<CreateInput>("TeamCreate", input)?;
            self.teams.create(&input).map(|out| out.to_string())
        })
    }
}

pub struct TeamDelete {
    teams: std::sync::Arc<Teams>,
}

impl TeamDelete {
    pub fn new(teams: std::sync::Arc<Teams>) -> Self {
        Self { teams }
    }
}

impl Tool for TeamDelete {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "TeamDelete".into(),
            description: "Remove team and task directories when the swarm work is complete. \
                Clears the team context from the current session."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move { self.teams.delete().map(|out| out.to_string()) })
    }
}

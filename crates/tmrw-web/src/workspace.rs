//! What the HTTP API v1 reads of the workspace of the daemon: settings, providers and accounts
//! (no secret), agents, commands, skills, MCP servers, files and git. Everything is read from the
//! crates that own it; the writes of the settings go through the commands the web sends.

use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};
use tmrw_config::{Dirs, Schema, SettingsStore};
use tmrw_mcp::{Control, Status};
use tmrw_provider::AccountRegistry;
use tmrw_tools::{ExtensionRoots, Glob, Grep, Skills, Tool, load_agents};
use tmrw_web_types::{Habits, ImportedAccount, Welcome};
use tokio::process::Command;

/// The aliases of the models, beside the default one.
const ALIASES: [&str; 4] = ["haiku", "sonnet", "opus", "fable"];

/// The most a file read, or a diff, returns.
const READ_MAX: usize = 1 << 20;

pub struct Workspace {
    cwd: PathBuf,
    dirs: Dirs,
    user_roots: Vec<PathBuf>,
    mcp: Option<Control>,
}

impl Workspace {
    /// `user_roots` are the user's directories of agents, commands and skills, the one that wins
    /// first.
    pub fn new(cwd: PathBuf, dirs: Dirs, user_roots: Vec<PathBuf>) -> Self {
        Self {
            cwd,
            dirs,
            user_roots,
            mcp: None,
        }
    }

    #[must_use]
    pub fn with_mcp(self, mcp: Control) -> Self {
        Self {
            mcp: Some(mcp),
            ..self
        }
    }

    pub fn config(&self) -> Result<Value, String> {
        let store = SettingsStore::open(Schema::builtin(), &self.cwd, self.dirs.config());
        let groups = store.list(None).map_err(|error| error.to_string())?;
        let settings: Vec<Value> = groups
            .iter()
            .flat_map(|(_, settings)| settings)
            .map(|setting| {
                json!({
                    "key": setting.setting().key(),
                    "value": setting.value(),
                    "resolved": setting.resolved(),
                    "from": setting.decided_by().map(ToString::to_string),
                })
            })
            .collect();
        Ok(Value::Array(settings))
    }

    fn accounts_json(&self) -> Result<Vec<Value>, String> {
        let registry = AccountRegistry::new(self.dirs.accounts_registry())
            .load()
            .map_err(|error| error.to_string())?;
        Ok(registry
            .accounts
            .iter()
            .map(|account| {
                let mut value = serde_json::to_value(account).unwrap_or(Value::Null);
                if let Some(map) = value.as_object_mut() {
                    map.remove("path");
                }
                value
            })
            .collect())
    }

    /// First launch: the account and the habits already on the machine, and the repositories next
    /// to the working directory.
    pub fn welcome(&self) -> Welcome {
        let count = |value: Value| value.as_array().map_or(0, Vec::len) as u32;
        let home = self.user_roots.first().and_then(|root| root.parent());
        let has = |name: &str| home.is_some_and(|home| home.join(name).exists());
        let account = AccountRegistry::new(self.dirs.accounts_registry())
            .load()
            .ok()
            .and_then(|registry| registry.accounts.into_iter().next())
            .map(|account| ImportedAccount {
                name: account.name,
                plan: format!("{:?}", account.method).to_lowercase(),
                path: account.path.display().to_string(),
            });
        let habits = Habits {
            skills: count(self.skills(false)),
            agents: count(self.agents()),
            mcp: count(self.mcp()),
            claude_md: has("CLAUDE.md"),
            rules: has("rules"),
        };
        let mut found: Vec<String> = self
            .cwd
            .parent()
            .and_then(|parent| std::fs::read_dir(parent).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().join(".git").exists())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        found.sort();
        Welcome {
            account,
            habits: Some(habits),
            found,
        }
    }

    pub fn accounts(&self) -> Result<Value, String> {
        self.accounts_json().map(Value::Array)
    }

    pub fn providers(&self) -> Result<Value, String> {
        let registry = AccountRegistry::new(self.dirs.accounts_registry())
            .load()
            .map_err(|error| error.to_string())?;
        let mut names: Vec<&str> = registry
            .accounts
            .iter()
            .map(|a| a.provider.as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        Ok(Value::Array(
            names
                .into_iter()
                .map(|provider| {
                    json!({
                        "id": provider,
                        "default_account": registry.default.get(provider),
                        "accounts": registry.of(provider).iter().map(|a| &a.name).collect::<Vec<_>>(),
                    })
                })
                .collect(),
        ))
    }

    pub fn models(&self) -> Value {
        let default = tmrw_config::default_model();
        let mut models = vec![json!({"id": default, "default": true})];
        models.extend(ALIASES.map(|alias| json!({"id": alias, "default": false})));
        Value::Array(models)
    }

    fn roots(&self) -> ExtensionRoots {
        ExtensionRoots::new(&self.cwd, &self.user_roots)
    }

    pub fn agents(&self) -> Value {
        Value::Array(
            load_agents(&self.roots())
                .into_iter()
                .map(|agent| {
                    json!({
                        "name": agent.name,
                        "description": agent.description,
                        "model": agent.model,
                        "tools": agent.tools,
                        "file": agent.file,
                    })
                })
                .collect(),
        )
    }

    /// The skills, or with `commands` the commands: the skills and commands the user may invoke.
    pub fn skills(&self, commands: bool) -> Value {
        let skills = Skills::load(&self.roots());
        let names = skills.skill_names();
        let invocable = skills.command_names();
        Value::Array(
            skills
                .iter()
                .filter(|def| invocable.iter().any(|name| name == def.name()))
                .filter(|def| commands != names.iter().any(|name| name == def.name()))
                .map(|def| {
                    json!({
                        "name": def.name(),
                        "description": def.description(),
                        "bundled": def.is_bundled(),
                        "file": def.file(),
                    })
                })
                .collect(),
        )
    }

    pub fn mcp(&self) -> Value {
        Value::Array(
            self.mcp
                .iter()
                .flat_map(Control::servers)
                .map(|server| {
                    let mut entry = json!({
                        "name": server.name,
                        "scope": format!("{:?}", server.scope).to_lowercase(),
                        "status": server.status.name(),
                    });
                    match server.status {
                        Status::Reconnecting { attempt, next_in } => {
                            entry["restarting"] = json!({
                                "attempt": attempt,
                                "next_in_s": next_in.map(|wait| wait.as_secs()),
                            });
                        }
                        Status::Failed(why) => entry["error"] = json!(why),
                        _ => {}
                    }
                    entry
                })
                .collect(),
        )
    }

    /// Connects a server, enabled again if it was cut, or restarts it now if it was not;
    /// `None` for an undeclared server.
    pub async fn connect(&self, name: &str) -> Result<Option<Value>, String> {
        let Some(mcp) = &self.mcp else {
            return Ok(None);
        };
        let status = match mcp.status(name) {
            None => None,
            Some(Status::Disabled) => mcp.enable(name).await?,
            Some(_) => mcp.reconnect(name).await,
        };
        Ok(status.map(|status| json!({"name": name, "status": status.name()})))
    }

    /// Cuts a server; `false` for an undeclared server.
    pub fn disconnect(&self, name: &str) -> Result<bool, String> {
        self.mcp.as_ref().map_or(Ok(false), |mcp| mcp.disable(name))
    }

    pub async fn find_files(&self, pattern: &str) -> Result<String, String> {
        Glob::new(self.cwd.clone())
            .call(json!({"pattern": pattern}))
            .await
    }

    pub async fn find_text(&self, pattern: &str) -> Result<String, String> {
        Grep::new(self.cwd.clone())
            .call(json!({"pattern": pattern, "output_mode": "content", "-n": true}))
            .await
    }

    /// A file of the project, cut at 1 MiB.
    pub async fn read(&self, path: &str) -> Result<String, String> {
        let relative = Path::new(path);
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(format!("not a path inside the project: {path}"));
        }
        let bytes = tokio::fs::read(self.cwd.join(relative))
            .await
            .map_err(|error| error.to_string())?;
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(READ_MAX)]);
        Ok(text.into_owned())
    }

    /// `git status` of the project: the branch and the changed files.
    pub async fn status(&self) -> Result<Value, String> {
        let out = self.git(&["status", "--porcelain=v1", "--branch"]).await?;
        let mut lines = out.lines();
        let branch = lines
            .next()
            .and_then(|line| line.strip_prefix("## "))
            .unwrap_or_default()
            .to_owned();
        let files: Vec<Value> = lines
            .filter(|line| line.len() > 3)
            .map(|line| json!({"status": line[..2].trim(), "path": &line[3..]}))
            .collect();
        Ok(json!({"branch": branch, "files": files}))
    }

    /// The diff of the working tree against `HEAD`, cut at 1 MiB.
    pub async fn diff(&self) -> Result<String, String> {
        let mut diff = self.git(&["diff", "HEAD"]).await?;
        let mut end = READ_MAX.min(diff.len());
        while !diff.is_char_boundary(end) {
            end -= 1;
        }
        diff.truncate(end);
        Ok(diff)
    }

    async fn git(&self, args: &[&str]) -> Result<String, String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(&self.cwd)
            .output()
            .await
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }
}

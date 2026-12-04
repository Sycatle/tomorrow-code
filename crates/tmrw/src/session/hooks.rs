//! The hooks of a session (`tmrw-hooks`): which settings files may define them, and the tool
//! events of Claude Code around each call (`PreToolUse`, `PermissionRequest`, `PostToolUse`,
//! `PostToolUseFailure`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_context::{Instructions, LazyLoad};
use tmrw_core::ModelSwitch;
use tmrw_hooks::{
    Fire, HookEnv, HookEvent, HookLine, HookObserver, HookSet, Hooks, Judge, ModeSource, Origin,
    Outcome, RequestVerdict, SwitchVerdict,
};
use tmrw_policy::{Mode, Policy, SettingsFiles, Source};
use tmrw_provider::ToolSpec;
use tmrw_provider::{ResultBlock, ToolContent};
use tmrw_tools::{
    BashEditDiff, CALLER, Caller, CompletionGate, CreationGate, Failure, Skill, Skills,
    TaskSummary, Tool,
};

use super::subagents::Extensions;
use crate::trust::{FolderTrust, Kind};

/// Where the settings files of a session are.
pub struct HookSources<'a> {
    pub cwd: &'a Path,
    /// The project root: the git repository that holds `cwd`, else `cwd`.
    pub root: &'a Path,
    pub home: Option<&'a Path>,
    /// `~/.claude`, or `$CLAUDE_CONFIG_DIR`.
    pub config_dir: Option<&'a Path>,
    /// `~/.config/tmrw`.
    pub tmrw_dir: Option<&'a Path>,
    /// `CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`, or the default.
    pub stop_continuations: u32,
    /// What hears each hook run, for `--include-hook-events`.
    pub observer: Option<Arc<dyn HookObserver>>,
    /// The skill and agent files whose hooks wait for the folder's trust, for the warning.
    pub held_back: &'a [PathBuf],
    /// The plugins that have hooks, each with its hooks files: they come after the settings'.
    pub plugins: &'a [(tmrw_hooks::Plugin, Vec<Value>)],
    /// What calls the MCP tools of `mcp_tool` hooks.
    pub mcp: Option<Arc<dyn tmrw_hooks::McpCaller>>,
    /// The hooks an SDK host declared.
    pub host: Option<&'a crate::headless::HostHooks>,
    /// The levels `--setting-sources` reads, and `--settings`.
    pub layers: &'a tmrw_policy::SettingLayers,
    /// `CLAUDE_ENV_FILE`, which the Bash commands source.
    pub env_file: Option<&'a Path>,
    /// The sandbox's network gate, when commands run in one.
    pub network: Option<Arc<dyn tmrw_sandbox::Gate>>,
}

/// The hook runs a headless run in `stream-json` prints, kept until it prints them: all of them
/// with `--include-hook-events`, else those of `SessionStart` and `Setup`, as `claude -p` does.
#[derive(Debug, Default)]
pub struct HookLog {
    lines: std::sync::Mutex<Vec<HookLine>>,
    all: bool,
}

impl HookLog {
    pub fn new(all: bool) -> Self {
        Self {
            lines: std::sync::Mutex::default(),
            all,
        }
    }

    /// The runs heard since, taken.
    pub fn take(&self) -> Vec<HookLine> {
        std::mem::take(&mut *self.lines.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

impl HookObserver for HookLog {
    fn observe(&self, line: HookLine) {
        let event = match &line {
            HookLine::Started { event, .. }
            | HookLine::Progress { event, .. }
            | HookLine::Response { event, .. } => *event,
        };
        if self.all || matches!(event, HookEvent::SessionStart | HookEvent::Setup) {
            self.lines
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(line);
        }
    }
}

/// The tool events of a session's hooks.
#[derive(Debug, Clone, Default)]
pub struct ToolHooks {
    hooks: Hooks,
    cwd: PathBuf,
}

impl ToolHooks {
    /// Reads the `hooks` of the settings files of Claude Code and tmrw, user ones first.
    ///
    /// The hooks of the project's files, which a cloned repository brings, run as far as `trust`
    /// lets them: `-p` runs every hook, as `claude -p` does; at the terminal, those the person
    /// did not trust are held back, with a warning.
    pub fn load(
        sources: &HookSources<'_>,
        trust: &FolderTrust,
        transcript: Option<PathBuf>,
        mode: Arc<dyn ModeSource>,
        judge: Arc<dyn Judge>,
        extensions: &Extensions,
        warnings: &mut Vec<String>,
    ) -> Self {
        let mut held_back = sources
            .held_back
            .iter()
            .map(|file| file.display().to_string())
            .collect::<Vec<_>>();
        let mut found = Vec::new();
        if let Some(config_dir) = sources.config_dir {
            let mut files = sources
                .layers
                .apply(SettingsFiles::read(sources.root, config_dir));
            held_back.extend(
                trust
                    .sift(&mut files, &[Kind::Hook])
                    .iter()
                    .map(|file| file.display().to_string()),
            );
            found.push(files);
        }
        if let Some(tmrw_dir) = sources.tmrw_dir {
            found.push(
                sources
                    .layers
                    .apply_user(SettingsFiles::read_user_tmrw(tmrw_dir)),
            );
        }
        let mut files = found
            .iter()
            .flat_map(SettingsFiles::files)
            .collect::<Vec<_>>();
        // From the least specific to the most, as `disableAllHooks` wants.
        files.sort_by_key(|file| match file.source() {
            Source::User => 0,
            Source::Project => 1,
            Source::Local | Source::Cli => 2,
        });
        let managed =
            std::fs::read_to_string(tmrw_context::managed_dir().join("managed-settings.json"))
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        // `allowManagedHooksOnly`: only the managed hooks and the plugins it enables run.
        let managed_only = managed
            .as_ref()
            .is_some_and(|managed| managed["allowManagedHooksOnly"].as_bool() == Some(true));
        let mut set = HookSet::default();
        if managed_only {
            files.clear();
        }
        for file in files {
            let Ok(settings) = serde_json::from_str::<Value>(file.json()) else {
                // The policy refuses every call over a file it cannot read, and says so.
                continue;
            };
            for warning in set.add_settings(Origin::Settings(file.source()), &settings) {
                warnings.push(format!("{}: {warning}", file.path().display()));
            }
        }
        if let Some(managed) = &managed {
            // The most specific level: it wins over the files above.
            for warning in set.add_settings(Origin::Settings(Source::Cli), managed) {
                warnings.push(format!("managed-settings.json: {warning}"));
            }
        }
        // The hooks of the enabled plugins come after those of the settings.
        for (plugin, files) in sources.plugins {
            let imposed = managed.as_ref().is_some_and(|managed| {
                managed["enabledPlugins"][plugin.id()].as_bool() == Some(true)
            });
            if managed_only && !imposed {
                continue;
            }
            for hooks in files {
                warnings.extend(set.add_plugin(plugin, hooks));
            }
        }
        if let Some(host) = sources.host {
            warnings.extend(set.add_host(&host.hooks, &host.caller));
        }
        // The hooks of skills and agents join the conversation that uses them; the harness has
        // already held back those of the project's files.
        let mut scoped = false;
        let mut check = |hooks: Option<&Value>, origin: Origin, file: Option<&Path>| {
            let Some(value) = hooks else { return };
            let file = file.map_or_else(String::new, |file| file.display().to_string());
            let mut found = HookSet::default();
            warnings.extend(
                found
                    .add_frontmatter(origin, value)
                    .into_iter()
                    .map(|warning| format!("{file}: {warning}")),
            );
            scoped |= !found.is_empty();
        };
        for skill in extensions.skills.iter() {
            let origin = Origin::Skill(skill.name().into());
            check(skill.hooks(), origin, Some(skill.file()));
        }
        for agent in &extensions.agents {
            let origin = Origin::Agent(agent.name.as_str().into());
            check(agent.hooks.as_ref(), origin, agent.file.as_deref());
        }
        if scoped {
            set.expect_scoped();
        }
        if !held_back.is_empty() {
            warnings.push(format!(
                "the hooks of {} do not run: this folder is not trusted",
                held_back.join(", ")
            ));
        }
        let env = HookEnv {
            cwd: sources.cwd.to_path_buf(),
            project_dir: sources.cwd.to_path_buf(),
            spill_dir: tmrw_tools::scratch_dir().join("hooks"),
            env_file: sources.env_file.map(Path::to_path_buf),
            titles: transcript.clone().map(|journal| {
                Arc::new(super::titles::HookTitles::new(
                    journal,
                    sources.cwd.display().to_string(),
                )) as Arc<dyn tmrw_hooks::SessionTitles>
            }),
            transcript: transcript.map(|journal| {
                Arc::new(super::transcripts::JournalTranscripts::new(
                    journal,
                    sources.cwd.display().to_string(),
                )) as Arc<dyn tmrw_hooks::Transcripts>
            }),
            mode: Some(mode),
            stop_continuations: sources.stop_continuations,
            judge: Some(judge),
            mcp: sources.mcp.clone(),
            observer: sources.observer.clone(),
            network: sources.network.clone(),
        };
        let conditions = Policy::new(Mode::Default, sources.cwd, sources.home);
        Self {
            hooks: Hooks::new(set, env, conditions),
            cwd: sources.cwd.to_path_buf(),
        }
    }

    /// The hooks themselves, for the events of the core.
    pub fn hooks(&self) -> &Hooks {
        &self.hooks
    }

    pub fn listens(&self, event: HookEvent) -> bool {
        self.hooks.listens(event)
    }

    /// Whether some hook listens to a tool event: when none does, a call needs nothing of them.
    pub fn listens_to_tools(&self) -> bool {
        [
            HookEvent::PreToolUse,
            HookEvent::PermissionRequest,
            HookEvent::PostToolUse,
            HookEvent::PostToolUseFailure,
        ]
        .into_iter()
        .any(|event| self.listens(event))
    }

    /// The tool events of the call `caller` makes, in `cwd`, the directory of the session's
    /// shell; `None` is where the session started.
    pub fn for_call(&self, caller: Caller, cwd: Option<PathBuf>) -> CallHooks<'_> {
        CallHooks {
            cwd: cwd.unwrap_or_else(|| self.cwd.clone()),
            hooks: self,
            caller,
        }
    }
}

/// The tool events of one call: its session and the id of its `tool_use` block.
pub struct CallHooks<'a> {
    hooks: &'a ToolHooks,
    caller: Caller,
    /// Where the call runs: what `cwd` says and relative paths are relative to.
    cwd: PathBuf,
}

impl CallHooks<'_> {
    pub fn listens(&self, event: HookEvent) -> bool {
        self.hooks.listens(event)
    }

    /// The input of a tool event: the session, the directory of the call, the tool, its input
    /// with absolute file paths, and the id of the call.
    fn tool_event(&self, event: HookEvent, tool: &str, input: &Value) -> Fire {
        // A subagent's calls carry its id: the hooks of its skills and its agent join.
        let mut fire = Fire::new(event, &self.caller.session)
            .scope(&self.caller.session)
            .cwd(&self.cwd)
            .tool_call(tool, &self.absolute_paths(input));
        if let Some(prompt) = &self.caller.prompt_id {
            fire = fire.field("prompt_id", prompt.to_string());
        }
        if let Some(effort) = self.caller.effort {
            fire = fire.field("effort", json!({ "level": effort.as_str() }));
        }
        if let Some(kind) = &self.caller.agent_type {
            fire = fire
                .field("agent_id", self.caller.session.to_string())
                .field("agent_type", kind.to_string());
        }
        match event {
            HookEvent::PermissionRequest => fire,
            _ => fire.field("tool_use_id", self.caller.call.to_string()),
        }
    }

    /// `file_path` and `notebook_path` made absolute, as Claude Code gives them to hooks: a hook
    /// that matches on paths cannot be bypassed by a relative spelling.
    fn absolute_paths(&self, input: &Value) -> Value {
        let mut input = input.clone();
        for key in ["file_path", "notebook_path"] {
            if let Some(path) = input.get(key).and_then(Value::as_str)
                && Path::new(path).is_relative()
            {
                input[key] = self.cwd.join(path).display().to_string().into();
            }
        }
        input
    }

    pub async fn pre_tool_use(&self, tool: &str, input: &Value) -> Outcome {
        let fire = self.tool_event(HookEvent::PreToolUse, tool, input);
        self.hooks.hooks.fire(fire).await
    }

    /// `suggestion` is the allow rule the person would be offered, which the hooks read in
    /// `permission_suggestions`.
    pub async fn permission_request(
        &self,
        tool: &str,
        input: &Value,
        suggestion: Option<&str>,
    ) -> Option<RequestVerdict> {
        let suggestions = suggestion
            .map(permission_suggestion)
            .into_iter()
            .collect::<Vec<_>>();
        let fire = self
            .tool_event(HookEvent::PermissionRequest, tool, input)
            .field("permission_suggestions", suggestions);
        self.hooks.hooks.fire(fire).await.request_verdict().cloned()
    }

    /// `Notification` of type `permission_prompt`, as the question about `tool` goes to the
    /// person. Nothing waits for the hooks and none decides anything.
    pub fn permission_prompt(&self, tool: &str) {
        notify(
            &self.hooks.hooks,
            &self.caller.session,
            "permission_prompt",
            &format!("Claude needs your permission to use {tool}"),
            Some("Permission needed"),
        );
    }

    /// `Notification` of type `agent_needs_input`, as the model asks the person a question
    /// (`AskUserQuestion`, `request_user_input`). Nothing waits for the hooks.
    pub fn needs_input(&self) {
        notify(
            &self.hooks.hooks,
            &self.caller.session,
            "agent_needs_input",
            "Claude has a question for you",
            Some("Input needed"),
        );
    }

    /// `PermissionDenied`, after a refusal that no person or rule gave: the judge's in mode `on`.
    /// What the model reads after the refusal: a hook's `retry: true` and its context.
    pub async fn permission_denied(&self, tool: &str, input: &Value, reason: &str) -> Vec<String> {
        let mut fire = self
            .tool_event(HookEvent::PermissionDenied, tool, input)
            .field("reason", reason);
        if let Some(server) = tool
            .strip_prefix("mcp__")
            .and_then(|rest| rest.split_once("__"))
            .map(|(server, _)| server)
        {
            fire = fire.field("mcp_server", json!({ "name": server, "source": "dynamic" }));
        }
        self.hooks.hooks.fire(fire).await.reminders()
    }

    pub async fn post_tool_use(
        &self,
        tool: &str,
        input: &Value,
        response: &ToolContent,
        edits: Option<&BashEditDiff>,
        duration: Duration,
    ) -> Outcome {
        let absolute = self.absolute_paths(input);
        let fire = self
            .tool_event(HookEvent::PostToolUse, tool, input)
            .field(
                "tool_response",
                tool_response(tool, &absolute, response, edits, duration),
            )
            .field("duration_ms", millis(duration));
        self.hooks.hooks.fire(fire).await
    }

    pub async fn post_tool_use_failure(
        &self,
        tool: &str,
        input: &Value,
        error: &str,
        duration: Duration,
    ) -> Outcome {
        let fire = self
            .tool_event(HookEvent::PostToolUseFailure, tool, input)
            .field("error", error)
            .field("is_interrupt", false)
            .field("duration_ms", millis(duration));
        self.hooks.hooks.fire(fire).await
    }
}

/// An allow rule, `Tool(content)` or `Tool`, as a permission update entry that would keep it in
/// the local settings.
pub(super) fn permission_suggestion(rule: &str) -> Value {
    let rule = match rule.split_once('(') {
        Some((tool, content)) => json!({
            "toolName": tool,
            "ruleContent": content.strip_suffix(')').unwrap_or(content),
        }),
        None => json!({ "toolName": rule }),
    };
    json!({
        "type": "addRules",
        "rules": [rule],
        "behavior": "allow",
        "destination": "localSettings",
    })
}

/// The most `SessionEnd` hooks may take together, whatever their `timeout`s say.
const SESSION_END_BUDGET: Duration = Duration::from_secs(60);

/// `Notification` of `notification_type` in session `session`, in the background: these hooks
/// decide nothing.
pub fn notify(
    hooks: &Hooks,
    session: &str,
    notification_type: &str,
    message: &str,
    title: Option<&str>,
) {
    if !hooks.listens(HookEvent::Notification) {
        return;
    }
    let mut fire = Fire::new(HookEvent::Notification, session)
        .target(notification_type)
        .field("message", message)
        .field("notification_type", notification_type);
    if let Some(title) = title {
        fire = fire.field("title", title);
    }
    let hooks = hooks.clone();
    tokio::spawn(async move {
        let _ = hooks.fire(fire).await;
    });
}

/// `SessionEnd`, as session `session` ends for `reason` (`clear`, `resume`, `other`). Its
/// answer changes nothing; each hook has 1.5 s unless it sets its own `timeout`.
pub async fn session_end(hooks: &Hooks, session: &str, reason: &str) {
    if !hooks.listens(HookEvent::SessionEnd) {
        return;
    }
    let fire = Fire::new(HookEvent::SessionEnd, session)
        .target(reason)
        .field("reason", reason);
    let _ = tokio::time::timeout(SESSION_END_BUDGET, hooks.fire(fire)).await;
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// What `PostToolUse` hooks read as `tool_response`, in the shapes of Claude Code 2.1.330: the
/// output object of Bash (with the files the command changed when the diff is on), of Read,
/// Write, Edit, Grep, Glob, WebFetch, WebSearch, TodoWrite, NotebookEdit and Task as far as the call and its text tell them, the text of the others.
fn tool_response(
    tool: &str,
    input: &Value,
    content: &ToolContent,
    edits: Option<&BashEditDiff>,
    duration: Duration,
) -> Value {
    let text = content.text();
    let field = |key: &str| input.get(key).cloned().unwrap_or(Value::Null);
    let lines = || {
        text.lines()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
    };
    match tool {
        "Bash" => {
            let mut response = json!({
                "stdout": text,
                "stderr": "",
                "interrupted": false,
                "isImage": false,
                "noOutputExpected": false,
            });
            if let Some(edits) = edits {
                response["bashEditDiff"] = json!(edits);
            }
            response
        }
        "Read" => {
            // The text numbers its lines: `<number>\t<line>`.
            let numbered = text
                .lines()
                .filter_map(|line| {
                    let (number, rest) = line.split_once('\t')?;
                    number.trim().parse::<usize>().ok().map(|_| rest)
                })
                .collect::<Vec<_>>();
            let start = input.get("offset").and_then(Value::as_u64).unwrap_or(1);
            let count = numbered.len() as u64;
            json!({
                "type": "text",
                "file": {
                    "filePath": field("file_path"),
                    "content": numbered.join("\n"),
                    "numLines": count,
                    "startLine": start,
                    "totalLines": start.saturating_sub(1) + count,
                },
            })
        }
        "Write" => json!({
            "type": if text.contains("updated") { "update" } else { "create" },
            "filePath": field("file_path"),
            "content": field("content"),
            "structuredPatch": [],
            "originalFile": null,
        }),
        "Edit" => json!({
            "filePath": field("file_path"),
            "oldString": field("old_string"),
            "newString": field("new_string"),
            "originalFile": null,
            "structuredPatch": [],
            "userModified": false,
            "replaceAll": input.get("replace_all").and_then(Value::as_bool).unwrap_or(false),
        }),
        "Glob" => {
            let filenames = lines();
            json!({
                "filenames": filenames,
                "durationMs": millis(duration),
                "numFiles": filenames.len(),
                "truncated": false,
            })
        }
        "Grep" => {
            let mode = input
                .get("output_mode")
                .and_then(Value::as_str)
                .unwrap_or("files_with_matches");
            match mode {
                "content" => json!({
                    "mode": mode,
                    "numFiles": 0,
                    "filenames": [],
                    "content": text,
                    "numLines": text.lines().count(),
                }),
                _ => {
                    let filenames = lines();
                    json!({
                        "mode": mode,
                        "numFiles": filenames.len(),
                        "filenames": filenames,
                    })
                }
            }
        }
        "WebFetch" => json!({
            "bytes": text.len(),
            "code": 200,
            "codeText": "OK",
            "result": text,
            "durationMs": millis(duration),
            "url": field("url"),
        }),
        "WebSearch" => json!({
            "query": field("query"),
            "results": [text],
            "durationSeconds": duration.as_secs_f64(),
        }),
        "TodoWrite" => json!({
            "oldTodos": [],
            "newTodos": field("todos"),
        }),
        "NotebookEdit" => json!({
            "new_source": field("new_source"),
            "cell_id": field("cell_id"),
            "cell_type": field("cell_type"),
            "edit_mode": input.get("edit_mode").cloned().unwrap_or_else(|| "replace".into()),
            "error": "",
            "notebook_path": field("notebook_path"),
        }),
        "Task" | "Agent" => json!({
            "status": "completed",
            "prompt": field("prompt"),
            "content": [{"type": "text", "text": text}],
            "totalDurationMs": millis(duration),
        }),
        _ => text.into(),
    }
}

/// The output a `PostToolUse` hook gave in place of the tool's: a string, the output object of
/// Bash, or content blocks of an MCP tool. Another shape is ignored, as Claude Code ignores a
/// value that does not match the tool's output.
pub fn replaced_output(value: &Value) -> Option<ToolContent> {
    match value {
        Value::String(text) => Some(ToolContent::Text(text.clone())),
        Value::Object(object) => {
            let stdout = object.get("stdout")?.as_str()?;
            let stderr = object.get("stderr").and_then(Value::as_str).unwrap_or("");
            Some(ToolContent::Text(match stderr.is_empty() {
                true => stdout.to_owned(),
                false => format!("{stdout}\n{stderr}"),
            }))
        }
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| {
                let text = block.get("text")?.as_str()?;
                (block.get("type")?.as_str()? == "text").then(|| ResultBlock::Text {
                    text: text.to_owned(),
                })
            })
            .collect::<Option<Vec<_>>>()
            .map(ToolContent::Blocks),
        _ => None,
    }
}

/// `content` followed by the system reminders of hooks, which the model reads with the result.
pub fn with_reminders(content: ToolContent, reminders: Vec<String>) -> ToolContent {
    if reminders.is_empty() {
        return content;
    }
    match content {
        ToolContent::Text(text) => ToolContent::Text(
            std::iter::once(text)
                .chain(reminders)
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        ToolContent::Blocks(mut blocks) => {
            blocks.extend(reminders.into_iter().map(|text| ResultBlock::Text { text }));
            ToolContent::Blocks(blocks)
        }
    }
}

/// `TaskCreated` or `TaskCompleted`, which the task tools ask before they keep a new task or
/// mark one completed.
pub struct TaskEvents {
    hooks: Hooks,
    event: HookEvent,
}

impl TaskEvents {
    /// What `TaskCreate` asks; `None` when no `TaskCreated` hook listens.
    pub fn creation(hooks: &Hooks) -> Option<Arc<dyn CreationGate>> {
        Self::listening(hooks, HookEvent::TaskCreated).map(|gate| gate as Arc<dyn CreationGate>)
    }

    /// What `TaskUpdate` asks; `None` when no `TaskCompleted` hook listens.
    pub fn completion(hooks: &Hooks) -> Option<Arc<dyn CompletionGate>> {
        Self::listening(hooks, HookEvent::TaskCompleted).map(|gate| gate as Arc<dyn CompletionGate>)
    }

    fn listening(hooks: &Hooks, event: HookEvent) -> Option<Arc<Self>> {
        hooks.listens(event).then(|| {
            Arc::new(Self {
                hooks: hooks.clone(),
                event,
            })
        })
    }

    /// Fires the event on `task`, in the conversation of the call; the feedback of the hooks
    /// that refuse.
    async fn ask(&self, task: TaskSummary) -> Result<(), String> {
        let session = CALLER
            .try_with(|caller| caller.session.clone())
            .unwrap_or_default();
        let mut fire = Fire::new(self.event, &session)
            .scope(&session)
            .field("task_id", task.id.to_string())
            .field("task_subject", task.subject);
        if !task.description.is_empty() {
            fire = fire.field("task_description", task.description);
        }
        match self.hooks.fire(fire).await.block_feedback() {
            Some(feedback) => Err(feedback),
            None => Ok(()),
        }
    }
}

impl CreationGate for TaskEvents {
    fn created(&self, task: TaskSummary) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(self.ask(task))
    }
}

impl CompletionGate for TaskEvents {
    fn completing(&self, task: TaskSummary) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(self.ask(task))
    }
}

/// `TeammateIdle`, fired when a teammate ends its turn. A hook that refuses (exit 2) keeps the
/// teammate working: its feedback is the next message it gets.
pub struct TeammateIdle {
    hooks: Hooks,
}

impl TeammateIdle {
    /// `None` when no `TeammateIdle` hook listens.
    pub fn listening(hooks: &Hooks) -> Option<Arc<dyn tmrw_tools::IdleGate>> {
        (hooks.listens(HookEvent::TeammateIdle) || hooks.listens(HookEvent::TaskCompleted)).then(
            || {
                Arc::new(Self {
                    hooks: hooks.clone(),
                }) as Arc<dyn tmrw_tools::IdleGate>
            },
        )
    }
}

impl tmrw_tools::IdleGate for TeammateIdle {
    fn idle(&self, session: &str, team: &str, teammate: &str) -> BoxFuture<'_, Option<String>> {
        let fire = Fire::new(HookEvent::TeammateIdle, session)
            .scope(session)
            .field("teammate_name", teammate.to_owned())
            .field("team_name", team.to_owned());
        Box::pin(async move { self.hooks.fire(fire).await.block_feedback() })
    }

    fn completed(
        &self,
        session: &str,
        team: &str,
        teammate: &str,
        id: &str,
        subject: &str,
    ) -> BoxFuture<'_, ()> {
        let fire = Fire::new(HookEvent::TaskCompleted, session)
            .scope(session)
            .field("task_id", id.to_owned())
            .field("task_subject", subject.to_owned())
            .field("teammate_name", teammate.to_owned())
            .field("team_name", team.to_owned());
        Box::pin(async move {
            self.hooks.fire(fire).await;
        })
    }
}

/// Why a `PreModelSwitch` hook stopped a switch: what to tell the person, and whether the hook
/// only asked for a confirmation, which the terminal client gives and the others cannot.
#[derive(Debug)]
pub struct SwitchStop {
    pub message: String,
    pub ask: bool,
}

/// `PreModelSwitch`, before `/model` makes `switch` in session `session`: `Err` with what to
/// tell the person when a hook refuses it or asks to confirm it.
pub async fn pre_model_switch(
    hooks: &Hooks,
    session: &str,
    switch: &ModelSwitch,
) -> Result<(), SwitchStop> {
    if !hooks.listens(HookEvent::PreModelSwitch) {
        return Ok(());
    }
    let fire = switch.describe(Fire::new(HookEvent::PreModelSwitch, session));
    let (reason, ask) = match hooks.fire(fire).await.switch_verdict() {
        SwitchVerdict::Proceed => return Ok(()),
        SwitchVerdict::Block(reason) => (reason, false),
        SwitchVerdict::Ask(reason) => (
            reason.unwrap_or_else(|| "confirmation required".to_owned()),
            true,
        ),
    };
    Err(SwitchStop {
        message: format!(
            "Model switch to {} was blocked by a PreModelSwitch hook: {reason}",
            switch.to()
        ),
        ask,
    })
}

/// `InstructionsLoaded` for each instruction file session `session` read as it started, in
/// the background: these hooks decide nothing.
pub fn instructions_loaded(hooks: &Hooks, session: &str, instructions: &Instructions) {
    if !hooks.listens(HookEvent::InstructionsLoaded) {
        return;
    }
    let fires = instructions
        .loaded()
        .map(|file| {
            let reason = match file.parent {
                Some(_) => "include",
                None => "session_start",
            };
            let fire = Fire::new(HookEvent::InstructionsLoaded, session)
                .target(reason)
                .field("file_path", file.path.display().to_string())
                .field("memory_type", file.memory_type)
                .field("load_reason", reason);
            match file.parent {
                Some(parent) => fire.field("parent_file_path", parent.display().to_string()),
                None => fire,
            }
        })
        .collect::<Vec<_>>();
    fire_in_order(hooks, fires);
}

/// Fires `fires` one after the other, in the background.
fn fire_in_order(hooks: &Hooks, fires: Vec<Fire>) {
    if fires.is_empty() {
        return;
    }
    let hooks = hooks.clone();
    tokio::spawn(async move {
        for fire in fires {
            hooks.fire(fire).await;
        }
    });
}

/// What `InstructionsLoaded` hooks hear of a conversation once it started: the files it is
/// given as it reads others, and its instruction files again after a compaction.
#[derive(Clone)]
pub struct InstructionsHeard {
    hooks: Hooks,
    /// The files read as the session started: path, memory type, importing file.
    started: Arc<[(PathBuf, &'static str, Option<PathBuf>)]>,
}

impl InstructionsHeard {
    /// `None` when no hook listens.
    pub fn new(hooks: &Hooks, instructions: &Instructions) -> Option<Self> {
        hooks.listens(HookEvent::InstructionsLoaded).then(|| Self {
            hooks: hooks.clone(),
            started: instructions
                .loaded()
                .map(|file| {
                    (
                        file.path.to_path_buf(),
                        file.memory_type,
                        file.parent.map(Path::to_path_buf),
                    )
                })
                .collect(),
        })
    }

    /// The files conversation `session` was given as it read or wrote others.
    pub fn lazily(&self, session: &str, loads: Vec<LazyLoad>) {
        let fires = loads
            .into_iter()
            .map(|load| {
                let mut fire = Fire::new(HookEvent::InstructionsLoaded, session)
                    .target(load.reason)
                    .field("file_path", load.path.display().to_string())
                    .field("memory_type", load.memory_type)
                    .field("load_reason", load.reason)
                    .field("trigger_file_path", load.trigger.display().to_string());
                if !load.globs.is_empty() {
                    fire = fire.field("globs", load.globs);
                }
                match load.parent {
                    Some(parent) => fire.field("parent_file_path", parent.display().to_string()),
                    None => fire,
                }
            })
            .collect();
        fire_in_order(&self.hooks, fires);
    }

    /// The instruction files of conversation `session`, again after a compaction.
    pub fn compacted(&self, session: &str) {
        let fires = self
            .started
            .iter()
            .map(|(path, memory_type, parent)| {
                let fire = Fire::new(HookEvent::InstructionsLoaded, session)
                    .target("compact")
                    .field("file_path", path.display().to_string())
                    .field("memory_type", *memory_type)
                    .field("load_reason", "compact");
                match parent {
                    Some(parent) => fire.field("parent_file_path", parent.display().to_string()),
                    None => fire,
                }
            })
            .collect();
        fire_in_order(&self.hooks, fires);
    }
}

/// A skill or command the person invokes with `/name`, as `UserPromptExpansion` hooks read it.
pub struct PromptExpansion<'a> {
    pub session: &'a str,
    pub name: &'a str,
    pub args: &'a str,
    /// `projectSettings`, `userSettings`, `plugin`, `bundled` or `mcp`.
    pub source: &'static str,
    /// `slash_command`, or `mcp_prompt` for the prompt of an MCP server.
    pub kind: &'static str,
}

impl PromptExpansion<'_> {
    /// Fires `UserPromptExpansion`: `Err` with what to tell the person when a hook refuses the
    /// expansion, else the context that goes with the expanded prompt, as system reminders.
    pub async fn fire(&self, hooks: &Hooks) -> Result<Vec<String>, String> {
        let prompt = match self.args.is_empty() {
            true => format!("/{}", self.name),
            false => format!("/{} {}", self.name, self.args),
        };
        let fire = Fire::new(HookEvent::UserPromptExpansion, self.session)
            .target(self.name)
            .field("expansion_type", self.kind)
            .field("command_name", self.name)
            .field("command_args", self.args)
            .field("command_source", self.source)
            .field("prompt", prompt.as_str());
        let outcome = hooks.fire(fire).await;
        if outcome.blocked() {
            let reasons = outcome.block_reasons().join("\n");
            return Err(match outcome.suppresses_prompt() {
                true => format!("UserPromptExpansion operation blocked by hook:\n{reasons}"),
                false => format!(
                    "UserPromptExpansion operation blocked by hook:\n{reasons}\nOriginal prompt: {prompt}"
                ),
            });
        }
        if let Some(reason) = outcome.stop() {
            return Err(match reason.is_empty() {
                true => "Operation stopped by hook".to_owned(),
                false => format!("Operation stopped by hook: {reason}"),
            });
        }
        Ok(outcome
            .event_context()
            .iter()
            .map(|text| format!("<system-reminder>\n{text}\n</system-reminder>"))
            .collect())
    }
}

/// `CwdChanged`, once a command of the main conversation `session` moved its shell from
/// `old` to `new`. Its answer changes nothing.
pub async fn cwd_changed(hooks: &Hooks, session: &str, old: &Path, new: &Path) {
    let fire = Fire::new(HookEvent::CwdChanged, session)
        .cwd(new)
        .field("old_cwd", old.display().to_string())
        .field("new_cwd", new.display().to_string());
    hooks.fire(fire).await;
}

/// The `Skill` tool, which gives the conversation that invokes a skill the hooks of its
/// frontmatter, for the rest of that conversation.
pub struct ScopedSkill {
    inner: Skill,
    /// The skills that declare hooks, by name.
    hooked: Vec<(String, Value)>,
    hooks: Hooks,
}

impl ScopedSkill {
    pub fn new(inner: Skill, skills: &Skills, hooks: &Hooks) -> Self {
        Self {
            inner,
            hooked: skills
                .iter()
                .filter_map(|skill| Some((skill.name().to_owned(), skill.hooks()?.clone())))
                .collect(),
            hooks: hooks.clone(),
        }
    }
}

impl Tool for ScopedSkill {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.call_content(input)
                .await
                .map(|content| content.text())
                .map_err(|failure| failure.into_content().text())
        })
    }

    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move {
            let name = input
                .get("skill")
                .and_then(Value::as_str)
                .map(|name| name.trim().trim_start_matches('/').to_owned());
            let content = self.inner.call_content(input).await?;
            let hooked = name.and_then(|name| self.hooked.iter().find(|(known, _)| *known == name));
            if let Some((name, hooks)) = hooked
                && let Ok(scope) = CALLER.try_with(|caller| caller.session.clone())
            {
                let mut set = HookSet::default();
                // Told when the session read the skill.
                let _ = set.add_frontmatter(Origin::Skill(name.as_str().into()), hooks);
                self.hooks.scope(&scope, set);
            }
            Ok(content)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_output_takes_a_string_the_bash_object_or_text_blocks() {
        assert_eq!(
            replaced_output(&json!("x")),
            Some(ToolContent::Text("x".into()))
        );
        assert_eq!(
            replaced_output(&json!({"stdout": "[redacted]", "stderr": "", "interrupted": false})),
            Some(ToolContent::Text("[redacted]".into()))
        );
        assert_eq!(
            replaced_output(&json!([{"type": "text", "text": "a"}])),
            Some(ToolContent::Blocks(vec![ResultBlock::Text {
                text: "a".into()
            }]))
        );
        assert_eq!(replaced_output(&json!({"filePath": "/a"})), None);
        assert_eq!(replaced_output(&json!(3)), None);
    }

    struct Plan;

    /// A judge that never answers: these tests run no model hook.
    struct Nobody;

    impl Judge for Nobody {
        fn judge(
            &self,
            _: tmrw_hooks::Judgement,
        ) -> futures::future::BoxFuture<'static, Result<String, String>> {
            Box::pin(async { Err("nobody".into()) })
        }
    }

    impl ModeSource for Plan {
        fn permission_mode(&self, _conversation: Option<&str>) -> &'static str {
            "plan"
        }
    }

    /// A user file with a `Stop` hook and a project file with a `PreToolUse` hook; a project
    /// skill and a user agent that declare hooks.
    fn load(trust: &FolderTrust) -> (ToolHooks, Vec<String>, Extensions) {
        let dir = tempfile::tempdir().unwrap();
        let (config, work) = (dir.path().join("claude"), dir.path().join("work"));
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(work.join(".claude")).unwrap();
        let hook = |event: &str| json!({"hooks": {event: [{"hooks": [{"command": "true"}]}]}});
        std::fs::write(config.join("settings.json"), hook("Stop").to_string()).unwrap();
        std::fs::write(
            work.join(".claude/settings.json"),
            hook("PreToolUse").to_string(),
        )
        .unwrap();
        let frontmatter = Some(json!({"PreToolUse": [{"hooks": [{"command": "true"}]}]}));
        let mut extensions = Extensions {
            skills: tmrw_tools::Skills::from_defs(vec![tmrw_tools::SkillDef::parse(
                "---\ndescription: Guards\nhooks:\n  PreToolUse:\n    - hooks:\n        - command: \"true\"\n---\nGuard.\n",
                "guard",
                work.join(".claude/skills/guard/SKILL.md"),
                tmrw_tools::Form::Skill,
            )]),
            agents: vec![tmrw_tools::AgentDef {
                name: "checker".into(),
                description: "Checks".into(),
                prompt: String::new(),
                tools: None,
                disallowed_tools: Vec::new(),
                model: None,
                hooks: frontmatter,
                cache_ttl: None,
                file: Some(config.join("agents/checker.md")),
                ..tmrw_tools::AgentDef::default()
            }],
        };
        let mut warnings = Vec::new();
        let held_back = if !trust.trusts_all() {
            extensions.hold_back_project_hooks(&work, &|hooks| trust.sift_hooks(hooks))
        } else {
            Vec::new()
        };
        let sources = HookSources {
            cwd: &work,
            root: &work,
            home: None,
            config_dir: Some(&config),
            tmrw_dir: None,
            stop_continuations: tmrw_hooks::STOP_CONTINUATIONS,
            observer: None,
            held_back: &held_back,
            plugins: &[],
            mcp: None,
            host: None,
            layers: &Default::default(),
            env_file: None,
            network: None,
        };
        let hooks = ToolHooks::load(
            &sources,
            trust,
            None,
            Arc::new(Plan),
            Arc::new(Nobody),
            &extensions,
            &mut warnings,
        );
        (hooks, warnings, extensions)
    }

    #[test]
    fn a_trusted_folder_runs_every_hook_and_an_untrusted_one_holds_back_the_project_ones() {
        let (headless, warnings, extensions) = load(&FolderTrust::default());
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(headless.listens(HookEvent::Stop));
        assert!(headless.listens(HookEvent::PreToolUse));
        assert!(extensions.skills.find("guard").unwrap().hooks().is_some());

        let (terminal, warnings, extensions) = load(&FolderTrust::withheld());
        assert!(terminal.listens(HookEvent::Stop));
        assert!(!terminal.listens(HookEvent::PreToolUse));
        // The project's skill waits too; the user's agent keeps its hooks.
        assert!(extensions.skills.find("guard").unwrap().hooks().is_none());
        assert!(extensions.agents[0].hooks.is_some());
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains(".claude/settings.json")
                && warnings[0].contains(".claude/skills/guard/SKILL.md"),
            "{warnings:?}"
        );
        assert!(warnings[0].contains("trusted"), "{warnings:?}");
    }

    #[tokio::test]
    async fn a_pre_model_switch_hook_that_refuses_or_asks_keeps_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let hooks = |command: &str| {
            let mut set = HookSet::default();
            let settings =
                json!({"hooks": {"PreModelSwitch": [{"hooks": [{"command": command}]}]}});
            assert!(
                set.add_settings(Origin::Settings(Source::User), &settings)
                    .is_empty()
            );
            let env = HookEnv {
                cwd: dir.path().to_path_buf(),
                project_dir: dir.path().to_path_buf(),
                spill_dir: dir.path().join("spill"),
                transcript: None,
                titles: None,
                env_file: None,
                mode: None,
                stop_continuations: tmrw_hooks::STOP_CONTINUATIONS,
                judge: None,
                mcp: None,
                observer: None,
                network: None,
            };
            Hooks::new(set, env, Policy::new(Mode::Default, dir.path(), None))
        };
        let switch =
            ModelSwitch::new("claude-sonnet-5-5", "claude-opus-4-8", "claude-opus-4-8").unwrap();
        let refused = pre_model_switch(&hooks("echo 'Retired.' >&2; exit 2"), "s", &switch)
            .await
            .unwrap_err();
        assert_eq!(
            refused.message,
            "Model switch to claude-opus-4-8 was blocked by a PreModelSwitch hook: \
             [echo 'Retired.' >&2; exit 2]: Retired.\n"
        );
        assert!(!refused.ask);
        let ask = json!({"hookSpecificOutput": {"hookEventName": "PreModelSwitch", "permissionDecision": "ask"}});
        let asked = pre_model_switch(&hooks(&format!("echo '{ask}'")), "s", &switch)
            .await
            .unwrap_err();
        assert_eq!(
            asked.message,
            "Model switch to claude-opus-4-8 was blocked by a PreModelSwitch hook: \
             confirmation required"
        );
        assert!(asked.ask);
        assert!(pre_model_switch(&hooks("true"), "s", &switch).await.is_ok());
    }

    #[test]
    fn reminders_follow_the_result() {
        let content = with_reminders(ToolContent::Text("out".into()), vec!["<r>".into()]);
        assert_eq!(content, ToolContent::Text("out\n<r>".into()));
    }
}

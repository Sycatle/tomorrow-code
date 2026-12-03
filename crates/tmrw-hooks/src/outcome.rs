//! What the hooks of one event decided together.

use serde_json::Value;

use crate::event::HookEvent;
use crate::reply::{Output, Reply, TopDecision};
use crate::spill::Spill;
use crate::update::PermissionUpdate;

/// The longest instructions a `PreCompact` hook gives the summary.
const COMPACT_INSTRUCTIONS: usize = 10_000;

/// What the model reads when a `PermissionDenied` hook answers `retry: true`.
const RETRY: &str = "The PermissionDenied hook indicated you may retry this tool call.";

/// A permission decision of `PreToolUse`, from the most lenient to the strictest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Strictness {
    Allow,
    Ask,
    Defer,
    Deny,
}

/// What `PreToolUse` hooks say about a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolVerdict {
    /// No hook decided: the permission flow applies as it is.
    None,
    /// The prompt is skipped; deny and ask rules still apply.
    Allow,
    /// The person confirms the call, told why.
    Ask(String),
    /// The call does not run; the model reads why.
    Deny(String),
    /// The turn ends so that the call is resumed later (`-p` only).
    Defer,
}

/// What `PreModelSwitch` hooks say about a model switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchVerdict {
    /// The switch goes ahead.
    Proceed,
    /// The person confirms the switch, told why.
    Ask(Option<String>),
    /// The switch does not happen, for this reason.
    Block(String),
}

/// What a `PermissionRequest` hook answered in place of the person.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestVerdict {
    Allow {
        /// Replaces the input of the call.
        updated_input: Option<Value>,
        /// The permission updates to apply.
        updated_permissions: Vec<PermissionUpdate>,
    },
    Deny {
        message: String,
        /// Stops the model as well.
        interrupt: bool,
    },
}

/// A blocking error: exit code 2, a blocking decision, or a failure of a hook that blocks on
/// failure.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Block {
    command: String,
    reason: String,
}

/// The decisions and messages of the hooks that ran for one occurrence of an event, read in the
/// order of the configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    event: HookEvent,
    /// `PreToolUse:Bash`, `SessionStart:startup`, `Stop`: what messages call these hooks.
    name: String,
    blocks: Vec<Block>,
    permission: Option<(Strictness, Option<String>)>,
    updated_input: Option<Value>,
    contexts: Vec<String>,
    successes: Vec<String>,
    /// The `systemMessage` of each hook, in order.
    system_messages: Vec<String>,
    request: Option<RequestVerdict>,
    updated_output: Option<Value>,
    /// `continue: false`, with its `stopReason`.
    stop: Option<String>,
    /// The non-blocking errors, as the person reads them: `PreToolUse:Bash hook error: ...`.
    errors: Vec<String>,
    /// The plain stdout of `PreCompact` hooks: instructions for the summary.
    instructions: Vec<String>,
    /// The `watchPaths` of `SessionStart`, `CwdChanged` and `FileChanged` hooks, together;
    /// `None` when none gave any.
    watch_paths: Option<Vec<String>>,
    /// A `PermissionDenied` hook told the model it may retry the call.
    retry: bool,
    /// `sessionTitle` of `UserPromptSubmit` or `SessionStart`: the last hook's.
    session_title: Option<String>,
    /// `suppressOriginalPrompt`: a block of a prompt does not quote it.
    suppress_prompt: bool,
    /// `initialUserMessage` of `SessionStart`: the last hook's.
    initial_message: Option<String>,
    /// `reloadSkills` of `SessionStart`.
    reload_skills: bool,
    /// The `action` and `content` of `Elicitation` or `ElicitationResult`: what answers the
    /// server in place of the person, or of their answer. A `cancel` of any hook wins.
    elicitation: Option<(String, Option<Value>)>,
    /// `displayContent` of `MessageDisplay`: the last hook's.
    display: Option<String>,
    /// The directory a `WorktreeCreate` hook made: the last line of its stdout, or its
    /// `worktreePath`.
    worktree_path: Option<String>,
    #[cfg(test)]
    ran: usize,
}

impl Outcome {
    /// How many hooks ran.
    #[cfg(test)]
    pub(crate) fn ran(&self) -> usize {
        self.ran
    }

    pub(crate) fn new(event: HookEvent, name: String) -> Self {
        Self {
            event,
            name,
            blocks: Vec::new(),
            permission: None,
            updated_input: None,
            contexts: Vec::new(),
            successes: Vec::new(),
            system_messages: Vec::new(),
            request: None,
            updated_output: None,
            stop: None,
            errors: Vec::new(),
            instructions: Vec::new(),
            watch_paths: None,
            retry: false,
            session_title: None,
            suppress_prompt: false,
            initial_message: None,
            reload_skills: false,
            elicitation: None,
            display: None,
            worktree_path: None,
            #[cfg(test)]
            ran: 0,
        }
    }

    /// Adds the reply of hook `command`.
    pub(crate) fn absorb(&mut self, command: &str, reply: Reply, spill: &Spill) {
        let event = self.event;
        #[cfg(test)]
        {
            self.ran += 1;
        }
        match reply {
            Reply::Success { output, plain } => {
                if event == HookEvent::WorktreeCreate
                    && let Some(path) = plain.lines().rev().map(str::trim).find(|l| !l.is_empty())
                {
                    self.worktree_path = Some(path.to_owned());
                } else if !plain.is_empty() && event.reads_plain_stdout() {
                    self.successes.push(spill.bound(plain));
                } else if !plain.is_empty() && event == HookEvent::PreCompact {
                    // Each is cut at 10,000 characters: the summary has no file to read.
                    let over = plain.chars().count().saturating_sub(COMPACT_INSTRUCTIONS);
                    let mut kept = plain.chars().take(COMPACT_INSTRUCTIONS).collect::<String>();
                    if over > 0 {
                        kept.push_str(&format!(
                            "\n\n(output cut: {over} characters is over the limit)"
                        ));
                    }
                    self.instructions.push(kept);
                }
                if let Some(output) = output {
                    self.apply(event, command, output, spill);
                }
            }
            Reply::Blocking { reason, output } => {
                // A blocking decision of the JSON gives its reason instead of stderr: applying
                // the output records the block.
                let decides = output
                    .as_ref()
                    .is_some_and(|output| blocks_by_itself(event, output));
                if !decides {
                    self.blocks.push(Block {
                        command: command.to_owned(),
                        reason,
                    });
                }
                if let Some(output) = output {
                    self.apply(event, command, output, spill);
                }
                self.decide(Strictness::Deny, None);
            }
            Reply::Failure(message) => {
                if event == HookEvent::PermissionRequest {
                    self.request = Some(RequestVerdict::Deny {
                        message,
                        interrupt: false,
                    });
                } else {
                    self.blocks.push(Block {
                        command: command.to_owned(),
                        reason: message,
                    });
                    self.decide(Strictness::Deny, None);
                }
            }
            Reply::Error(message) => {
                let error = format!("{} hook error: {message}", self.name);
                tracing::warn!("{error}");
                self.errors.push(error);
            }
        }
        // A `PermissionRequest` hook that blocks, by exit code 2 or `decision: "block"`, denies:
        // a guard that fails must not leave the question to the person.
        if event == HookEvent::PermissionRequest
            && !matches!(self.request, Some(RequestVerdict::Deny { .. }))
            && let Some(block) = self.blocks.first()
        {
            self.request = Some(RequestVerdict::Deny {
                message: block.reason.clone(),
                interrupt: false,
            });
        }
    }

    fn apply(&mut self, event: HookEvent, command: &str, output: Output, spill: &Spill) {
        if let Some(message) = &output.system_message {
            tracing::info!("{} hook says: {message}", self.name);
            self.system_messages.push(message.clone());
        }
        if let Some(reason) = &output.stop {
            self.stop.get_or_insert_with(|| reason.clone());
        }
        match output.decision {
            Some(TopDecision::Approve) => self.decide(Strictness::Allow, output.reason.clone()),
            Some(TopDecision::Block) => {
                self.blocks.push(Block {
                    command: command.to_owned(),
                    reason: output
                        .reason
                        .clone()
                        .unwrap_or_else(|| "Blocked by hook".into()),
                });
                self.decide(Strictness::Deny, output.reason.clone());
            }
            None => {}
        }
        if let Some(context) = output.specific_str("additionalContext")
            && !context.is_empty()
        {
            self.contexts.push(spill.bound(context.to_owned()));
        }
        match event {
            HookEvent::PreToolUse | HookEvent::PreSkillShellCommand => {
                self.apply_pre_tool_use(command, &output)
            }
            HookEvent::PreModelSwitch => self.apply_permission_decision(command, &output),
            HookEvent::SessionStart | HookEvent::CwdChanged | HookEvent::FileChanged => {
                if let Some(title) = output.specific_str("sessionTitle")
                    && event == HookEvent::SessionStart
                    && !title.trim().is_empty()
                {
                    self.session_title = Some(title.trim().to_owned());
                }
                if event == HookEvent::SessionStart {
                    if let Some(message) = output.specific_str("initialUserMessage")
                        && !message.trim().is_empty()
                    {
                        self.initial_message = Some(message.to_owned());
                    }
                    self.reload_skills |=
                        output.specific.get("reloadSkills").and_then(Value::as_bool) == Some(true);
                }
                if let Some(paths) = output.specific.get("watchPaths").and_then(Value::as_array) {
                    self.watch_paths
                        .get_or_insert_with(Vec::new)
                        .extend(paths.iter().filter_map(Value::as_str).map(str::to_owned));
                }
            }
            HookEvent::PermissionRequest => self.apply_permission_request(&output),
            HookEvent::UserPromptSubmit | HookEvent::UserPromptExpansion => {
                if let Some(title) = output.specific_str("sessionTitle")
                    && event == HookEvent::UserPromptSubmit
                    && !title.trim().is_empty()
                {
                    self.session_title = Some(title.trim().to_owned());
                }
                self.suppress_prompt |= output
                    .specific
                    .get("suppressOriginalPrompt")
                    .and_then(Value::as_bool)
                    == Some(true);
            }
            HookEvent::Elicitation | HookEvent::ElicitationResult => {
                if let Some(action @ ("accept" | "decline" | "cancel")) =
                    output.specific_str("action")
                {
                    let cancelled = self
                        .elicitation
                        .as_ref()
                        .is_some_and(|(kept, _)| kept == "cancel");
                    if !cancelled {
                        let content = output.specific.get("content").cloned();
                        self.elicitation = Some((action.to_owned(), content));
                    }
                }
            }
            HookEvent::WorktreeCreate => {
                if let Some(path) = output.specific_str("worktreePath")
                    && !path.trim().is_empty()
                {
                    self.worktree_path = Some(path.trim().to_owned());
                }
            }
            HookEvent::MessageDisplay => {
                if let Some(content) = output.specific_str("displayContent") {
                    self.display = Some(content.to_owned());
                }
            }
            HookEvent::PermissionDenied => {
                self.retry |= output.specific.get("retry").and_then(Value::as_bool) == Some(true);
            }
            HookEvent::PostToolUse => {
                let replaced = output
                    .specific
                    .get("updatedToolOutput")
                    .or_else(|| output.specific.get("updatedMCPToolOutput"));
                if let Some(replaced) = replaced {
                    self.updated_output = Some(replaced.clone());
                }
            }
            _ => {}
        }
    }

    fn apply_pre_tool_use(&mut self, command: &str, output: &Output) {
        // A rewrite applies with or without a decision: the policy checks the new input.
        if let Some(input) = output.specific.get("updatedInput") {
            self.updated_input = Some(input.clone());
        }
        self.apply_permission_decision(command, output);
    }

    /// `permissionDecision` and its reason, of `PreToolUse` and `PreModelSwitch`.
    fn apply_permission_decision(&mut self, command: &str, output: &Output) {
        let reason = output
            .specific_str("permissionDecisionReason")
            .map(str::to_owned);
        let strictness = match output.specific_str("permissionDecision") {
            Some("allow") => Strictness::Allow,
            Some("ask") => Strictness::Ask,
            Some("defer") => Strictness::Defer,
            Some("deny") => {
                self.blocks.push(Block {
                    command: command.to_owned(),
                    reason: reason
                        .clone()
                        .or_else(|| output.reason.clone())
                        .unwrap_or_else(|| "Blocked by hook".into()),
                });
                Strictness::Deny
            }
            _ => return,
        };
        self.decide(strictness, reason);
    }

    fn apply_permission_request(&mut self, output: &Output) {
        let Some(decision) = output.specific.get("decision") else {
            return;
        };
        let verdict = match decision.get("behavior").and_then(Value::as_str) {
            Some("allow") => RequestVerdict::Allow {
                updated_input: decision
                    .get("updatedInput")
                    .filter(|v| v.is_object())
                    .cloned(),
                updated_permissions: decision
                    .get("updatedPermissions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(PermissionUpdate::parse)
                    .collect(),
            },
            _ => RequestVerdict::Deny {
                message: decision
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                interrupt: decision.get("interrupt").and_then(Value::as_bool) == Some(true),
            },
        };
        // A deny wins over an allow of another hook.
        if !matches!(self.request, Some(RequestVerdict::Deny { .. })) {
            self.request = Some(verdict);
        }
    }

    fn decide(&mut self, strictness: Strictness, reason: Option<String>) {
        match &self.permission {
            Some((held, _)) if *held >= strictness => {}
            _ => self.permission = Some((strictness, reason)),
        }
    }

    /// What `PreToolUse` hooks decided about the call.
    pub fn tool_verdict(&self) -> ToolVerdict {
        if let Some(block) = self.blocks.first() {
            return ToolVerdict::Deny(format!("{} hook error: {}", self.name, block.reason));
        }
        match &self.permission {
            None => ToolVerdict::None,
            Some((Strictness::Allow, _)) => ToolVerdict::Allow,
            Some((Strictness::Ask, reason)) => {
                ToolVerdict::Ask(reason.clone().unwrap_or_else(|| {
                    format!("Hook {} asked for confirmation for this tool", self.name)
                }))
            }
            Some((Strictness::Defer, _)) => ToolVerdict::Defer,
            Some((Strictness::Deny, reason)) => {
                ToolVerdict::Deny(reason.clone().unwrap_or_else(|| "denied".into()))
            }
        }
    }

    /// What `PreModelSwitch` hooks say about a switch: a block, by exit code 2, `decision:
    /// "block"`, `deny`, a failure or a timeout, wins over `ask`, which wins over `allow`.
    pub fn switch_verdict(&self) -> SwitchVerdict {
        if let Some(block) = self.blocks.first() {
            return SwitchVerdict::Block(block.reason.clone());
        }
        match &self.permission {
            Some((Strictness::Ask, reason)) => SwitchVerdict::Ask(reason.clone()),
            _ => SwitchVerdict::Proceed,
        }
    }

    /// What the hooks of `TaskCreated` or `TaskCompleted` that refuse tell the model, as Claude
    /// Code words it: `<event> hook feedback:` then `[<command>]: <reason>`, once per block.
    /// `None` when none refuses.
    pub fn block_feedback(&self) -> Option<String> {
        let event = self.event.name();
        let feedback = self
            .blocks
            .iter()
            .map(|block| {
                let labelled = format!("[{}]: ", block.command);
                match block.reason.starts_with(&labelled) {
                    true => format!("{event} hook feedback:\n{}", block.reason),
                    false => format!("{event} hook feedback:\n{labelled}{}", block.reason),
                }
            })
            .collect::<Vec<_>>();
        (!feedback.is_empty()).then(|| feedback.join("\n"))
    }

    /// The input a hook gave the call in place of the model's (`updatedInput`), the last one.
    pub fn updated_input(&self) -> Option<&Value> {
        self.updated_input.as_ref()
    }

    /// What `PermissionRequest` hooks answered, if one did.
    pub fn request_verdict(&self) -> Option<&RequestVerdict> {
        self.request.as_ref()
    }

    /// The output a `PostToolUse` hook gave the call in place of the tool's.
    pub fn updated_output(&self) -> Option<&Value> {
        self.updated_output.as_ref()
    }

    /// What the model reads of these hooks, each in its system reminder: their blocking errors
    /// (where the action already happened, or on `Stop`, where they send the model back), then
    /// their context.
    pub fn reminders(&self) -> Vec<String> {
        let blocks = self.blocks.iter().map(|block| {
            format!(
                "{} hook blocking error from command: \"{}\": {}",
                self.name, block.command, block.reason
            )
        });
        blocks
            .chain(self.context())
            .chain(self.retry.then(|| RETRY.to_owned()))
            .map(|text| system_reminder(&text))
            .collect()
    }

    /// The context these hooks give the model, as text the host frames: their plain stdout on
    /// the events where it is context, then their `additionalContext`.
    pub fn context(&self) -> Vec<String> {
        self.context_of(&self.name)
    }

    /// [`Self::context`] under the name of the event alone, without what its matchers compared:
    /// `UserPromptExpansion`, where Claude Code names it so.
    pub fn event_context(&self) -> Vec<String> {
        self.context_of(self.event.name())
    }

    fn context_of(&self, name: &str) -> Vec<String> {
        let successes = self
            .successes
            .iter()
            .map(|text| format!("{name} hook success: {text}"));
        let context = (!self.contexts.is_empty()).then(|| {
            format!(
                "{name} hook additional context: {}",
                self.contexts.join("\n")
            )
        });
        successes.chain(context).collect()
    }

    /// What a `Stop` hook that sends the model back tells it, as Claude Code words it: each
    /// blocking reason as `[<command>]: <reason>`, then the `additionalContext`s. `None` when no
    /// hook sends it back.
    pub fn stop_feedback(&self) -> Option<String> {
        if self.blocks.is_empty() && self.contexts.is_empty() {
            return None;
        }
        let mut feedback = String::from("Stop hook feedback:\n");
        for block in &self.blocks {
            let labelled = format!("[{}]: ", block.command);
            if !block.reason.starts_with(&labelled) {
                feedback.push_str(&labelled);
            }
            feedback.push_str(&block.reason);
            if !block.reason.ends_with('\n') {
                feedback.push('\n');
            }
        }
        for context in &self.contexts {
            feedback.push_str(context);
            feedback.push('\n');
        }
        Some(feedback)
    }

    /// The files these hooks want `FileChanged` to watch (`watchPaths`), which replace those
    /// earlier hooks gave; `None` leaves them.
    pub(crate) fn watch_paths(&self) -> Option<&[String]> {
        self.watch_paths.as_deref()
    }

    /// What `PreCompact` hooks printed: instructions for the summary, one per hook.
    pub fn compaction_instructions(&self) -> &[String] {
        &self.instructions
    }

    /// Whether a hook blocked: exit code 2, `decision: "block"`, or a failure that blocks.
    pub fn blocked(&self) -> bool {
        !self.blocks.is_empty()
    }

    /// `continue: false`: the model stops, with this reason (empty when none was given). The
    /// loop reads it on its own events; the tool events do not stop yet.
    pub fn stop(&self) -> Option<&str> {
        self.stop.as_deref()
    }

    /// The `systemMessage` of each hook, for the person: shown only where the host has a place
    /// for them (`DirectoryAdded`).
    pub fn system_messages(&self) -> &[String] {
        &self.system_messages
    }

    /// What the person is told of this run, as Claude Code shows it: each `systemMessage`, each
    /// non-blocking error, and the `stopReason` of a tool event's `continue: false`.
    pub(crate) fn notices(&self) -> Vec<String> {
        if self.event == HookEvent::DirectoryAdded {
            // `/add-dir` tells them itself.
            return self.errors.clone();
        }
        let tool_event = matches!(
            self.event,
            HookEvent::PreToolUse | HookEvent::PostToolUse | HookEvent::PostToolUseFailure
        );
        let stopped = self
            .stop
            .as_ref()
            .filter(|reason| tool_event && !reason.is_empty())
            .map(|reason| format!("{} hook stopped continuation: {reason}", self.name));
        self.system_messages
            .iter()
            .cloned()
            .chain(self.errors.iter().cloned())
            .chain(stopped)
            .collect()
    }

    /// How many hooks failed: a non-blocking error or a blocking one each.
    pub fn failures(&self) -> usize {
        self.errors.len() + self.blocks.len()
    }

    /// The `action` (`accept`, `decline` or `cancel`) and `content` a hook of `Elicitation` or
    /// `ElicitationResult` gave.
    pub fn elicitation(&self) -> Option<(&str, Option<&Value>)> {
        self.elicitation
            .as_ref()
            .map(|(action, content)| (action.as_str(), content.as_ref()))
    }

    /// What a `MessageDisplay` hook shows in place of the lines (`displayContent`).
    pub fn display_content(&self) -> Option<&str> {
        self.display.as_deref()
    }

    /// The title a hook gave the session (`sessionTitle`).
    pub fn session_title(&self) -> Option<&str> {
        self.session_title.as_deref()
    }

    /// The directory a `WorktreeCreate` hook made.
    pub fn worktree_path(&self) -> Option<&str> {
        self.worktree_path.as_deref()
    }

    /// The first message of the session a `SessionStart` hook gave (`initialUserMessage`).
    pub fn initial_message(&self) -> Option<&str> {
        self.initial_message.as_deref()
    }

    /// Whether a `SessionStart` hook asked that the skills be read again (`reloadSkills`).
    pub fn reloads_skills(&self) -> bool {
        self.reload_skills
    }

    /// Whether a hook asked that a blocked prompt not be quoted (`suppressOriginalPrompt`).
    pub fn suppresses_prompt(&self) -> bool {
        self.suppress_prompt
    }

    /// The reasons of the blocking errors, one per line.
    pub fn block_reasons(&self) -> Vec<&str> {
        self.blocks
            .iter()
            .map(|block| block.reason.as_str())
            .collect()
    }
}

/// Whether a valid JSON output blocks by itself, with its own reason.
fn blocks_by_itself(event: HookEvent, output: &Output) -> bool {
    output.decision == Some(TopDecision::Block)
        || (matches!(
            event,
            HookEvent::PreToolUse | HookEvent::PreSkillShellCommand
        ) && output.specific_str("permissionDecision") == Some("deny"))
}

/// `text` in a system reminder. Tags of system reminders inside it lose their `<`.
fn system_reminder(text: &str) -> String {
    let text = text
        .replace("<system-reminder>", "&lt;system-reminder>")
        .replace("</system-reminder>", "&lt;/system-reminder>");
    format!("<system-reminder>\n{text}\n</system-reminder>")
}

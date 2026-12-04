//! The hook events of the agent loop (ADR 0005): `SessionStart`, `PostModelSwitch`,
//! `UserPromptSubmit`, `PostToolBatch`, `Stop`, `StopFailure`, `SubagentStart` and
//! `SubagentStop`, at the protocol
//! of Claude Code. The tool events are fired around each call by the host's tools.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tmrw_hooks::{Fire, HookEvent, Hooks};
use tmrw_provider::{ContentBlock, Effort, ErrorKind};

/// How a session opened, as `SessionStart` hooks read it in `source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStart {
    /// A new conversation.
    Startup,
    /// `--resume`, `--continue`, `/resume`.
    Resume,
    /// `/clear`.
    Clear,
    /// `/branch`: a copy of the conversation that goes on apart.
    Fork,
    /// The conversation was just compacted.
    Compact,
}

impl SessionStart {
    fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Resume => "resume",
            Self::Clear => "clear",
            Self::Fork => "fork",
            Self::Compact => "compact",
        }
    }
}

/// A change of the session's model, as `PreModelSwitch` and `PostModelSwitch` hooks read it.
/// `/model` makes every switch tmrw has: `source` is `command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSwitch {
    from: String,
    to: String,
    /// The name the person gave: an alias such as `opus`, or a model id.
    requested: String,
    /// What the conversation weighs and whether its cache is still warm, when a call was made.
    call: Option<SwitchCall>,
    picker: bool,
    /// The Router made it, at a frontier: `source` is `auto`.
    routed: bool,
    /// A client of the SDK asked for it (`set_model`): `source` is `sdk`.
    sdk: bool,
}

/// The last call to the model, as `PreModelSwitch` hooks weigh the cost of a switch by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchCall {
    /// Input tokens of the call: what the new model would write to its own cache.
    pub context_tokens: u64,
    /// The cache of the call has not expired yet.
    pub warm: bool,
    /// The call wrote its end for an hour, not five minutes.
    pub long_ttl: bool,
}

impl ModelSwitch {
    /// The switch from `from` to `to` that `requested` asked for; `None` when the model stays.
    pub fn new(from: &str, to: &str, requested: &str) -> Option<Self> {
        (from != to).then(|| Self {
            from: from.to_owned(),
            to: to.to_owned(),
            requested: requested.to_owned(),
            call: None,
            picker: false,
            routed: false,
            sdk: false,
        })
    }

    /// This switch, weighed by the last call to the model.
    #[must_use]
    pub fn with_call(mut self, call: Option<SwitchCall>) -> Self {
        self.call = call;
        self
    }

    /// This switch, made by the Router at a frontier rather than by a person.
    #[must_use]
    pub fn from_router(mut self, routed: bool) -> Self {
        self.routed = routed;
        self
    }

    /// This switch, asked for by a client of the SDK (`set_model`).
    #[must_use]
    pub fn from_sdk(mut self, sdk: bool) -> Self {
        self.sdk = sdk;
        self
    }

    /// This switch, made in the model picker rather than by `/model`.
    #[must_use]
    pub fn from_picker(mut self, picker: bool) -> Self {
        self.picker = picker;
        self
    }

    /// The model the session switches to.
    pub fn to(&self) -> &str {
        &self.to
    }

    /// `fire` with the fields of the switch, its matchers comparing the model it switches to,
    /// without a `[1m]` suffix.
    pub fn describe(&self, fire: Fire) -> Fire {
        let fire = fire
            .target(self.to.trim_end_matches("[1m]"))
            .field("from_model", self.from.as_str())
            .field("to_model", self.to.as_str())
            .field("requested_model", self.requested.as_str())
            .field(
                "source",
                match (self.routed, self.sdk, self.picker) {
                    (true, _, _) => "auto",
                    (false, true, _) => "sdk",
                    (false, false, true) => "picker",
                    (false, false, false) => "command",
                },
            );
        let pricing = tmrw_provider::Pricing::of(&self.to);
        let fire = match pricing {
            Some(p) => fire.field(
                "pricing",
                serde_json::json!({
                    "input_per_mtok": p.input,
                    "output_per_mtok": p.output,
                    "cache_read_per_mtok": p.cache_read,
                    "cache_write_5m_per_mtok": p.cache_write_5m,
                    "cache_write_1h_per_mtok": p.cache_write_1h,
                }),
            ),
            None => fire,
        };
        let Some(call) = self.call else {
            return fire;
        };
        let fire = fire
            .field("context_tokens", call.context_tokens)
            .field("prompt_cache_warm", call.warm)
            .field("cache_ttl", if call.long_ttl { "1h" } else { "5m" });
        match pricing {
            Some(p) => fire.field(
                "estimated_cache_write_usd",
                p.cache_write_usd(call.context_tokens, call.long_ttl),
            ),
            None => fire,
        }
    }
}

/// What the hooks hear of a session as it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Opening {
    /// `SessionStart`.
    Start(SessionStart),
    /// `PostModelSwitch`: the conversation goes on with another model.
    Switched(ModelSwitch),
}

/// Why hooks kept a prompt from the model, as Claude Code tells it in `prompt_submit_outcome`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PromptStop {
    /// A blocking error: exit code 2 or `decision: "block"`.
    BlockedByHook { reason: Option<String> },
    /// `continue: false`.
    StoppedByHook { reason: Option<String> },
}

/// What `Stop` hooks read of the conversation, only when one listens: its last answer, and the
/// whole of it for the model hooks that judge it.
pub(crate) trait Conversation: Sync {
    fn last_text(&self) -> String;
    fn transcript(&self) -> String;
}

/// What hooks know of a subagent: the session it runs in and the name of its agent.
#[derive(Debug, Clone)]
pub(crate) struct HookAgent {
    pub(crate) id: String,
    pub(crate) kind: String,
}

/// What `Stop` hooks say once the model ended its answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StopVerdict {
    /// The turn ends.
    End,
    /// The model goes back to work, told this.
    Continue(String),
    /// Hooks sent the model back too many times in a row: the turn ends, with this warning.
    Capped(String),
}

/// The hooks of a session and where their inputs place it.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionHooks {
    hooks: Hooks,
    /// `session_id`: the main conversation, also in its subagents.
    session: String,
    /// The subagent the session is, if it is one.
    agent: Option<HookAgent>,
    /// Context of hooks that goes to the model with the next prompt.
    pending: Vec<String>,
    /// How many times in a row `Stop` hooks sent the model back to work.
    continuations: u32,
    /// How many times in a row `asyncRewake` hooks woke the session with no prompt.
    wakes: u32,
    /// `prompt_id`: the prompt of the person the session works for; a subagent's is its
    /// parent's.
    prompt: Option<std::sync::Arc<str>>,
    /// The `Notification` of type `idle_prompt` waiting for the person's next prompt.
    idle: Option<tokio::task::AbortHandle>,
}

/// How long the session waits for a prompt before `idle_prompt` hooks hear of it.
const IDLE_PROMPT_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

impl SessionHooks {
    pub(crate) fn new(
        hooks: Hooks,
        session: String,
        agent: Option<HookAgent>,
        prompt: Option<std::sync::Arc<str>>,
    ) -> Self {
        Self {
            hooks,
            session,
            agent,
            pending: Vec::new(),
            continuations: 0,
            wakes: 0,
            prompt,
            idle: None,
        }
    }

    /// `Notification` of type `idle_prompt`, once the person left the finished turn unanswered
    /// for a minute; the next prompt cancels it.
    fn wait_for_prompt(&mut self) {
        if self.agent.is_some() || !self.hooks.listens(HookEvent::Notification) {
            return;
        }
        let fire = self
            .fire(HookEvent::Notification)
            .target("idle_prompt")
            .field("message", "Claude is waiting for your input")
            .field("notification_type", "idle_prompt");
        let hooks = self.hooks.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(IDLE_PROMPT_AFTER).await;
            let _ = hooks.fire(fire).await;
        });
        self.idle = Some(task.abort_handle());
    }

    pub(crate) fn prompt_id(&self) -> Option<&std::sync::Arc<str>> {
        self.prompt.as_ref()
    }

    /// Whether `PostToolBatch` hooks need the calls of a batch.
    pub(crate) fn lists_batches(&self) -> bool {
        self.hooks.listens(HookEvent::PostToolBatch)
    }

    fn fire(&self, event: HookEvent) -> Fire {
        // The hooks of the skills the conversation invoked, or of the agent it is, join.
        let scope = self.agent.as_ref().map_or(&self.session, |agent| &agent.id);
        let mut fire = Fire::new(event, &self.session).scope(scope);
        if let Some(prompt) = &self.prompt {
            fire = fire.field("prompt_id", prompt.to_string());
        }
        match &self.agent {
            Some(agent) => fire
                .field("agent_id", agent.id.clone())
                .field("agent_type", agent.kind.clone()),
            None => fire,
        }
    }

    /// What hook runs told the person since, taken; a subagent takes none, the main
    /// conversation does.
    pub(crate) fn take_notices(&self) -> Vec<String> {
        match self.agent {
            Some(_) => Vec::new(),
            None => self.hooks.take_notices(),
        }
    }

    /// The type of the agent the conversation is, in a subagent.
    pub(crate) fn agent_type(&self) -> Option<&str> {
        self.agent.as_ref().map(|agent| agent.kind.as_str())
    }

    /// What background hooks of the main conversation answered since, taken; a subagent takes
    /// none, its parent's turn does.
    pub(crate) fn take_late(&self) -> Vec<String> {
        match self.agent {
            Some(_) => Vec::new(),
            None => self.hooks.take_late(&self.session),
        }
    }

    /// Resolves once an `asyncRewake` hook of the main conversation woke it; never in a
    /// subagent.
    pub(crate) fn woken(&self) -> impl Future<Output = ()> + Send + 'static {
        // Nothing is copied for a wait that no hook can end.
        let waker = (self.agent.is_none() && self.hooks.rewakes())
            .then(|| (self.hooks.clone(), self.session.clone()));
        async move {
            match waker {
                Some((hooks, session)) => hooks.woken(&session).await,
                None => std::future::pending().await,
            }
        }
    }

    /// The context that goes to the model with the next prompt, taken.
    pub(crate) fn take_pending(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending)
    }

    /// `SessionStart`, for a session that opened the way `source` says: its context goes with
    /// the next prompt. Its exit code 2 is for the person only. What a hook gave as the first
    /// message of a session that starts or resumes (`initialUserMessage`), which goes before
    /// any prompt.
    pub(crate) async fn session_start(
        &mut self,
        source: SessionStart,
        model: &str,
    ) -> Option<String> {
        if !self.hooks.listens(HookEvent::SessionStart) {
            return None;
        }
        let fire = self
            .fire(HookEvent::SessionStart)
            .target(source.as_str())
            .field("source", source.as_str())
            .field("model", model);
        let outcome = self.hooks.fire(fire).await;
        self.pending.extend(outcome.context());
        matches!(
            source,
            SessionStart::Startup | SessionStart::Resume | SessionStart::Fork
        )
        .then(|| outcome.initial_message().map(str::to_owned))
        .flatten()
    }

    /// `PostModelSwitch`, once the conversation goes on with another model: its context goes
    /// with the next prompt. It cannot block, the model has changed.
    pub(crate) async fn post_model_switch(&mut self, switch: &ModelSwitch) {
        if !self.hooks.listens(HookEvent::PostModelSwitch) {
            return;
        }
        let fire = switch.describe(self.fire(HookEvent::PostModelSwitch));
        let outcome = self.hooks.fire(fire).await;
        self.pending.extend(outcome.context());
    }

    /// `SubagentStart`: its context goes with the subagent's prompt.
    pub(crate) async fn subagent_start(&mut self) {
        let Some(agent) = &self.agent else { return };
        if !self.hooks.listens(HookEvent::SubagentStart) {
            return;
        }
        let fire = self
            .fire(HookEvent::SubagentStart)
            .target(agent.kind.clone());
        let outcome = self.hooks.fire(fire).await;
        self.pending.extend(outcome.context());
    }

    /// A prompt of the person: it gets its id, the count of `Stop` continuations starts again,
    /// and `UserPromptSubmit` hooks read it. `Err` keeps the prompt from the model, which is
    /// then neither recorded nor sent, with what to tell the person; otherwise the hooks'
    /// context goes with it.
    pub(crate) async fn user_prompt_submit(
        &mut self,
        prompt: &str,
    ) -> Result<(), (String, PromptStop)> {
        self.prompt = Some(crate::uuid());
        if let Some(idle) = self.idle.take() {
            idle.abort();
        }
        self.continuations = 0;
        self.wakes = 0;
        if !self.hooks.listens(HookEvent::UserPromptSubmit) {
            return Ok(());
        }
        let fire = self
            .fire(HookEvent::UserPromptSubmit)
            .field("prompt", prompt);
        let outcome = self.hooks.fire(fire).await;
        if outcome.blocked() {
            let reasons = outcome.block_reasons().join("\n");
            let message = match outcome.suppresses_prompt() {
                true => format!("UserPromptSubmit operation blocked by hook:\n{reasons}"),
                false => format!(
                    "UserPromptSubmit operation blocked by hook:\n{reasons}\n\nOriginal prompt: {prompt}"
                ),
            };
            return Err((
                message,
                PromptStop::BlockedByHook {
                    reason: Some(reasons),
                },
            ));
        }
        if let Some(reason) = outcome.stop() {
            let reason = (!reason.is_empty()).then(|| reason.to_owned());
            let message = match &reason {
                Some(reason) => format!("Operation stopped by hook: {reason}"),
                None => "Operation stopped by hook".to_owned(),
            };
            return Err((message, PromptStop::StoppedByHook { reason }));
        }
        self.pending.extend(outcome.context());
        Ok(())
    }

    /// `PostToolBatch`, once the calls of a message have their results: the reminders that join
    /// the results, and whether the loop stops before the next model call.
    pub(crate) async fn post_tool_batch(
        &self,
        calls: &[(std::sync::Arc<str>, String, Value)],
        results: &[ContentBlock],
    ) -> (Vec<String>, bool) {
        let tool_calls = calls
            .iter()
            .map(|(id, name, input)| {
                let response = results.iter().find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } if tool_use_id.as_str() == &**id => Some(content.text()),
                    _ => None,
                });
                json!({
                    "tool_name": name,
                    "tool_input": input,
                    "tool_use_id": &**id,
                    "tool_response": response,
                })
            })
            .collect::<Vec<_>>();
        let fire = self
            .fire(HookEvent::PostToolBatch)
            .field("tool_calls", tool_calls);
        let outcome = self.hooks.fire(fire).await;
        let stops = outcome.blocked() || outcome.stop().is_some();
        let mut reminders = outcome.reminders();
        if let Some(reason) = outcome.stop().filter(|reason| !reason.is_empty()) {
            reminders.push(reminder(&format!(
                "PostToolBatch hook stopped continuation: {reason}"
            )));
        }
        (reminders, stops)
    }

    /// `Stop`, or `SubagentStop` in a subagent, once the model ended its answer. A hook that
    /// blocks the stop or gives feedback sends the model back to work, until it did so the
    /// limit of times in a row; `after_tools` says the model called tools since the last time,
    /// which starts the count again. `continue: false` ends the turn.
    pub(crate) async fn stop(
        &mut self,
        conversation: &dyn Conversation,
        effort: Option<Effort>,
        after_tools: bool,
    ) -> StopVerdict {
        if after_tools {
            self.continuations = 0;
        }
        let event = match self.agent {
            Some(_) => HookEvent::SubagentStop,
            None => HookEvent::Stop,
        };
        if !self.hooks.listens(event) {
            self.wait_for_prompt();
            return StopVerdict::End;
        }
        let mut fire = self
            .fire(event)
            .field("stop_hook_active", self.continuations > 0)
            .field("last_assistant_message", conversation.last_text());
        if self.hooks.wants_transcript(event) {
            fire = fire.transcript(conversation.transcript());
        }
        if let Some(effort) = effort {
            fire = fire.field("effort", json!({ "level": effort.as_str() }));
        }
        fire = match &self.agent {
            Some(agent) => fire.target(agent.kind.clone()),
            None => fire
                .field("background_tasks", self.hooks.background_tasks())
                .field("session_crons", self.hooks.session_crons()),
        };
        let outcome = self.hooks.fire(fire).await;
        let feedback = match (outcome.stop(), outcome.stop_feedback()) {
            (None, Some(feedback)) => feedback,
            _ => {
                self.continuations = 0;
                self.wait_for_prompt();
                return StopVerdict::End;
            }
        };
        let cap = self.hooks.stop_continuations();
        if self.continuations >= cap {
            self.continuations = 0;
            return StopVerdict::Capped(format!(
                "A hook blocked the turn from ending {cap} consecutive times\u{2014}overriding and \
                 ending turn. For Stop/SubagentStop hooks, check stop_hook_active in the input \
                 and return success while it's true. Set CLAUDE_CODE_STOP_HOOK_BLOCK_CAP to raise \
                 this limit."
            ));
        }
        self.continuations += 1;
        StopVerdict::Continue(feedback)
    }

    /// Whether `PreCompact` hooks listen: the session then compacts by itself, never the
    /// provider, so that they run.
    pub(crate) fn hears_compaction(&self) -> bool {
        self.hooks.listens(HookEvent::PreCompact)
    }

    /// Whether `PostCompact` hooks listen, which read the summary.
    pub(crate) fn hears_post_compact(&self) -> bool {
        self.hooks.listens(HookEvent::PostCompact)
    }

    /// An `asyncRewake` hook woke the session: its turn is a continuation, as one a `Stop` hook
    /// starts, so that `stop_hook_active` lets a `Stop` hook let it end. `Err` when hooks already
    /// woke it as many times in a row as `Stop` hooks may send it back, with the warning.
    pub(crate) fn woke(&mut self) -> Result<(), String> {
        let cap = self.hooks.stop_continuations();
        if self.wakes >= cap {
            // What woke it goes with the next prompt, and stops waking it.
            let late = self.hooks.take_late(&self.session);
            self.pending.extend(late);
            return Err(format!(
                "asyncRewake hooks woke the session {cap} times in a row with no prompt in \
                 between: this wake is ignored until the next prompt."
            ));
        }
        self.wakes += 1;
        self.continuations = self.continuations.max(1);
        Ok(())
    }

    /// `PreCompact`, before the conversation is summarized: `Err` is why a hook blocks the
    /// compaction; otherwise the instructions of the summary, with what the hooks printed.
    pub(crate) async fn pre_compact(
        &self,
        trigger: &str,
        instructions: Option<String>,
    ) -> Result<Option<String>, String> {
        if !self.hooks.listens(HookEvent::PreCompact) {
            return Ok(instructions);
        }
        let fire = self
            .fire(HookEvent::PreCompact)
            .target(trigger)
            .field("trigger", trigger)
            .field(
                "custom_instructions",
                instructions.clone().unwrap_or_default(),
            );
        let outcome = self.hooks.fire(fire).await;
        if outcome.blocked() {
            return Err(format!(
                "PreCompact hook blocked the compaction: {}",
                outcome.block_reasons().join("\n")
            ));
        }
        let added = outcome.compaction_instructions();
        if added.is_empty() {
            return Ok(instructions);
        }
        Ok(Some(
            instructions
                .into_iter()
                .chain(added.iter().cloned())
                .collect::<Vec<_>>()
                .join("\n\n"),
        ))
    }

    /// `PostCompact`, once the conversation was summarized into `summary` (empty when the
    /// provider wrote it as items nobody can read). Its answer changes nothing.
    pub(crate) async fn post_compact(&self, trigger: &str, summary: impl FnOnce() -> String) {
        if !self.hooks.listens(HookEvent::PostCompact) {
            return;
        }
        let summary = summary();
        let fire = self
            .fire(HookEvent::PostCompact)
            .target(trigger)
            .field("trigger", trigger)
            .field("compact_summary", summary.as_str());
        self.hooks.fire(fire).await;
    }

    /// `StopFailure`, when the turn ends on an error of the API. Its answer changes nothing.
    pub(crate) async fn stop_failure(
        &self,
        kind: ErrorKind,
        message: &str,
        last: impl FnOnce() -> String,
    ) {
        if self.agent.is_some() || !self.hooks.listens(HookEvent::StopFailure) {
            return;
        }
        let last = last();
        let error = match kind {
            ErrorKind::RateLimited | ErrorKind::QuotaExhausted => "rate_limit",
            ErrorKind::Auth | ErrorKind::UnauthorizedClient => "authentication_failed",
            ErrorKind::InvalidRequest => "invalid_request",
            ErrorKind::Overloaded | ErrorKind::Server => "server_error",
            ErrorKind::Network => "unknown",
        };
        let fire = self
            .fire(HookEvent::StopFailure)
            .target(error)
            .field("error", error)
            .field("error_details", message)
            .field(
                "last_assistant_message",
                match last.is_empty() {
                    true => format!("API Error: {message}"),
                    false => last,
                },
            );
        self.hooks.fire(fire).await;
    }
}

/// `text` in a system reminder, as a block of a user message: what hooks tell the model where
/// it reads no system message.
pub(crate) fn reminder_block(text: &str) -> ContentBlock {
    ContentBlock::text(reminder(text))
}

fn reminder(text: &str) -> String {
    format!("<system-reminder>\n{text}\n</system-reminder>")
}

/// Strings that are already system reminders, as text blocks.
pub(crate) fn text_blocks(texts: Vec<String>) -> Vec<ContentBlock> {
    texts.into_iter().map(ContentBlock::text).collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use tmrw_hooks::{HookEnv, HookSet, Origin};
    use tmrw_policy::{Mode, Policy, Source};

    use super::*;

    /// A conversation whose last answer is the text.
    struct Said(&'static str);

    impl Conversation for Said {
        fn last_text(&self) -> String {
            self.0.into()
        }

        fn transcript(&self) -> String {
            format!("Assistant: {}", self.0)
        }
    }

    fn hooks(dir: &Path, event: &str, matcher: &str, command: &str) -> Hooks {
        let mut set = HookSet::default();
        let settings =
            json!({"hooks": {event: [{"matcher": matcher, "hooks": [{"command": command}]}]}});
        assert!(
            set.add_settings(Origin::Settings(Source::Project), &settings)
                .is_empty()
        );
        let env = HookEnv {
            cwd: dir.to_path_buf(),
            project_dir: dir.to_path_buf(),
            spill_dir: dir.join("spill"),
            transcript: None,
            titles: None,
            env_file: None,
            mode: None,
            stop_continuations: 3,
            judge: None,
            mcp: None,
            observer: None,
            network: None,
        };
        Hooks::new(set, env, Policy::new(Mode::Default, dir, None))
    }

    #[tokio::test]
    async fn stop_hooks_send_the_model_back_up_to_the_limit_then_warn() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = SessionHooks::new(
            hooks(dir.path(), "Stop", "", "echo again >&2; exit 2"),
            "s".into(),
            None,
            None,
        );
        for _ in 0..3 {
            assert_eq!(
                session.stop(&Said("done"), None, false).await,
                StopVerdict::Continue(
                    "Stop hook feedback:\n[echo again >&2; exit 2]: again\n".into()
                )
            );
        }
        let StopVerdict::Capped(warning) = session.stop(&Said("done"), None, false).await else {
            panic!("the fourth is over the limit");
        };
        assert!(warning.starts_with("A hook blocked the turn from ending 3 consecutive times"));
        // Tools called since: the count starts again.
        assert!(matches!(
            session.stop(&Said("done"), None, true).await,
            StopVerdict::Continue(_)
        ));
    }

    #[tokio::test]
    async fn a_woken_turn_is_a_continuation_and_wakes_in_a_row_have_a_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = SessionHooks::new(
            hooks(dir.path(), "Stop", "", "cat > /dev/null"),
            "s".into(),
            None,
            None,
        );
        for _ in 0..3 {
            assert_eq!(session.woke(), Ok(()));
            assert_eq!(
                session.continuations, 1,
                "stop_hook_active is true in a woken turn"
            );
        }
        let warning = session.woke().unwrap_err();
        assert!(warning.contains("3 times in a row"), "{warning}");
        // A prompt of the person starts the count again.
        assert!(session.user_prompt_submit("go").await.is_ok());
        assert_eq!(session.woke(), Ok(()));
    }

    #[tokio::test]
    async fn post_model_switch_matches_the_new_model_and_its_stdout_goes_with_the_next_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.json");
        let command = format!("cat > {}; echo 'Delegate to subagents.'", input.display());
        let mut session = SessionHooks::new(
            hooks(dir.path(), "PostModelSwitch", ".*opus.*", &command),
            "main".into(),
            None,
            None,
        );
        let switch = |to: &str| ModelSwitch::new("claude-sonnet-5-5", to, "opus").unwrap();
        session.post_model_switch(&switch("claude-haiku-5-5")).await;
        assert!(
            session.take_pending().is_empty(),
            "the matcher leaves Haiku out"
        );

        session
            .post_model_switch(&switch("claude-opus-5-5[1m]"))
            .await;
        assert_eq!(
            session.take_pending(),
            ["PostModelSwitch:claude-opus-5-5 hook success: Delegate to subagents."]
        );
        let input: Value = serde_json::from_str(&std::fs::read_to_string(&input).unwrap()).unwrap();
        assert_eq!(input["hook_event_name"], "PostModelSwitch");
        assert_eq!(input["from_model"], "claude-sonnet-5-5");
        assert_eq!(input["to_model"], "claude-opus-5-5[1m]");
        assert_eq!(input["requested_model"], "opus");
        assert_eq!(input["source"], "command");
    }

    #[tokio::test]
    async fn a_subagent_fires_subagent_stop_matched_on_its_agent_type() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.json");
        let command = format!("cat > {}", input.display());
        let agent = HookAgent {
            id: "child".into(),
            kind: "Explore".into(),
        };
        let mut session = SessionHooks::new(
            hooks(dir.path(), "SubagentStop", "Explore", &command),
            "main".into(),
            Some(agent),
            None,
        );
        assert_eq!(
            session.stop(&Said("found it"), None, false).await,
            StopVerdict::End
        );
        let input: Value = serde_json::from_str(&std::fs::read_to_string(&input).unwrap()).unwrap();
        assert_eq!(input["hook_event_name"], "SubagentStop");
        assert_eq!(input["session_id"], "main");
        assert_eq!(input["agent_id"], "child");
        assert_eq!(input["agent_type"], "Explore");
        assert_eq!(input["last_assistant_message"], "found it");
    }

    #[tokio::test]
    async fn subagent_start_context_opens_the_subagent_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let output = json!({"hookSpecificOutput": {"hookEventName": "SubagentStart", "additionalContext": "Read-only."}});
        let agent = HookAgent {
            id: "child".into(),
            kind: "Plan".into(),
        };
        let mut session = SessionHooks::new(
            hooks(
                dir.path(),
                "SubagentStart",
                "Plan",
                &format!("echo '{output}'"),
            ),
            "main".into(),
            Some(agent),
            None,
        );
        session.subagent_start().await;
        assert_eq!(
            session.take_pending(),
            ["SubagentStart:Plan hook additional context: Read-only."]
        );
    }
}

//! Keeps a session inside the context window of its model, at the least cost (ADR 0007, 0018).
//! Before each model call the session looks at its conversation, now and then: the cost model
//! weighs continuing, masking the old tool outputs and compacting against the cache the rewrite
//! breaks, and the session does what pays. A conversation that would not fit the window is
//! compacted whatever it costs. `Command::Compact` compacts on demand. Each rewrite is a
//! [`ContextEdit`] the session applies to its history and the journal records, with the decision
//! that led to it, so that a resume replays the one and the cache turn that follows can name the
//! other.
//!
//! A model whose [`RewritePolicy`] forbids it is never masked, and its compactions keep no turn:
//! only the summary, the facts and the project context carry on.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use futures::StreamExt;
use tmrw_context::{
    Action, Autocompact, BYTES_PER_TOKEN, ContextMeter, ContextPolicy, ContextWindow, CostInputs,
    CostModel, Decision, Reason, RelayInputs, RewritePolicy, Summary, TailInputs, Waiting,
    shorter_summary_request, summary_request,
};
use tmrw_provider::{
    Capabilities, Compaction, ContentBlock, ErrorKind, Feature, KEPT_TOOL_USES, Message,
    ProviderError, Request, Role, ServerClearing, StopReason, StreamEvent, ThinkingKeep, ToolSpec,
    ToolUseClearing, Transcript, Usage,
};

use crate::agent::{Closed, MAX_TOKENS, Session};
use crate::history::{Abandoned, History, MaskPlan};
use crate::hooked::SessionStart;
use crate::outputs::OutputRoom;
use crate::router::RouterMode;
use crate::{CompactTrigger, ContextChange, ContextEdit, Event};

/// Message of the error of a compaction asked of a conversation with nothing to summarize.
pub const NOT_ENOUGH_MESSAGES: &str = "Not enough messages to compact";

/// A summary of the conversation that leaves it as it is, for a chapter to open from.
pub(crate) enum Summarized {
    /// Written by the model.
    Text(Summary),
    /// The items the provider wrote, which nobody can read.
    Opaque(Vec<ContentBlock>),
}

impl Summarized {
    /// Whether nobody can read it.
    pub(crate) fn is_opaque(&self) -> bool {
        matches!(self, Self::Opaque(_))
    }
}

/// What the compaction on the provider's side came to.
enum Served {
    /// The provider kept the conversation in these items.
    Kept {
        blocks: Vec<ContentBlock>,
        usage: Usage,
    },
    /// The provider cannot, or would not: the session summarizes by itself.
    Declined,
    /// The call failed for a reason a summary would not mend: the `Error` to give.
    Failed(Box<Event>),
}

/// The turns a session is expected to go on for when nothing says otherwise.
const DEFAULT_HORIZON: u64 = 8;
/// What the model writes to summarize, at most, in tokens, and the share of the prefix it takes
/// at most.
const SUMMARY_TOKENS: u64 = 8_000;
/// The least tokens the facts and the project context are supposed to take after a compaction.
const CARRIED_FLOOR_TOKENS: u64 = 500;
/// The decisions `/context` shows.
const RECENT_DECISIONS: usize = 3;
/// The most images a conversation keeps before the old ones are masked: past 20 image and
/// document blocks in a request, the Anthropic API applies a stricter size limit to every image
/// (3 000 px a side to be safe on all platforms), and Read does not scale them down.
const MAX_IMAGES: u64 = 20;
/// The tools whose results the provider never clears: what they say is state the session keeps
/// using, not output it has read.
/// `TaskGet` and `TaskList` are views of the list that the next update makes stale: they may go.
const KEPT_TOOLS: [&str; 4] = ["TodoWrite", "TaskCreate", "TaskUpdate", "AskUserQuestion"];

/// What the lifetime of the end of the conversation depends on besides its sizes.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Moment {
    /// A subagent or a command of the session runs in the background, which the session waits on.
    pub(crate) background: bool,
    /// The short entries of the cache have expired since the last call.
    pub(crate) cold: bool,
}

/// The end of the conversation as a request cached it: the bytes of the conversation it was
/// sent over, and whether the entry lives long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CachedTail {
    pub(crate) bytes: u64,
    pub(crate) long: bool,
}

/// What a session knows of the size of its conversation against the window of its model, and how
/// it weighs rewriting it.
pub(crate) struct ContextBudget {
    model: String,
    size: u64,
    policy: ContextPolicy,
    window: ContextWindow,
    cost: CostModel,
    rewrite: RewritePolicy,
    meter: ContextMeter,
    /// The bytes of the system prompt and of the tools, which no call has counted yet: measured
    /// when first needed, since the sessions that observe a call never need it.
    fixed_bytes: Option<u64>,
    /// The bytes of the conversation when it was last looked at: the next look waits for it to
    /// grow by a batch, so that a conversation is not walked at each call.
    looked_at: u64,
    /// The cache went cold and the look it called for was made: the next one waits for a call to
    /// warm it.
    cold_seen: bool,
    /// The last task list closed every task: the end of a task, a moment to compact at.
    boundary: bool,
    /// The bytes of the conversation when a compaction was last tried, done or failed: a window
    /// too small for its own summary, or a model that cannot write one, costs one attempt, not
    /// one at each call.
    compacted_at: Option<u64>,
    /// The provider compacts the conversation on its own side, at the ceiling of the window: the
    /// session only steps in later, as the net under it.
    server_compaction: bool,
    /// The provider compacts at a threshold it is given with each request (Anthropic).
    threshold_compaction: bool,
    /// The provider clears old tool results on its own side when asked to.
    server_clearing: bool,
    /// What the session asked the provider to clear, once the cost model decided on it: sent as
    /// it is with each request from then on, so that the API clears the same results each time
    /// and the prefix it caches stays stable.
    clearing: Option<ServerClearing>,
    /// The bytes of the conversation when the last call counted it.
    observed_bytes: u64,
    /// The end of the conversation as the last request cached it.
    tail: Option<CachedTail>,
    /// The bytes of the conversation the last long-lived entry of its end holds.
    long_bytes: u64,
    /// The bytes of the frozen context the conversation opens with, if any.
    frozen_bytes: u64,
    /// The person asked for the whole conversation back (`/full`): the next look may clean it,
    /// as a cold cache allows, but not compact it, short of the ceiling.
    whole: bool,
    /// The least `max_tokens` the provider accepts, for a call that only reads the cache.
    min_output: u32,
    /// The last decisions, for `/context`.
    recent: VecDeque<Decision>,
}

impl ContextBudget {
    /// The budget of a session on `model`, whose provider declares a window of `max_context`
    /// tokens, under the settings of `policy`.
    pub(crate) fn new(model: &str, max_context: u64, policy: ContextPolicy) -> Self {
        let window = policy.window(model, max_context, u64::from(MAX_TOKENS));
        Self {
            model: model.to_owned(),
            size: max_context,
            cost: policy.cost_model(model),
            policy,
            window,
            rewrite: RewritePolicy::of(model),
            meter: ContextMeter::default(),
            fixed_bytes: None,
            looked_at: 0,
            cold_seen: false,
            boundary: false,
            compacted_at: None,
            server_compaction: false,
            threshold_compaction: false,
            server_clearing: false,
            clearing: None,
            observed_bytes: 0,
            tail: None,
            long_bytes: 0,
            frozen_bytes: 0,
            whole: false,
            min_output: 1,
            recent: VecDeque::new(),
        }
    }

    /// With what the provider does on its own side: compacting, and clearing old tool results.
    #[must_use]
    pub(crate) fn with_provider(mut self, capabilities: &Capabilities) -> Self {
        self.server_compaction = capabilities.server_compaction;
        self.threshold_compaction = capabilities.threshold_compaction;
        self.server_clearing = capabilities.server_clearing;
        self.min_output = capabilities.min_output_tokens.max(1);
        self
    }

    /// Whether the provider compacts on its own side at the ceiling of the window, whichever
    /// way it is asked to.
    fn compacts_at_ceiling(&self) -> bool {
        self.server_compaction || self.threshold_compaction
    }

    /// Whether the provider compacts on its own side with a call of its own: what a compaction
    /// of the session asks it first.
    pub(crate) fn server_compaction(&self) -> bool {
        self.server_compaction
    }

    /// The provider turned its compaction down: the session summarizes by itself from now on.
    pub(crate) fn server_compaction_declined(&mut self) {
        self.server_compaction = false;
        self.threshold_compaction = false;
    }

    /// The provider turned its clearing down: the session does not ask for it again.
    pub(crate) fn clearing_declined(&mut self) {
        self.server_clearing = false;
        self.clearing = None;
    }

    /// `compact_prompt`: the request of the summary, in place of the default one.
    pub(crate) fn compact_prompt(&self) -> Option<&str> {
        self.policy.compact_prompt.as_deref()
    }

    /// What a request asks of the provider's compaction: the hard ceiling of the window.
    pub(crate) fn compaction(&self) -> Compaction {
        match self.compacts_at_ceiling() {
            true => Compaction::Threshold(self.window.hard_at()),
            false => Compaction::Off,
        }
    }

    /// What a request asks the provider to clear: nothing until the cost model decided on it.
    pub(crate) fn clearing(&self) -> ServerClearing {
        self.clearing.clone().unwrap_or_default()
    }

    /// Whether old tool results may be cleared by the provider instead of by the session: the
    /// models that keep their reasoning are not masked by the session, and the provider clears
    /// without touching it.
    pub(crate) fn clears_on_server(&self) -> bool {
        self.server_clearing && !self.rewrite.allows_masking()
    }

    /// Asks the provider to clear the old tool results from now on, as `decision` weighed it:
    /// from the context it has now, freeing at least what pays for the cache it breaks. Does
    /// nothing once asked.
    pub(crate) fn arm_clearing(&mut self, decision: &Decision) {
        if self.clearing.is_some() {
            return;
        }
        let inputs = &decision.inputs;
        self.clearing = Some(ServerClearing {
            tool_uses: Some(ToolUseClearing {
                trigger_tokens: inputs.prompt,
                clear_at_least: self.cost.least_freed(inputs.tail, inputs.turns),
                keep: KEPT_TOOL_USES,
                exclude_tools: KEPT_TOOLS.iter().map(|name| (*name).to_owned()).collect(),
            }),
            thinking: Some(ThinkingKeep::All),
        });
    }

    /// Whether the provider is already asked to clear.
    pub(crate) fn clearing_armed(&self) -> bool {
        self.clearing.is_some()
    }

    /// Whether the end of the conversation goes in the long-lived cache entry, for a request over
    /// `history_bytes` bytes at `moment`: the entry holds the conversation, the call writes what
    /// it gained since the last one, and going long writes again the short entries since the
    /// last long one, unless they expired (ADR 0018). A lifetime the settings set wins, where the
    /// cache has a long one.
    pub(crate) fn long_turn(&self, history_bytes: u64, moment: Moment) -> bool {
        if let Some(ttl) = self.policy.cache_ttl.session() {
            return ttl.long() && self.cost.prices().write_long().is_some();
        }
        let unread = match self.tail {
            Some(CachedTail { bytes, long: false }) if !moment.cold => {
                bytes.saturating_sub(self.long_bytes)
            }
            _ => 0,
        };
        let horizon = self.policy.horizon_turns.unwrap_or(DEFAULT_HORIZON);
        self.cost.long_ttl(&TailInputs {
            prompt: self.meter.tokens_of(history_bytes),
            frozen: self.meter.tokens_of(self.frozen_bytes),
            written: self.meter.tokens_of(
                history_bytes.saturating_sub(self.observed_bytes.max(self.frozen_bytes)),
            ),
            unread: self.meter.tokens_of(unread),
            waits: self.cost.expected_waits(moment.background, horizon),
        })
    }

    /// The first `bytes` bytes of the conversation are its frozen context, which a long-lived
    /// entry holds whatever its end does: none until a request ends on a long entry.
    #[must_use]
    pub(crate) fn with_frozen(mut self, bytes: u64) -> Self {
        self.frozen(bytes);
        self
    }

    /// The conversation opened with a frozen context of `bytes` bytes.
    pub(crate) fn frozen(&mut self, bytes: u64) {
        self.frozen_bytes = bytes;
        self.long_bytes = self.long_bytes.max(bytes);
    }

    /// The conversation was rewritten and keeps a frozen context of `frozen_bytes` bytes: no
    /// entry of the cache holds the rest any more.
    fn forget_tail(&mut self, frozen_bytes: u64) {
        self.tail = None;
        self.frozen_bytes = frozen_bytes;
        self.long_bytes = frozen_bytes;
    }

    /// Where the session compacts by itself whatever it costs: at the hard ceiling, or half way
    /// from it to the window when the provider compacts at the ceiling and has not.
    fn ceiling(&self) -> u64 {
        let at = self.window.hard_at();
        match self.compacts_at_ceiling() {
            true => at + self.window.size().saturating_sub(at) / 2,
            false => at,
        }
    }

    /// A call of the conversation was answered: `usage` is what it consumed, the conversation
    /// is `history_bytes` bytes now that its answer is in, and `sent` is the end its request
    /// cached. A provider that reports no input tokens has not counted anything: the estimate
    /// from the bytes stays. Either way the call warmed the cache.
    pub(crate) fn observe(&mut self, usage: &Usage, history_bytes: u64, sent: CachedTail) {
        self.cold_seen = false;
        self.tail = Some(sent);
        if sent.long {
            self.long_bytes = sent.bytes;
        }
        if usage.context_tokens() == 0 {
            return;
        }
        self.observed_bytes = history_bytes;
        self.meter
            .observe(usage.context_tokens() + usage.output_tokens, history_bytes);
    }

    /// The window of the model, in tokens.
    pub(crate) fn window_tokens(&self) -> u64 {
        self.window.size()
    }

    pub(crate) fn window(&self) -> &ContextWindow {
        &self.window
    }

    pub(crate) fn autocompact(&self) -> Autocompact {
        self.policy.autocompact
    }

    /// `/autocompact`: the cost model acts, does not, or acts with the quality zone at `Quality`.
    pub(crate) fn set_autocompact(&mut self, setting: Autocompact) {
        self.policy.autocompact = setting;
        self.window = self
            .policy
            .window(&self.model, self.size, u64::from(MAX_TOKENS));
        self.cost = self.policy.cost_model(&self.model);
    }

    /// How long the cache of the model keeps a conversation; `None` when it has no such cache.
    pub(crate) fn ttl(&self) -> Option<Duration> {
        self.cost.prices().ttl()
    }

    /// Whether an expired cache is the moment to clean the old outputs.
    pub(crate) fn cold_cleanup(&self) -> bool {
        self.policy.cold_cleanup
    }

    /// The bytes `tokens` tokens make, at the ratio this session measured.
    pub(crate) fn bytes_of(&self, tokens: u64) -> u64 {
        self.meter.bytes_of(tokens)
    }

    /// Whether the model may be masked at all.
    pub(crate) fn may_mask(&self) -> bool {
        self.rewrite.allows_masking()
    }

    fn tokens(&mut self, history_bytes: u64, system: &str, specs: &[ToolSpec]) -> u64 {
        // Far below where the session acts, the system prompt and the tools do not decide
        // anything: they are not measured, and the first call counts the whole request.
        let far = self.window.quality() / 2;
        let fixed = &mut self.fixed_bytes;
        self.meter.estimate(history_bytes, || {
            if history_bytes / BYTES_PER_TOKEN < far {
                return 0;
            }
            *fixed.get_or_insert_with(|| system.len() as u64 + json_len(specs))
        })
    }

    /// The tools of the session changed (a deferred one joined): the fixed bytes are measured
    /// again when next needed.
    pub(crate) fn specs_changed(&mut self) {
        self.fixed_bytes = None;
    }

    /// The bytes of a batch: what the conversation must gain before it is looked at again, and
    /// the budget of the turns a manual compaction keeps.
    fn batch_bytes(&self) -> u64 {
        self.window.batch() * BYTES_PER_TOKEN
    }

    /// How many of the last messages a manual compaction keeps: none where the model may not be
    /// rewritten in part.
    pub(crate) fn kept_tail(&self, history: &History) -> usize {
        match self.rewrite.allows_kept_tail() {
            true => history.kept_tail(self.batch_bytes()),
            false => 0,
        }
    }

    /// Whether the conversation is worth looking at before this call: it would not fit the window,
    /// it has grown by a batch since it was last looked at, or the cache just went cold, which
    /// is when cleaning it costs nothing.
    pub(crate) fn wants_look(&self, tokens: u64, history_bytes: u64, cold: bool) -> bool {
        if tokens >= self.ceiling() {
            return self
                .compacted_at
                .is_none_or(|at| history_bytes >= at.saturating_add(self.batch_bytes()));
        }
        if !self.cost.params().autocompact {
            return false;
        }
        history_bytes >= self.looked_at.saturating_add(self.batch_bytes())
            || (cold && !self.cold_seen && history_bytes >= self.batch_bytes())
            || (self.boundary
                && history_bytes >= self.looked_at.saturating_add(self.batch_bytes() / 4))
    }

    /// The task list was written: `closed` when no task is left open. A look at the end of a task
    /// weighs a compaction that keeps only what the next task needs.
    pub(crate) fn task_boundary(&mut self, closed: bool) {
        self.boundary = closed;
    }

    /// The conversation was looked at, at `history_bytes` bytes, the cache cold or not.
    pub(crate) fn looked(&mut self, history_bytes: u64, cold: bool) {
        self.looked_at = history_bytes;
        self.cold_seen = cold;
        self.whole = false;
        self.boundary = false;
    }

    /// The sizes a decision is made from, in tokens. `plan` is what masking would do, if it may;
    /// `carried_bytes` what a compaction keeps of the conversation whatever it writes; `left` the
    /// calls the session may still make, when it has a limit.
    pub(crate) fn inputs(
        &self,
        tokens: u64,
        cold: bool,
        plan: Option<&MaskPlan>,
        carried_bytes: u64,
        left: Option<u64>,
    ) -> CostInputs {
        let summary = SUMMARY_TOKENS.min(tokens / 4);
        let carried = self
            .meter
            .tokens_of(carried_bytes)
            .max(CARRIED_FLOOR_TOKENS);
        // Kept whole, the conversation has no compaction to weigh.
        let kept = match self.whole && tokens < self.ceiling() {
            true => tokens,
            false => (summary + carried).min(tokens),
        };
        let inputs = CostInputs {
            prompt: tokens,
            tail: plan.map_or(0, |plan| self.meter.tokens_of(plan.tail)),
            freed: plan.map_or(0, |plan| self.meter.tokens_of(plan.freed)),
            summary,
            kept,
            turns: self
                .policy
                .horizon_turns
                .or(left)
                .unwrap_or(DEFAULT_HORIZON)
                .max(1),
            cold,
            quality: self.window.quality(),
            hard: self.ceiling(),
        };
        match self.boundary {
            true => inputs.at_task_boundary(CARRIED_FLOOR_TOKENS),
            false => inputs,
        }
    }

    pub(crate) fn decide(&self, inputs: &CostInputs) -> Decision {
        self.cost.decide(inputs)
    }

    /// A compaction the person asked for, weighed all the same.
    pub(crate) fn decide_manual(&self, inputs: &CostInputs) -> Decision {
        self.cost.decide_as(inputs, Action::Compact, Reason::Manual)
    }

    /// Keeps `decision` for `/context`.
    pub(crate) fn remember(&mut self, decision: Decision) {
        if self.recent.len() == RECENT_DECISIONS {
            self.recent.pop_front();
        }
        self.recent.push_back(decision);
    }

    pub(crate) fn recent(&self) -> Vec<Decision> {
        self.recent.iter().cloned().collect()
    }

    /// Whether `tokens` still fit the window: a compaction that failed ends the turn only when
    /// they do not.
    fn fits(&self, tokens: u64) -> bool {
        tokens < self.window.size()
    }

    /// Masking freed `freed_bytes` bytes, and the conversation is `history_bytes` bytes now. What
    /// the last call counted still describes the rest of it.
    fn masked(&mut self, freed_bytes: u64, history_bytes: u64) {
        self.meter.shrunk(freed_bytes);
        self.observed_bytes = self.observed_bytes.saturating_sub(freed_bytes);
        self.looked_at = history_bytes;
    }

    /// The conversation was replaced by a summary and is `history_bytes` bytes now; what was
    /// counted of it no longer holds.
    fn compacted(&mut self, history_bytes: u64, frozen_bytes: u64) {
        self.meter.forget();
        self.forget_tail(frozen_bytes);
        self.observed_bytes = 0;
        self.looked_at = history_bytes;
        self.compacted_at = Some(history_bytes);
        self.boundary = false;
    }

    /// The conversation was put back as it was before a summary replaced it, and is
    /// `history_bytes` bytes now: what was counted of it no longer holds. The cache is cold for
    /// it, so the next look cleans it as D2 would have (ADR 0018), but the person asked for the
    /// whole of it: that look does not compact it.
    fn restored(&mut self, history_bytes: u64, frozen_bytes: u64) {
        self.meter.forget();
        self.forget_tail(frozen_bytes);
        self.observed_bytes = 0;
        self.looked_at = history_bytes;
        self.cold_seen = false;
        self.compacted_at = None;
        self.whole = true;
    }

    /// Whether the session does something of the waits for its person (ADR 0018): someone waits
    /// for the answers, the cost model acts, and the model has a cache that expires. What it
    /// may do, a summary or pings, is the business of the relay.
    pub(crate) fn waits(&self) -> bool {
        self.policy.interactive && self.policy.autocompact.enabled() && self.cache_expires()
    }

    /// Whether the model reads its cache cheaper than it writes it, for a known time: what the
    /// time spent waiting can be weighed against.
    pub(crate) fn cache_expires(&self) -> bool {
        self.cost.prices().caches() && self.ttl().is_some()
    }

    /// D1: what to do with the entry about to expire, as far as the wait is.
    fn decide_wait(&self, inputs: &CostInputs, relay: &RelayInputs, waiting: Waiting) -> Decision {
        self.cost.while_away(inputs, relay, waiting)
    }

    /// D2: what to do with the relay summary of a person who came back after the expiry.
    fn decide_return(&self, inputs: &CostInputs, relay: &RelayInputs) -> Decision {
        self.cost.after_expiry(inputs, relay)
    }

    /// A compaction of the automatic kind failed with the conversation at `history_bytes`: it is
    /// not tried again before the conversation has grown by a batch.
    fn compaction_failed(&mut self, history_bytes: u64) {
        self.compacted_at = Some(history_bytes);
    }
}

impl Session {
    /// Looks at the conversation before a model call, when it is time, and does what pays: leaves
    /// it, masks the old tool outputs or compacts it. A conversation that no longer fits the
    /// window is compacted whatever it costs.
    ///
    /// Returns the usage of the summary request, if one was made, or the `Error` that ends the
    /// turn: a compaction that failed while the conversation still fits the window does not end
    /// it, the host is told and the call goes on.
    pub(crate) async fn make_room(&mut self) -> Result<Result<Usage, Event>, Closed> {
        // A masking may leave the conversation over the ceiling: one more look, for that.
        for _ in 0..2 {
            let tokens = self.tokens();
            let bytes = self.history.bytes();
            let cold = self.is_cold();
            if !self.budget.wants_look(tokens, bytes, cold) {
                break;
            }
            let (decision, plan) = self.decide(tokens, cold);
            // A compaction is looked at once it has ended: one an interrupt cancels leaves the
            // conversation to be looked at again by the next prompt.
            if decision.action != Action::Compact {
                self.budget.looked(bytes, cold);
            }
            match (decision.action, plan) {
                (Action::Mask, Some(plan)) if self.budget.may_mask() => {
                    self.mask(plan, decision).await?
                }
                // The provider clears on its side, the conversation of the session stays whole.
                (Action::Mask, Some(_)) => {
                    if !self.budget.clearing_armed() {
                        self.log_decision(&decision).await?;
                        self.budget.arm_clearing(&decision);
                    }
                    break;
                }
                (Action::Compact, _) => {
                    let outcome = self.auto_compact(tokens, decision).await;
                    self.budget.looked(self.history.bytes(), cold);
                    return outcome;
                }
                _ => {
                    // A look that had only one thing to say is not worth a row.
                    if decision.options.len() > 1 {
                        self.log_decision(&decision).await?;
                    }
                    break;
                }
            }
        }
        Ok(Ok(Usage::default()))
    }

    async fn auto_compact(
        &mut self,
        tokens: u64,
        decision: Decision,
    ) -> Result<Result<Usage, Event>, Closed> {
        match self
            .compact(CompactTrigger::Auto, None, Some(decision))
            .await?
        {
            Event::Error { kind, message, .. } => {
                // A conversation that no longer fits ends the turn, and the next prompt tries
                // again: one attempt a turn at most.
                if !self.budget.fits(tokens) {
                    return Ok(Err(self.error(kind, message)));
                }
                // One that fits goes on, and the next attempt waits for it to grow.
                self.budget.compaction_failed(self.history.bytes());
                self.emit(Event::CompactionFailed {
                    session_id: self.id.clone(),
                    kind,
                    message,
                })
                .await?;
                Ok(Ok(Usage::default()))
            }
            compacted => {
                let usage = match &compacted {
                    Event::Compacted { usage, .. } => *usage,
                    _ => Usage::default(),
                };
                self.emit(compacted).await?;
                Ok(Ok(usage))
            }
        }
    }

    /// Weighs the options for the conversation as it is: the plan of the masking, if the model
    /// may be masked or the provider clears for it, is made here, once. In the second case it
    /// only sizes what the provider would clear: the history is not touched.
    fn decide(&mut self, tokens: u64, cold: bool) -> (Decision, Option<MaskPlan>) {
        let plan = match self.budget.may_mask() || self.budget.clears_on_server() {
            true => self.history.mask_plan(),
            false => None,
        };
        let inputs = self.inputs(tokens, cold, plan.as_ref());
        let decision = self.budget.decide(&inputs);
        // Past this many images a request is refused or its images scaled down: the old ones go,
        // as a masking does, whatever the cost model says.
        let too_many = self.history.image_count() > MAX_IMAGES;
        if too_many
            && plan.is_some()
            && self.budget.may_mask()
            && decision.action == Action::Continue
        {
            let forced = Decision {
                action: Action::Mask,
                reason: Reason::Images,
                ..decision
            };
            return (forced, plan);
        }
        (decision, plan)
    }

    fn inputs(&self, tokens: u64, cold: bool, plan: Option<&MaskPlan>) -> CostInputs {
        let left = self
            .max_turns
            .map(|max| u64::from(max.saturating_sub(self.calls)));
        self.budget
            .inputs(tokens, cold, plan, self.history.carried_bytes(), left)
    }

    /// Whether the cache entry of the conversation is gone and a clean-up is allowed.
    fn is_cold(&self) -> bool {
        self.budget.cold_cleanup() && self.budget.ttl().is_some_and(|ttl| self.cache.cold(ttl))
    }

    /// Replaces the old tool outputs by their stub, on `decision`.
    async fn mask(&mut self, plan: MaskPlan, decision: Decision) -> Result<(), Closed> {
        let id = self.log_decision(&decision).await?;
        let keep = self.spared(plan.upto).await;
        let edit = ContextEdit::Mask {
            upto: plan.upto,
            keep,
        };
        self.history
            .apply(&edit)
            .expect("a masking applies to any conversation");
        self.cache.edited(id);
        self.budget.masked(plan.freed, self.history.bytes());
        self.record_edit(&edit).await;
        Ok(())
    }

    /// A masking is a frontier: the classifier of the Router says which of the outputs it would
    /// replace are worth keeping. In `on` they are kept; in `shadow` the answer is journaled
    /// and the masking is as the cost model weighed it.
    async fn spared(&mut self, upto: usize) -> Vec<String> {
        let Some(signals) = self
            .signals
            .clone()
            .filter(|_| self.router != RouterMode::Off)
        else {
            return Vec::new();
        };
        let mut candidates = self.history.mask_candidates(upto);
        candidates.truncate(crate::signals::MOST_LISTED);
        if candidates.is_empty() {
            return Vec::new();
        }
        let started = std::time::Instant::now();
        let Ok(signal) = signals.spared(&self.prompt_text, &candidates).await else {
            return Vec::new();
        };
        let latency = started.elapsed();
        let mut keep = signal.value;
        keep.retain(|id| {
            candidates
                .iter()
                .any(|candidate| &candidate.tool_use_id == id)
        });
        let applied = self.router == RouterMode::On;
        if let Some(journal) = self.journal.clone() {
            let decision = crate::RouteDecision {
                chosen: crate::RouteCell {
                    step: self.steps.next_kind(),
                    model: self.model.clone(),
                    effort: self.effort.in_force(),
                },
                calculation: crate::signals::journaled(
                    "mask_keep",
                    serde_json::json!({ "asked": candidates.len(), "keep": keep }),
                    signal.cost_usd,
                    latency,
                    applied,
                ),
            };
            journal.route_decision(&self.id, &decision).await;
        }
        if applied { keep } else { Vec::new() }
    }

    /// Tells the journal and the host what the cost model decided. Resolves to the number the
    /// journal gave it.
    async fn log_decision(&mut self, decision: &Decision) -> Result<Option<u64>, Closed> {
        let id = match &self.journal {
            Some(journal) => journal.decision(&self.id, decision).await,
            None => None,
        };
        self.budget.remember(decision.clone());
        self.emit(Event::ContextDecision {
            session_id: self.id.clone(),
            id,
            decision: decision.clone(),
        })
        .await?;
        Ok(id)
    }

    /// Replaces the conversation by a summary the model writes of it, and the recent turns when
    /// the trigger is manual. The request replays the conversation as the last one sent it, then
    /// asks for the summary: with the same model, system, tools and cache key, it reads the
    /// prefix the session has already paid for from the cache.
    ///
    /// Where the provider compacts on its own side and no `instructions` ask for another summary,
    /// it does: the reasoning of the model survives its compaction, and a summary of the session
    /// would drop it. The session writes the summary itself when the provider cannot or will not.
    ///
    /// `decision` is what the cost model decided; a compaction the person asked for has none and
    /// gets the calculation of its own.
    ///
    /// Returns `Compacted`, or the `Error` that says why not, the history unchanged.
    pub(crate) async fn compact(
        &mut self,
        trigger: CompactTrigger,
        instructions: Option<String>,
        decision: Option<Decision>,
    ) -> Result<Event, Closed> {
        if self.history.len() < 2 {
            return Ok(self.error(ErrorKind::InvalidRequest, NOT_ENOUGH_MESSAGES.into()));
        }
        let name = match trigger {
            CompactTrigger::Auto => "auto",
            CompactTrigger::Manual => "manual",
        };
        let asked = instructions.clone();
        let tokens = self.tokens();
        let instructions = match self.hooks.pre_compact(name, instructions).await {
            Ok(instructions) => instructions,
            // A conversation that no longer fits cannot be sent as it is: as in Claude Code, the
            // compaction runs whatever the hook says, and the person is told why.
            Err(blocked) if trigger == CompactTrigger::Auto && !self.budget.fits(tokens) => {
                let warning = format!(
                    "{blocked}; the conversation no longer fits the window, so it is compacted \
                     all the same"
                );
                self.emit(Event::HookWarning {
                    session_id: self.id.clone(),
                    message: warning,
                })
                .await?;
                asked
            }
            Err(blocked) => return Ok(self.error(ErrorKind::InvalidRequest, blocked)),
        };
        let keep_summary = self.hooks.hears_post_compact();
        let (compacted, summary) = self
            .compact_now(trigger, instructions, decision, keep_summary)
            .await?;
        if let Event::Compacted { .. } = &compacted {
            if let Some(reminders) = self.reminders.as_mut() {
                reminders.summarized();
            }
            self.hooks.post_compact(name, || summary).await;
            let model = self.model.clone();
            self.hooks
                .session_start(SessionStart::Compact, &model)
                .await;
        }
        Ok(compacted)
    }

    /// What `/compact` would keep right now, as an answer to `Command::CompactPreview`.
    pub(crate) fn compact_preview(&mut self) -> Event {
        Event::ContextChanged {
            session_id: self.id.clone(),
            change: ContextChange::CompactPreview {
                total: self.history.len(),
                kept: self.budget.kept_tail(&self.history),
                tokens: self.tokens(),
            },
        }
    }

    /// The compaction itself, and the text of its summary: empty when the provider wrote it as
    /// items nobody can read, or when it failed.
    async fn compact_now(
        &mut self,
        trigger: CompactTrigger,
        instructions: Option<String>,
        decision: Option<Decision>,
        keep_summary: bool,
    ) -> Result<(Event, String), Closed> {
        let tokens_before = self.tokens();
        if instructions.is_none() && self.budget.server_compaction() {
            match self.compact_on_server(trigger).await? {
                Served::Kept { blocks, usage } => {
                    // Everything the provider saw is in its items: no message stays.
                    let edit = ContextEdit::Opaque {
                        blocks,
                        kept: 0,
                        trigger,
                        tokens_before,
                        tokens_after: 0,
                    };
                    let id = self.log_compaction(decision, tokens_before).await?;
                    let event = self.commit(edit, trigger, tokens_before, usage, id).await?;
                    return Ok((event, String::new()));
                }
                Served::Failed(error) => return Ok((*error, String::new())),
                Served::Declined => self.budget.server_compaction_declined(),
            }
        }
        let kept = match trigger {
            // In the middle of a turn: what the turn is doing is in the summary.
            CompactTrigger::Auto => 0,
            CompactTrigger::Manual => self.budget.kept_tail(&self.history),
        };
        let (summary, usage) = match self.request_summary(instructions.as_deref(), kept).await? {
            Ok(written) => written,
            Err(error) => return Ok((error, String::new())),
        };

        let id = self.log_compaction(decision, tokens_before).await?;
        let summary = summary.into_text();
        // Copied for the `PostCompact` hooks only.
        let kept_summary = match keep_summary {
            true => summary.clone(),
            false => String::new(),
        };
        let edit = ContextEdit::Compact {
            summary,
            kept,
            trigger,
            tokens_before,
            tokens_after: 0,
        };
        let event = self.commit(edit, trigger, tokens_before, usage, id).await?;
        Ok((event, kept_summary))
    }

    /// Tells what the cost model made of a compaction that succeeded: `decision`, or the
    /// calculation of its own for one the person asked for.
    async fn log_compaction(
        &mut self,
        decision: Option<Decision>,
        tokens_before: u64,
    ) -> Result<Option<u64>, Closed> {
        let decision = match decision {
            Some(decision) => decision,
            None => {
                let cold = self.is_cold();
                let inputs = self.inputs(tokens_before, cold, None);
                self.budget.decide_manual(&inputs)
            }
        };
        self.log_decision(&decision).await
    }

    /// Applies the compaction `edit` to the history, journals it and tells the host. `usage` is
    /// what the call that made it consumed, `id` the decision that led to it, if any.
    async fn commit(
        &mut self,
        edit: ContextEdit,
        trigger: CompactTrigger,
        tokens_before: u64,
        usage: Usage,
        id: Option<u64>,
    ) -> Result<Event, Closed> {
        self.history
            .apply(&edit)
            .expect("a compaction applies to any conversation");
        // The summary replaces the system messages that changed the effort: the requests carry
        // the one in force.
        self.effort.summarized();
        self.cache.edited(id);
        self.budget
            .compacted(self.history.bytes(), self.history.frozen_bytes());
        let tokens_after = self.tokens();
        self.record_edit(&edit.leaving(tokens_after)).await;
        Ok(Event::Compacted {
            session_id: self.id.clone(),
            trigger,
            tokens_before,
            tokens_after,
            usage,
        })
    }

    /// The provider answered a request with its own compaction in it (`blocks`, the items), which
    /// came ahead of what the model said: the conversation goes on from the items, and from what
    /// follows them in the message, which is the last one. Returns `Compacted`, to be told after
    /// the message.
    pub(crate) async fn adopt_compaction(
        &mut self,
        blocks: Vec<ContentBlock>,
    ) -> Result<Event, Closed> {
        let tokens_before = self.tokens();
        let edit = ContextEdit::Opaque {
            blocks,
            kept: 1,
            trigger: CompactTrigger::Auto,
            tokens_before,
            tokens_after: 0,
        };
        // What the call consumed was counted with the message.
        self.commit(
            edit,
            CompactTrigger::Auto,
            tokens_before,
            Usage::default(),
            None,
        )
        .await
    }

    /// Has the provider compact the conversation: with its own endpoint for a compaction asked
    /// for, with the trigger of a request in the middle of a turn, where the call is already
    /// the one that goes on after.
    async fn compact_on_server(&mut self, trigger: CompactTrigger) -> Result<Served, Closed> {
        let compaction = match trigger {
            CompactTrigger::Auto => Compaction::Trigger,
            CompactTrigger::Manual => Compaction::Off,
        };
        let request = self.request(self.history.request(), compaction);
        let outcome = match trigger {
            CompactTrigger::Manual => self
                .provider
                .compact(request)
                .await
                .map(|compacted| (compacted.blocks, compacted.usage)),
            CompactTrigger::Auto => match self.collect(request).await? {
                Ok((message, usage, _)) => {
                    self.cache_call(&usage).await?;
                    let blocks = message
                        .content
                        .into_iter()
                        // The settings the provider put back after its window go with it.
                        .filter(|block| block.is_compaction() || block.is_configuration_update())
                        .collect();
                    Ok((blocks, usage))
                }
                Err(error) => Err(error),
            },
        };
        Ok(match outcome {
            Ok((blocks, usage)) if !blocks.is_empty() => Served::Kept { blocks, usage },
            // A reply with no item was no compaction: the provider took the request for another.
            Ok(_) => Served::Declined,
            Err(error) if error.kind == ErrorKind::InvalidRequest => Served::Declined,
            Err(error) => Served::Failed(Box::new(self.error(error.kind, error.message))),
        })
    }

    /// What the lifetime of the end of the next request depends on: a subagent or a command of
    /// the session running in the background, which the session waits on, and whether the short
    /// entries of the cache have expired.
    fn moment(&self) -> Moment {
        Moment {
            background: self
                .tools
                .background()
                .is_some_and(|background| !background.is_idle(&self.id.0)),
            cold: self.budget.ttl().is_some_and(|ttl| self.cache.cold(ttl)),
        }
    }

    /// The request of a call of the session over `messages`.
    pub(crate) fn request(&self, messages: Transcript, compaction: Compaction) -> Request {
        Request {
            model: self.model.clone(),
            system: self.system.clone(),
            messages,
            // Without `WebSearch` while the searches of the session tree are used up.
            tools: match self.tools.background() {
                Some(background) => background.offered(&self.specs),
                None => self.specs.clone(),
            },
            max_tokens: MAX_TOKENS,
            effort: self.effort.request(),
            // One prefix is one cache key: the sessions that open with it share its entry.
            cache_key: Some(self.cache_key.clone()),
            frozen_head: self.frozen_head,
            compaction,
            prewarm: false,
            thinking: self.thinking,
            fast: self.fast,
            clearing: self.budget.clearing(),
            long_turn: self.budget.long_turn(self.history.bytes(), self.moment()),
        }
    }

    /// The session waits: `/btw` and `/recap` read the conversation as it now stands, its last
    /// answer included.
    pub(crate) fn show_asides(&self) {
        if let Some(asides) = &self.asides {
            asides.saw(&self.request(self.history.request(), Compaction::Off));
        }
    }

    /// The provider turned a feature the request asked for down and went on without it: the
    /// session does not ask for it again.
    pub(crate) fn declined(&mut self, feature: Feature) {
        match feature {
            Feature::Compaction => self.budget.server_compaction_declined(),
            Feature::Clearing => self.budget.clearing_declined(),
            // The provider drops the messages it cannot send: the requests carry the effort
            // that was asked for themselves.
            Feature::EffortMessages => self.effort.declined(),
            Feature::ClearAt | Feature::InlineTools | Feature::Advisor => {}
        }
    }

    /// Reads the conversation followed by `asked` into the cache, with the least answer the
    /// provider accepts: a ping of the wait (ADR 0018). Nothing of it joins the conversation,
    /// and it is no turn of it: the journal does not keep it. Whether the call went through.
    pub(crate) async fn ping_cache(&mut self, asked: Message) -> Result<bool, Closed> {
        let mut request = self.request(self.history.request_after(asked), Compaction::Off);
        request.max_tokens = self.budget.min_output;
        request.prewarm = true;
        Ok(match self.collect(request).await? {
            Ok((_, usage, _)) => {
                self.cache.pinged(&usage);
                true
            }
            Err(_) => false,
        })
    }

    /// D1 or D2 of the relay (ADR 0018), weighed by `weigh` on the sizes of the conversation as
    /// it is, `cold` or not, and journaled. The decision and the number the journal gave it.
    pub(crate) async fn weigh_relay(
        &mut self,
        cold: bool,
        relay: &RelayInputs,
        waiting: Option<Waiting>,
    ) -> Result<(Decision, Option<u64>), Closed> {
        let tokens = self.tokens();
        let plan = match self.budget.may_mask() {
            true => self.history.mask_plan(),
            false => None,
        };
        let inputs = self.inputs(tokens, cold, plan.as_ref());
        let decision = match waiting {
            Some(waiting) => self.budget.decide_wait(&inputs, relay, waiting),
            None => self.budget.decide_return(&inputs, relay),
        };
        let id = self.log_decision(&decision).await?;
        Ok((decision, id))
    }

    /// Writes the summary of the conversation as it is, on the warm prefix, without touching
    /// it: with the compaction of the provider where it has one, by the model otherwise. The
    /// summary and what its call used; `None` when neither could.
    pub(crate) async fn summarize_warm(&mut self) -> Result<Option<(Summarized, Usage)>, Closed> {
        if self.budget.server_compaction() {
            match self.compact_on_server(CompactTrigger::Manual).await? {
                Served::Kept { blocks, usage } => {
                    return Ok(Some((Summarized::Opaque(blocks), usage)));
                }
                Served::Failed(_) => return Ok(None),
                Served::Declined => self.budget.server_compaction_declined(),
            }
        }
        Ok(match self.request_summary(None, 0).await? {
            Ok((summary, usage)) => Some((Summarized::Text(summary), usage)),
            Err(_) => None,
        })
    }

    /// Replaces the conversation by `summarized`, on decision `decision`: the next chapter
    /// begins (ADR 0018). Its number and the tokens of the conversation it leaves.
    pub(crate) async fn begin_chapter(
        &mut self,
        summarized: Summarized,
        tokens_before: u64,
        decision: Option<u64>,
    ) -> (u32, u64) {
        let (summary, blocks) = match summarized {
            Summarized::Text(summary) => (summary.into_text(), Vec::new()),
            Summarized::Opaque(blocks) => (String::new(), blocks),
        };
        let edit = ContextEdit::Chapter {
            summary,
            blocks,
            tokens_before,
            tokens_after: 0,
            decision,
        };
        self.history
            .apply(&edit)
            .expect("a chapter opens on any conversation");
        // The summary replaces the system messages that changed the effort: the requests carry
        // the one in force.
        self.effort.summarized();
        self.cache.edited(decision);
        self.budget
            .compacted(self.history.bytes(), self.history.frozen_bytes());
        let tokens_after = self.tokens();
        self.record_edit(&edit.leaving(tokens_after)).await;
        (self.history.chapter(), tokens_after)
    }

    /// Puts the whole conversation back in place of the chapter that is open, while it can be
    /// abandoned: what the chapter ran, to be asked again. `None` when there is none.
    pub(crate) async fn end_chapter(&mut self) -> Option<Abandoned> {
        let abandoned = self.history.abandon_chapter()?;
        let edit = ContextEdit::ChapterAbandon {
            chapter: abandoned.chapter,
        };
        // The chapter `abandon_chapter` names is the open one.
        self.history.apply(&edit).ok()?;
        self.record_edit(&edit).await;
        // The entry that is left is the prefix of the chapter, not of this conversation.
        self.cache.cooled();
        self.budget
            .restored(self.history.bytes(), self.history.frozen_bytes());
        self.effort.restored(self.history.noticed());
        Some(abandoned)
    }

    /// Streams `request` to its end, telling the host of the account moves on the way.
    async fn collect(
        &mut self,
        request: Request,
    ) -> Result<Result<(Message, Usage, StopReason), ProviderError>, Closed> {
        let mut stream = self.provider.stream(request);
        let mut reply = None;
        while let Some(item) = stream.next().await {
            if item.as_ref().is_ok_and(StreamEvent::answers) {
                self.began();
            }
            match item {
                Ok(StreamEvent::AccountSwitch(switch)) => self.switched(switch).await?,
                Ok(StreamEvent::ModelFallback(fallback)) => self.fell_back(fallback).await?,
                Ok(StreamEvent::CacheMiss(miss)) => self.cache.diagnosed(miss),
                Ok(StreamEvent::Declined { feature }) => self.declined(feature),
                Ok(StreamEvent::MessageDone {
                    message,
                    usage,
                    stop_reason,
                }) => reply = Some((message, usage, stop_reason)),
                Ok(_) => {}
                Err(error) => return Ok(Err(error)),
            }
        }
        Ok(reply.ok_or_else(|| ProviderError {
            kind: ErrorKind::Network,
            message: "the provider stream ended before the reply was complete".into(),
        }))
    }

    /// Asks the model for the summary of the conversation, `kept` last messages of which stay as
    /// they are. The history is not touched.
    ///
    /// Returns the summary and what the request used, or the `Error` that says why there is none:
    /// the call failed, or the reply was not a whole summary.
    async fn request_summary(
        &mut self,
        instructions: Option<&str>,
        kept: usize,
    ) -> Result<Result<(Summary, Usage), Event>, Closed> {
        let mut spent = Usage::default();
        let prompt = self.budget.compact_prompt().map(str::to_owned);
        let prompt = prompt.as_deref();
        // A summary that runs out of room has one last try, asked shorter: the request replays
        // the same conversation, which the first one left warm.
        let mut last_try = false;
        loop {
            let text = match last_try {
                false => summary_request(prompt, instructions, kept > 0),
                true => shorter_summary_request(prompt, instructions, kept > 0),
            };
            let asked = Message {
                role: Role::User,
                content: vec![ContentBlock::text(text)],
            };
            let request = self.request(self.history.request_after(asked), Compaction::Off);
            let (message, usage, stop_reason) = match self.collect(request).await? {
                Ok(reply) => reply,
                Err(error) => return Ok(Err(self.error(error.kind, error.message))),
            };
            self.cache_call(&usage).await?;
            spent = spent + usage;
            let text = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let out_of_room = stop_reason == StopReason::MaxTokens;
            let cut_short = out_of_room || stop_reason == StopReason::ToolUse;
            if let Some(summary) = Summary::from_reply(&text, cut_short) {
                return Ok(Ok((summary, spent)));
            }
            if !out_of_room || last_try {
                return Ok(Err(self.error(
                    ErrorKind::InvalidRequest,
                    match cut_short {
                        true => "the summary the model wrote was cut short",
                        false => "the model wrote no summary to compact with",
                    }
                    .into(),
                )));
            }
            last_try = true;
        }
    }

    /// `/pin`: the fact goes to the journal and to the facts a compaction carries over.
    pub(crate) async fn pin(&mut self, text: String) {
        let edit = ContextEdit::Pin { text };
        self.history
            .apply(&edit)
            .expect("a pin applies to any conversation");
        self.record_edit(&edit).await;
    }

    /// `/rewind`: the conversation goes back to before the `back`-th prompt from the end, and the
    /// journal keeps a marker of it. Returns the text of that prompt.
    pub(crate) async fn rewind(&mut self, back: usize) -> Result<String, String> {
        let prompts = self.history.prompts();
        let Some((keep, text)) = back
            .checked_sub(1)
            .and_then(|from_end| prompts.len().checked_sub(from_end + 1))
            .map(|at| prompts[at].clone())
        else {
            return Err(format!(
                "the conversation has {} prompt(s) to go back to",
                prompts.len()
            ));
        };
        let edit = ContextEdit::Rewind { keep };
        self.history
            .apply(&edit)
            .map_err(|_| "the conversation cannot be cut there".to_owned())?;
        self.record_edit(&edit).await;
        Ok(text)
    }

    /// `/autocompact`.
    pub(crate) fn set_autocompact(&mut self, setting: Autocompact) {
        self.budget.set_autocompact(setting);
    }

    /// What the conversation as it is leaves to the results of the next tool calls: the share
    /// of their budget, and the room before the window is full.
    pub(crate) fn output_room(&mut self) -> OutputRoom {
        let tokens = self.tokens();
        let window = self.budget.window();
        let scale = window.tool_output_scale(tokens);
        let left = window.hard_at().saturating_sub(tokens);
        OutputRoom::new(scale, self.budget.bytes_of(left))
    }

    pub(crate) fn tokens(&mut self) -> u64 {
        self.budget
            .tokens(self.history.bytes(), &self.system, &self.specs)
    }

    /// Tells the tools that the context changed, then journals `edit`.
    async fn record_edit(&self, edit: &ContextEdit) {
        self.tools.context_edited();
        if let Some(journal) = &self.journal {
            journal.edit(&self.id, edit).await;
        }
    }
}

/// The bytes the tools take in a request, counted without keeping them.
pub(crate) fn json_len(specs: &[ToolSpec]) -> u64 {
    struct Count(u64);
    impl io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 += bytes.len() as u64;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, specs).expect("the specs are plain data");
    count.0
}

#[cfg(test)]
mod tests {
    use tmrw_provider::PromptCacheTtl;

    use super::*;

    fn budget() -> ContextBudget {
        // 10 000 tokens: the ceiling at 6 500, the quality zone at 4 060, a batch of 406 tokens.
        ContextBudget::new("ollama/test", 10_000, ContextPolicy::default())
    }

    fn usage(input_tokens: u64) -> Usage {
        Usage {
            input_tokens,
            output_tokens: 10,
            ..Usage::default()
        }
    }

    /// Opus 5.5 behind a provider that clears and compacts on its side: `r = 0,05`, `W = 1,25`.
    fn claude() -> ContextBudget {
        ContextBudget::new("claude-opus-5-5", 1_000_000, ContextPolicy::default()).with_provider(
            &Capabilities {
                threshold_compaction: true,
                server_clearing: true,
                ..Capabilities::default()
            },
        )
    }

    #[test]
    fn the_clearing_asked_of_the_api_is_what_the_cost_model_found_to_pay_and_never_changes() {
        let mut budget = claude();
        assert!(budget.clears_on_server(), "its reasoning is not rewritten");
        assert!(budget.clearing().is_empty());
        let inputs = CostInputs {
            prompt: 200_000,
            tail: 20_000,
            freed: 150_000,
            summary: 8_000,
            kept: 8_000,
            turns: 8,
            cold: false,
            quality: 100_000,
            hard: 900_000,
        };

        budget.arm_clearing(&budget.decide(&inputs));
        let asked = budget.clearing();
        let tool_uses = asked.tool_uses.clone().expect("the results are cleared");

        assert_eq!(tool_uses.trigger_tokens, 200_000);
        assert_eq!(
            tool_uses.clear_at_least, 60_000,
            "(1,25 − 0,05) · 20k / (0,05 · 8)"
        );
        assert_eq!(tool_uses.keep, KEPT_TOOL_USES);
        assert_eq!(asked.thinking, Some(ThinkingKeep::All));
        let later = CostInputs {
            prompt: 300_000,
            tail: 5_000,
            ..inputs
        };
        budget.arm_clearing(&budget.decide(&later));
        assert_eq!(budget.clearing(), asked, "the same value at each request");

        budget.clearing_declined();
        assert!(budget.clearing().is_empty());
        assert!(!budget.clears_on_server());
    }

    #[test]
    fn a_model_that_may_be_masked_is_masked_by_the_session_not_cleared_by_the_api() {
        let budget = ContextBudget::new("claude-sonnet-4-5", 200_000, ContextPolicy::default())
            .with_provider(&Capabilities {
                server_clearing: true,
                ..Capabilities::default()
            });
        assert!(budget.may_mask());
        assert!(!budget.clears_on_server());
    }

    /// [`claude`], weighing a single wait to come: `π · (W − r) = 0,36` per token.
    fn one_wait() -> ContextBudget {
        ContextBudget::new(
            "claude-opus-5-5",
            1_000_000,
            ContextPolicy {
                horizon_turns: Some(1),
                ..ContextPolicy::default()
            },
        )
    }

    fn short(bytes: u64) -> CachedTail {
        CachedTail { bytes, long: false }
    }

    fn long(bytes: u64) -> CachedTail {
        CachedTail { bytes, long: true }
    }

    #[test]
    fn the_long_lifetime_follows_how_little_a_call_adds_to_what_the_entry_holds() {
        let mut budget = one_wait();
        budget.observe(&usage(100_000), 400_000, long(396_000));

        assert!(
            budget.long_turn(404_000, Moment::default()),
            "1k tokens added to 101k"
        );
        assert!(
            !budget.long_turn(1_000_000, Moment::default()),
            "150k added to 250k"
        );

        budget.compacted(40_000, 0);
        assert!(
            !budget.long_turn(44_000, Moment::default()),
            "a conversation just rewritten is written whole"
        );
    }

    #[test]
    fn going_long_writes_the_short_entries_again_which_the_waits_to_come_must_pay() {
        let mut budget = one_wait();
        budget.observe(&usage(250_000), 1_000_000, short(996_000));
        assert!(
            !budget.long_turn(1_004_000, Moment::default()),
            "1k added, but the 249k of the short entry would be written again for one wait"
        );

        let mut fresh = one_wait();
        fresh.observe(&usage(250_000), 1_000_000, long(996_000));
        assert!(
            fresh.long_turn(1_004_000, Moment::default()),
            "the same 1k after nothing short"
        );

        let mut eight = claude();
        eight.observe(&usage(250_000), 1_000_000, short(996_000));
        assert!(
            eight.long_turn(1_004_000, Moment::default()),
            "eight turns to come pay the switch back"
        );
    }

    #[test]
    fn short_entries_that_expired_during_a_wait_cost_nothing_to_leave_and_the_end_goes_long() {
        let mut budget = one_wait();
        budget.observe(&usage(250_000), 1_000_000, short(996_000));
        assert!(!budget.long_turn(1_004_000, Moment::default()));
        assert!(
            budget.long_turn(
                1_004_000,
                Moment {
                    cold: true,
                    ..Moment::default()
                }
            ),
            "back after the short lifetime: nothing short is left to write again"
        );
    }

    #[test]
    fn the_frozen_context_already_lives_long_and_is_never_written_again() {
        let mut budget = one_wait().with_frozen(390_000);
        budget.observe(&usage(100_000), 400_000, short(396_000));
        // 3,5k tokens after the frozen context: 0,36 · 3,5k = 1,26k against 0,75 · 1k written
        // and 1,95 · 1,5k of short entries.
        assert!(!budget.long_turn(404_000, Moment::default()));
        budget.compacted(392_000, 390_000);
        budget.observe(&usage(98_000), 392_000, long(391_000));
        assert!(
            budget.long_turn(393_000, Moment::default()),
            "the compaction kept the frozen context: only the new end counts"
        );
    }

    #[test]
    fn a_session_nobody_waits_on_takes_the_long_lifetime_only_while_work_runs_in_the_background() {
        let policy = ContextPolicy {
            interactive: false,
            ..ContextPolicy::default()
        };
        let mut budget = ContextBudget::new("claude-opus-5-5", 1_000_000, policy);
        budget.observe(&usage(100_000), 400_000, long(396_000));

        assert!(
            !budget.long_turn(404_000, Moment::default()),
            "no turn comes back after a wait"
        );
        assert!(
            budget.long_turn(
                404_000,
                Moment {
                    background: true,
                    ..Moment::default()
                }
            ),
            "a subagent or a command still runs: the session waits on it"
        );
    }

    #[test]
    fn a_lifetime_the_settings_set_wins_over_the_cost_model_where_the_cache_has_a_long_one() {
        let set = |model: &str, ttl| {
            let policy = ContextPolicy {
                cache_ttl: tmrw_context::CacheTtls::new(Some(ttl), None, None),
                ..ContextPolicy::default()
            };
            let mut budget = ContextBudget::new(model, 1_000_000, policy);
            budget.observe(&usage(100_000), 400_000, long(396_000));
            budget
        };
        let (short_ttl, long_ttl) = (PromptCacheTtl::FiveMinutes, PromptCacheTtl::OneHour);
        assert!(
            !set("claude-opus-5-5", short_ttl).long_turn(404_000, Moment::default()),
            "5m, where the cost model would go long"
        );
        assert!(
            set("claude-opus-5-5", long_ttl).long_turn(44_000_000, Moment::default()),
            "1h, where the cost model would stay short"
        );
        assert!(
            !set("gpt-5.5", long_ttl).long_turn(404_000, Moment::default()),
            "no long lifetime to give"
        );
    }

    #[test]
    fn the_threshold_of_the_api_moves_the_ceiling_of_the_session_like_the_compaction_of_openai() {
        let plain = ContextBudget::new("claude-opus-5-5", 1_000_000, ContextPolicy::default());
        let served = claude();
        assert_eq!(plain.compaction(), Compaction::Off);
        assert!(matches!(served.compaction(), Compaction::Threshold(_)));
        assert!(served.ceiling() > plain.ceiling());
        assert!(
            !served.server_compaction(),
            "no call of its own to compact with"
        );
    }

    #[test]
    fn the_whole_history_put_back_is_cleaned_cold_but_not_compacted_at_its_first_look() {
        let mut budget = budget();
        budget.restored(20_000, 0);
        assert!(
            budget.wants_look(5_000, 20_000, true),
            "the cold cache is looked at"
        );
        let whole = budget.inputs(5_000, true, None, 0, None);
        assert_eq!(whole.kept, whole.prompt, "no compaction to weigh");
        assert_ne!(budget.decide(&whole).action, Action::Compact);

        budget.looked(20_000, true);
        let later = budget.inputs(5_000, true, None, 0, None);
        assert!(
            later.kept < later.prompt,
            "the looks after it weigh it again"
        );
        let ceiling = {
            budget.restored(20_000, 0);
            budget.inputs(7_000, true, None, 0, None)
        };
        assert!(
            ceiling.kept < ceiling.prompt,
            "the ceiling compacts whatever"
        );
    }

    #[test]
    fn a_call_that_counted_nothing_leaves_the_estimate_on_the_bytes() {
        let mut budget = budget();
        budget.observe(&usage(0), 40_000, short(40_000));
        assert_eq!(budget.tokens(40_000, "", &[]), 10_000);

        budget.observe(&usage(9_000), 40_000, short(40_000));
        assert_eq!(budget.tokens(40_000, "", &[]), 9_010);
        budget.observe(&usage(0), 44_000, short(44_000));
        assert_eq!(
            budget.tokens(44_000, "", &[]),
            10_010,
            "the last count and the growth since"
        );
    }

    #[test]
    fn the_fixed_bytes_are_measured_again_when_the_tools_change() {
        let mut budget = budget();
        let tool = ToolSpec {
            name: "mcp__a__one".into(),
            description: "x".repeat(4_000),
            input_schema: serde_json::json!({ "type": "object" }),
            defer_loading: true,
        };
        let before = budget.tokens(40_000, "", &[]);

        assert_eq!(
            budget.tokens(40_000, "", std::slice::from_ref(&tool)),
            before,
            "measured once"
        );
        budget.specs_changed();
        assert!(budget.tokens(40_000, "", std::slice::from_ref(&tool)) > before);
    }

    #[test]
    fn a_failed_compaction_waits_for_a_batch_and_a_done_one_does_too() {
        let mut budget = budget();
        let batch = budget.batch_bytes();
        assert!(budget.wants_look(6_500, 26_000, false));
        budget.compaction_failed(26_000);
        assert!(!budget.wants_look(6_600, 26_000 + batch - 1, false));
        assert!(budget.wants_look(6_900, 26_000 + batch, false));

        budget.compacted(5_000, 0);
        assert!(!budget.wants_look(6_500, 5_100, false));
    }

    #[test]
    fn a_model_that_may_not_be_rewritten_is_never_masked_and_keeps_no_turn() {
        let mut history = History::default();
        for turn in 0..4 {
            history.record(text(Role::User, &format!("prompt {turn}")));
            history.record(text(Role::Assistant, "answer"));
        }
        let allowed = budget();
        assert_eq!(allowed.kept_tail(&history), 4, "two turns of two messages");
        assert!(allowed.may_mask());

        for model in [
            "claude-fable-5-1",
            "claude-mythos-5-2",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "gpt-5.6",
        ] {
            let forbidden = ContextBudget::new(model, 10_000, ContextPolicy::default());
            assert_eq!(forbidden.kept_tail(&history), 0, "{model}");
            assert!(!forbidden.may_mask(), "{model}");
            assert!(forbidden.wants_look(9_999, 40_000, false), "{model}");
        }
    }

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::text(text)],
        }
    }

    #[test]
    fn the_conversation_is_looked_at_again_after_a_batch_or_when_the_cache_goes_cold() {
        let mut budget = budget();
        let batch = budget.batch_bytes();
        assert!(!budget.wants_look(100, batch - 1, false));
        assert!(budget.wants_look(100, batch, false));

        budget.looked(20_000, false);
        assert!(!budget.wants_look(100, 20_000 + batch - 1, false));
        assert!(budget.wants_look(100, 20_000 + batch, false));

        assert!(budget.wants_look(100, 20_100, true), "the cache went cold");
        budget.looked(20_100, true);
        assert!(!budget.wants_look(100, 20_200, true), "once");
        budget.observe(&usage(0), 20_200, short(20_200));
        assert!(
            budget.wants_look(100, 20_200, true),
            "cold again after a call"
        );
    }

    #[test]
    fn a_session_that_turns_autocompact_off_is_only_looked_at_at_the_ceiling() {
        let mut budget = budget();
        budget.set_autocompact(Autocompact::Off);
        assert!(!budget.wants_look(5_000, 1_000_000, true));
        assert!(budget.wants_look(6_500, 26_000, false));

        budget.set_autocompact(Autocompact::Quality(1_000));
        assert_eq!(budget.window().quality(), 1_000);
        assert!(budget.wants_look(2_000, 20_000, false));
    }

    #[test]
    fn the_horizon_is_the_setting_then_the_calls_left_then_eight() {
        let inputs =
            |budget: &ContextBudget, left| budget.inputs(1_000, false, None, 0, left).turns;
        let mut budget = budget();
        assert_eq!(inputs(&budget, None), DEFAULT_HORIZON);
        assert_eq!(inputs(&budget, Some(3)), 3);
        assert_eq!(inputs(&budget, Some(0)), 1);
        budget.policy.horizon_turns = Some(20);
        assert_eq!(inputs(&budget, Some(3)), 20);
    }

    #[test]
    fn only_the_last_decisions_are_kept() {
        let mut budget = budget();
        let inputs = budget.inputs(1_000, false, None, 0, None);
        for at in 0..5 {
            let mut decision = budget.decide(&inputs);
            decision.inputs.prompt = at;
            budget.remember(decision);
        }
        let prompts = budget
            .recent()
            .iter()
            .map(|decision| decision.inputs.prompt)
            .collect::<Vec<_>>();
        assert_eq!(prompts, [2, 3, 4]);
    }
}

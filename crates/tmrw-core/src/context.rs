//! Keeps a session inside the context window of its model (ADR 0007, 0018): before each model call
//! it masks the old tool outputs once the conversation is half way to the threshold, and compacts
//! it at the threshold. `Command::Compact` compacts on demand. Each is a [`ContextEdit`] the
//! session applies to its history and the journal records, so that a resume replays it.
//!
//! A model whose [`RewritePolicy`] forbids it is never masked, and its compactions keep no turn:
//! only the summary and the project context carry on.

use std::io;

use futures::StreamExt;
use tmrw_context::{
    BYTES_PER_TOKEN, ContextMeter, ContextWindow, RewritePolicy, Summary, summary_request,
};
use tmrw_provider::{
    Compaction, ContentBlock, ErrorKind, Message, ProviderError, Request, Role, StopReason,
    StreamEvent, ToolSpec, Transcript, Usage,
};

use crate::agent::{Closed, MAX_TOKENS, Session};
use crate::history::History;
use crate::{CompactTrigger, ContextEdit, Event};

/// Message of the error of a compaction asked of a conversation with nothing to summarize.
pub const NOT_ENOUGH_MESSAGES: &str = "Not enough messages to compact";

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
    Failed(Event),
}

/// What a session knows of the size of its conversation against the window of its model.
pub(crate) struct ContextBudget {
    window: ContextWindow,
    rewrite: RewritePolicy,
    meter: ContextMeter,
    /// The bytes of the system prompt and of the tools, which no call has counted yet: measured
    /// when first needed, since the sessions that observe a call never need it.
    fixed_bytes: Option<u64>,
    /// The bytes of the conversation when masking was last considered: the next look waits for it
    /// to grow by a batch, so that a conversation that cannot be masked is not walked at each call.
    mask_checked_at: u64,
    /// The bytes of the conversation when a compaction was last tried, done or failed, for the
    /// same reason: a window too small for its own summary, or a model that cannot write one,
    /// costs one attempt, not one at each call.
    compacted_at: Option<u64>,
    /// The provider compacts the conversation on its own side, at the threshold of the window:
    /// the session only steps in later, as the net under it.
    server_compaction: bool,
}

impl ContextBudget {
    /// The budget of a session on `model`, whose provider declares a window of `max_context` tokens.
    pub(crate) fn new(model: &str, max_context: u64) -> Self {
        Self {
            window: ContextWindow::new(model, max_context),
            rewrite: RewritePolicy::of(model),
            meter: ContextMeter::default(),
            fixed_bytes: None,
            mask_checked_at: 0,
            compacted_at: None,
            server_compaction: false,
        }
    }

    /// With the compaction of the provider, where it has one.
    #[must_use]
    pub(crate) fn with_server_compaction(mut self, available: bool) -> Self {
        self.server_compaction = available;
        self
    }

    /// Whether the provider compacts on its own side: what its requests ask, and what a
    /// compaction of the session asks it first.
    pub(crate) fn server_compaction(&self) -> bool {
        self.server_compaction
    }

    /// The provider turned its compaction down: the session summarizes by itself from now on.
    pub(crate) fn server_compaction_declined(&mut self) {
        self.server_compaction = false;
    }

    /// What a request asks of the provider's compaction: the threshold of the window, where the
    /// cost model of the session will put its own.
    pub(crate) fn compaction(&self) -> Compaction {
        match self.server_compaction {
            true => Compaction::Threshold(self.window.compact_at()),
            false => Compaction::Off,
        }
    }

    /// Where the session compacts by itself: at the threshold, or half way from it to the window
    /// when the provider compacts at the threshold and has not.
    fn compact_threshold(&self) -> u64 {
        let at = self.window.compact_at();
        match self.server_compaction {
            true => at + self.window.size().saturating_sub(at) / 2,
            false => at,
        }
    }

    /// A call counted the conversation: `usage` is what it consumed, and the conversation is
    /// `history_bytes` bytes now that its answer is in. A provider that reports no input tokens
    /// has not counted anything: the estimate from the bytes stays.
    pub(crate) fn observe(&mut self, usage: &Usage, history_bytes: u64) {
        if usage.context_tokens() == 0 {
            return;
        }
        self.meter
            .observe(usage.context_tokens() + usage.output_tokens, history_bytes);
    }

    /// The window of the model, in tokens.
    pub(crate) fn window_tokens(&self) -> u64 {
        self.window.size()
    }

    fn tokens(&mut self, history_bytes: u64, system: &str, specs: &[ToolSpec]) -> u64 {
        // Far below where the session acts, the system prompt and the tools do not decide
        // anything: they are not measured, and the first call counts the whole request.
        let far = self.window.mask_at() / 2;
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
    /// the least that masking must free.
    fn batch_bytes(&self) -> u64 {
        self.window.batch() * BYTES_PER_TOKEN
    }

    /// How many of the last messages a manual compaction keeps: none where the model may not be
    /// rewritten in part.
    fn kept_tail(&self, history: &History) -> usize {
        match self.rewrite.allows_kept_tail() {
            true => history.kept_tail(self.batch_bytes()),
            false => 0,
        }
    }

    fn wants_masking(&self, tokens: u64, history_bytes: u64) -> bool {
        self.rewrite.allows_masking()
            && tokens >= self.window.mask_at()
            && history_bytes >= self.mask_checked_at.saturating_add(self.batch_bytes())
    }

    fn wants_compaction(&self, tokens: u64, history_bytes: u64) -> bool {
        tokens >= self.compact_threshold()
            && self
                .compacted_at
                .is_none_or(|at| history_bytes >= at.saturating_add(self.batch_bytes()))
    }

    /// Whether `tokens` still fit the window: a compaction that failed ends the turn only when
    /// they do not.
    fn fits(&self, tokens: u64) -> bool {
        tokens < self.window.size()
    }

    /// Masking was considered with the conversation at `history_bytes`.
    fn mask_checked(&mut self, history_bytes: u64) {
        self.mask_checked_at = history_bytes;
    }

    /// Whether masking that frees `freed_bytes` is worth rewriting the conversation for.
    fn worth_masking(&self, freed_bytes: u64) -> bool {
        freed_bytes >= self.batch_bytes()
    }

    /// Masking freed `freed_bytes` bytes, and the conversation is `history_bytes` bytes now. What
    /// the last call counted still describes the rest of it.
    fn masked(&mut self, freed_bytes: u64, history_bytes: u64) {
        self.meter.shrunk(freed_bytes);
        self.mask_checked_at = history_bytes;
    }

    /// The conversation was replaced by a summary and is `history_bytes` bytes now; what was
    /// counted of it no longer holds.
    fn compacted(&mut self, history_bytes: u64) {
        self.meter.forget();
        self.mask_checked_at = history_bytes;
        self.compacted_at = Some(history_bytes);
    }

    /// A compaction of the automatic kind failed with the conversation at `history_bytes`: it is
    /// not tried again before the conversation has grown by a batch.
    fn compaction_failed(&mut self, history_bytes: u64) {
        self.compacted_at = Some(history_bytes);
    }
}

impl Session {
    /// Brings the conversation under the threshold before a model call: masks the old tool
    /// outputs when that is worth it, then compacts if it is still over.
    ///
    /// Returns the usage of the summary request, if one was made, or the `Error` that ends the
    /// turn: a compaction that failed while the conversation still fits the window does not end
    /// it, the host is told and the call goes on.
    pub(crate) async fn make_room(&mut self) -> Result<Result<Usage, Event>, Closed> {
        self.mask_old_outputs().await;
        let tokens = self.tokens();
        if !self.budget.wants_compaction(tokens, self.history.bytes()) {
            return Ok(Ok(Usage::default()));
        }
        match self.compact(CompactTrigger::Auto, None).await? {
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

    /// Replaces the conversation by a summary the model writes of it, and the recent turns when
    /// the trigger is manual. The request replays the conversation as the last one sent it, then
    /// asks for the summary: with the same model, system, tools and cache key, it reads the
    /// prefix the session has already paid for from the cache.
    ///
    /// Where the provider compacts on its own side and no `instructions` ask for another summary,
    /// it does: the reasoning of the model survives its compaction, and a summary of the session
    /// would drop it. The session writes the summary itself when the provider cannot or will not.
    ///
    /// Returns `Compacted`, or the `Error` that says why not, the history unchanged.
    pub(crate) async fn compact(
        &mut self,
        trigger: CompactTrigger,
        instructions: Option<String>,
    ) -> Result<Event, Closed> {
        if self.history.len() < 2 {
            return Ok(self.error(ErrorKind::InvalidRequest, NOT_ENOUGH_MESSAGES.into()));
        }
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
                    return self.commit(edit, trigger, tokens_before, usage).await;
                }
                Served::Failed(error) => return Ok(error),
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
            Err(error) => return Ok(error),
        };

        let edit = ContextEdit::Compact {
            summary: summary.into_text(),
            kept,
            trigger,
            tokens_before,
            tokens_after: 0,
        };
        self.commit(edit, trigger, tokens_before, usage).await
    }

    /// Applies the compaction `edit` to the history, journals it and tells the host. `usage` is
    /// what the call that made it consumed.
    async fn commit(
        &mut self,
        edit: ContextEdit,
        trigger: CompactTrigger,
        tokens_before: u64,
        usage: Usage,
    ) -> Result<Event, Closed> {
        self.history.apply(&edit);
        self.cache.edited();
        self.budget.compacted(self.history.bytes());
        let tokens_after = self.tokens();
        self.journal_edit(&edit.leaving(tokens_after)).await;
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
        self.commit(edit, CompactTrigger::Auto, tokens_before, Usage::default())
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
                        .filter(ContentBlock::is_compaction)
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
            Err(error) => Served::Failed(self.error(error.kind, error.message)),
        })
    }

    /// The request of a call of the session over `messages`.
    pub(crate) fn request(&self, messages: Transcript, compaction: Compaction) -> Request {
        Request {
            model: self.model.clone(),
            system: self.system.clone(),
            messages,
            tools: self.specs.clone(),
            max_tokens: MAX_TOKENS,
            effort: self.effort,
            // One conversation is one cache key: its calls share their prefix.
            cache_key: Some(self.id.0.clone()),
            frozen_head: self.frozen_head,
            compaction,
            prewarm: false,
        }
    }

    /// Streams `request` to its end, telling the host of the account moves on the way.
    async fn collect(
        &mut self,
        request: Request,
    ) -> Result<Result<(Message, Usage, StopReason), ProviderError>, Closed> {
        let mut stream = self.provider.stream(request);
        let mut reply = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(StreamEvent::AccountSwitch(switch)) => self.switched(switch).await?,
                Ok(StreamEvent::CacheMiss(miss)) => self.cache.diagnosed(miss),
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
        let asked = Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: summary_request(instructions, kept > 0),
            }],
        };
        let request = self.request(self.history.request_after(asked), Compaction::Off);
        let (message, usage, stop_reason) = match self.collect(request).await? {
            Ok(reply) => reply,
            Err(error) => return Ok(Err(self.error(error.kind, error.message))),
        };
        self.cache_call(&usage).await?;
        let text = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let cut_short = matches!(stop_reason, StopReason::MaxTokens | StopReason::ToolUse);
        Ok(match Summary::from_reply(&text, cut_short) {
            Some(summary) => Ok((summary, usage)),
            None => Err(self.error(
                ErrorKind::InvalidRequest,
                match cut_short {
                    true => "the summary the model wrote was cut short",
                    false => "the model wrote no summary to compact with",
                }
                .into(),
            )),
        })
    }

    /// Masks the tool outputs before the last few, once the conversation is at the masking size
    /// and that frees a batch.
    async fn mask_old_outputs(&mut self) {
        let tokens = self.tokens();
        let bytes = self.history.bytes();
        if !self.budget.wants_masking(tokens, bytes) {
            return;
        }
        self.budget.mask_checked(bytes);
        let Some(plan) = self.history.mask_plan() else {
            return;
        };
        if !self.budget.worth_masking(plan.freed) {
            return;
        }
        let edit = ContextEdit::Mask { upto: plan.upto };
        self.history.apply(&edit);
        self.cache.edited();
        self.budget.masked(plan.freed, self.history.bytes());
        self.journal_edit(&edit).await;
    }

    fn tokens(&mut self) -> u64 {
        self.budget
            .tokens(self.history.bytes(), &self.system, &self.specs)
    }

    async fn journal_edit(&self, edit: &ContextEdit) {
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
    use super::*;

    fn budget() -> ContextBudget {
        // 10 000 tokens: compaction at 8 000, masking at 5 000, a batch of 800 tokens.
        ContextBudget::new("ollama/test", 10_000)
    }

    fn usage(input_tokens: u64) -> Usage {
        Usage {
            input_tokens,
            output_tokens: 10,
            ..Usage::default()
        }
    }

    #[test]
    fn a_call_that_counted_nothing_leaves_the_estimate_on_the_bytes() {
        let mut budget = budget();
        budget.observe(&usage(0), 40_000);
        assert_eq!(budget.tokens(40_000, "", &[]), 10_000);

        budget.observe(&usage(9_000), 40_000);
        assert_eq!(budget.tokens(40_000, "", &[]), 9_010);
        budget.observe(&usage(0), 44_000);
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
        assert!(budget.wants_compaction(8_000, 32_000));
        budget.compaction_failed(32_000);
        assert!(!budget.wants_compaction(8_100, 32_400));
        assert!(budget.wants_compaction(8_900, 35_200));

        budget.compacted(5_000);
        assert!(!budget.wants_compaction(8_000, 5_100));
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
        assert!(allowed.wants_masking(5_000, 20_000));

        for model in [
            "claude-fable-5-1",
            "claude-mythos-5-2",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "gpt-5.6",
        ] {
            let forbidden = ContextBudget::new(model, 10_000);
            assert_eq!(forbidden.kept_tail(&history), 0, "{model}");
            assert!(!forbidden.wants_masking(9_999, u64::MAX / 2), "{model}");
            assert!(forbidden.wants_compaction(9_999, 40_000), "{model}");
        }
    }

    fn text(role: Role, text: &str) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    #[test]
    fn masking_is_looked_at_again_after_a_batch() {
        let mut budget = budget();
        assert!(!budget.wants_masking(4_999, 20_000));
        assert!(budget.wants_masking(5_000, 20_000));
        budget.mask_checked(20_000);
        assert!(!budget.wants_masking(5_000, 21_000));
        assert!(budget.wants_masking(5_000, 23_200));
        assert!(!budget.worth_masking(3_199) && budget.worth_masking(3_200));
    }
}

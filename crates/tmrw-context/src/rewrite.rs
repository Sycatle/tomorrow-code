//! What the client may rewrite of the conversation a model has seen (ADR 0018).
//!
//! A model that keeps its reasoning from turn to turn (the Anthropic ones that return signed
//! blocks, and OpenAI) is bound to the prefix that reasoning was written on: a request whose
//! earlier messages changed makes the API refuse it, hand the model stale blocks, or drop the
//! reasoning. For those, the conversation only grows, or is replaced whole by a summary.

use tmrw_provider::ClaudeModel;

use crate::Family;

/// Whether the client rewrites what the model has already read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewritePolicy {
    /// Old tool outputs are masked and a compaction keeps the recent turns as they were.
    Allowed,
    /// The conversation is never rewritten in part: no masking, and a compaction keeps no turn,
    /// whoever asks for it. What a journal holds from before is replayed as it was.
    Forbidden,
}

impl RewritePolicy {
    /// The policy of a model, by name.
    pub fn of(model: &str) -> Self {
        let preserves_thinking =
            ClaudeModel::parse(model).is_some_and(|model| model.preserves_thinking());
        match preserves_thinking || Family::of(model) == Family::Gpt {
            true => Self::Forbidden,
            false => Self::Allowed,
        }
    }

    /// Whether the old tool outputs may be replaced by a stub.
    pub fn allows_masking(self) -> bool {
        self == Self::Allowed
    }

    /// Whether a compaction may keep the last turns beside the summary.
    pub fn allows_kept_tail(self) -> bool {
        self == Self::Allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_models_that_preserve_their_reasoning_and_openai_are_never_rewritten() {
        for model in [
            "claude-fable-5-1",
            "claude-fable-5-2",
            "claude-mythos-5-1",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "openrouter/anthropic/claude-sonnet-5.5",
            "gpt-5.5",
            "gpt-5.6",
            "codex-mini-latest",
            "o3",
            "openrouter/openai/gpt-5",
        ] {
            let policy = RewritePolicy::of(model);
            assert_eq!(policy, RewritePolicy::Forbidden, "{model}");
            assert!(
                !policy.allows_masking() && !policy.allows_kept_tail(),
                "{model}"
            );
        }
    }

    #[test]
    fn the_other_models_may_be_rewritten() {
        for model in [
            "claude-opus-4-8",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "unknown-model",
            "gemini-3.1-pro",
            "gemini-2.5-flash",
            "ollama/qwen3:8b",
            "deepseek/deepseek-chat",
            "test-model",
        ] {
            let policy = RewritePolicy::of(model);
            assert_eq!(policy, RewritePolicy::Allowed, "{model}");
            assert!(
                policy.allows_masking() && policy.allows_kept_tail(),
                "{model}"
            );
        }
    }
}

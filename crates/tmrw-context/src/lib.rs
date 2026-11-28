//! Context projection and system prompt assembly (core, family layers, per-model table, step
//! guidance), canonical prefix, cache breakpoints and TTL, masking, compaction (ADR 0007, 0015).
//!
//! The model-family profile (ADR 0016) lives here: what depends on the family of a model and not
//! on the provider that serves it. The provider declares what the API can do (`Capabilities`);
//! the profile says how the family is best driven.

use tmrw_provider::{Effort, OPENAI, route};

/// A model family: models of one family share a prompt, an edit format and an effort scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Claude,
    Gpt,
}

impl Family {
    /// The family a model name belongs to; a name nothing recognizes is Claude's, the default.
    pub fn of(model: &str) -> Self {
        Self::served_by(route(model))
    }

    /// The family of the models a provider serves.
    pub fn served_by(provider: &str) -> Self {
        match provider == OPENAI {
            true => Self::Gpt,
            false => Self::Claude,
        }
    }
}

/// How the model edits files: the tools it is given for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditFormat {
    /// `Edit` (exact string replacement) and `Write`, Claude Code's.
    EditWrite,
    /// `apply_patch`, the patch format the GPT models are trained on.
    ApplyPatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub family: Family,
    /// Appended to the base system prompt; empty when the base already suits the family.
    pub system_layer: &'static str,
    pub edit_format: EditFormat,
    /// The effort used when the user asks for none.
    pub effort: Option<Effort>,
    /// The small model `WebFetch` reads a page with; `None` uses the model of the session.
    pub fetch_model: Option<&'static str>,
}

const GPT_LAYER: &str = "Keep going until the task is done: do not stop at a plan, and do not ask \
before acting when you can find the answer in the code. Read before you edit. Edit files with the \
apply_patch tool, not with shell commands that rewrite them. Search with the Grep and Glob tools \
and read only what you need. Do not repeat a command that already gave you the answer. When you \
are done, say what changed in a few lines.";

pub fn profile(model: &str) -> Profile {
    profile_of(Family::of(model))
}

pub fn profile_of(family: Family) -> Profile {
    match family {
        Family::Claude => Profile {
            family: Family::Claude,
            system_layer: "",
            edit_format: EditFormat::EditWrite,
            effort: None,
            fetch_model: Some("claude-haiku-4-5"),
        },
        Family::Gpt => Profile {
            family: Family::Gpt,
            system_layer: GPT_LAYER,
            edit_format: EditFormat::ApplyPatch,
            effort: Some(Effort::Medium),
            fetch_model: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_family_follows_the_name_of_the_model() {
        for model in ["gpt-5.5", "gpt-5-codex", "o3", "codex-mini-latest"] {
            assert_eq!(Family::of(model), Family::Gpt, "{model}");
        }
        for model in ["claude-sonnet-4-5", "claude-opus-4-5", "unknown-model"] {
            assert_eq!(Family::of(model), Family::Claude, "{model}");
        }
    }

    #[test]
    fn gpt_edits_with_patches_and_reasons_at_medium_by_default() {
        let gpt = profile("gpt-5.5");
        assert_eq!(gpt.edit_format, EditFormat::ApplyPatch);
        assert_eq!(gpt.effort, Some(Effort::Medium));
        assert!(gpt.system_layer.contains("apply_patch"));
        assert_eq!(gpt.fetch_model, None);

        let claude = profile("claude-sonnet-4-5");
        assert_eq!(claude.edit_format, EditFormat::EditWrite);
        assert_eq!(claude.effort, None);
        assert!(claude.system_layer.is_empty());
        assert_eq!(claude.fetch_model, Some("claude-haiku-4-5"));
    }
}

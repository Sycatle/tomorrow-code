//! Context projection and system prompt assembly (core, family layers, per-model table, step
//! guidance), canonical prefix, cache breakpoints and TTL, masking, compaction (ADR 0007, 0015).
//!
//! The model-family profile (ADR 0016) lives here: what depends on the family of a model and not
//! on the provider that serves it. The provider declares what the API can do (`Capabilities`);
//! the profile says how the family is best driven.

use tmrw_provider::{COMPAT, Effort, GEMINI, OPENAI, is_local_endpoint, route, split_endpoint};

/// A model family: models of one family share a prompt, an edit format and an effort scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Claude,
    Gpt,
    Gemini,
    /// A model served by a local server (Ollama, LM Studio): small, slow, with a short context.
    Local,
    /// A model nothing is known of, served through an OpenAI-compatible endpoint.
    Generic,
}

impl Family {
    /// The family a model name belongs to. A name no provider recognizes goes to Anthropic, so
    /// it is Claude's, the default; `endpoint/model` is the family of the model, unless the
    /// endpoint is local.
    pub fn of(model: &str) -> Self {
        let provider = route(model);
        if provider != COMPAT {
            return Self::served_by(provider);
        }
        let Some((endpoint, name)) = split_endpoint(model) else {
            return Self::Generic;
        };
        if is_local_endpoint(endpoint) {
            return Self::Local;
        }
        // OpenRouter and the like serve other makers' models under their own names.
        let name = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
        match route(&name) {
            provider if provider == OPENAI => Self::Gpt,
            provider if provider == GEMINI => Self::Gemini,
            _ if name.starts_with("claude-") => Self::Claude,
            _ => Self::Generic,
        }
    }

    /// The family of the models a provider serves.
    pub fn served_by(provider: &str) -> Self {
        match provider {
            OPENAI => Self::Gpt,
            GEMINI => Self::Gemini,
            COMPAT => Self::Generic,
            _ => Self::Claude,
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

/// The tools a model is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolSet {
    Full,
    /// Read, Grep, Glob, Bash and the edit tools: what a small model can choose among without
    /// calling the wrong one.
    Core,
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
    pub tools: ToolSet,
}

const GPT_LAYER: &str = "Keep going until the task is done: do not stop at a plan, and do not ask \
before acting when you can find the answer in the code. Read before you edit. Edit files with the \
apply_patch tool, not with shell commands that rewrite them. Search with the Grep and Glob tools \
and read only what you need. Do not repeat a command that already gave you the answer. When you \
are done, say what changed in a few lines.";

const GEMINI_LAYER: &str = "Read a file before you edit it, and edit it with the Edit tool. Call \
independent tools in the same turn instead of one after the other. Search with the Grep and Glob \
tools and read only what you need. Keep going until the task is done, then say what changed in a \
few lines.";

/// Short on purpose: a small model follows a few plain rules better than a long manual, and its
/// context is small.
const LOCAL_LAYER: &str = "Work in small steps. Call one tool at a time, and give its arguments as \
valid JSON that matches the tool's schema. Read a file before you edit it. Search with Grep and \
Glob, read only what you need. Answer in a few short lines.";

const GENERIC_LAYER: &str = "Read a file before you edit it. Give tool arguments as valid JSON \
that matches the tool's schema. Keep going until the task is done, then say what changed in a \
few lines.";

pub fn profile(model: &str) -> Profile {
    let profile = profile_of(Family::of(model));
    // A model behind an endpoint is reached through that endpoint only: the small model of its
    // family is not.
    match route(model) == COMPAT {
        true => Profile {
            fetch_model: None,
            ..profile
        },
        false => profile,
    }
}

pub fn profile_of(family: Family) -> Profile {
    match family {
        Family::Claude => Profile {
            family: Family::Claude,
            system_layer: "",
            edit_format: EditFormat::EditWrite,
            effort: None,
            fetch_model: Some("claude-haiku-4-5"),
            tools: ToolSet::Full,
        },
        Family::Gpt => Profile {
            family: Family::Gpt,
            system_layer: GPT_LAYER,
            edit_format: EditFormat::ApplyPatch,
            effort: Some(Effort::Medium),
            fetch_model: None,
            tools: ToolSet::Full,
        },
        Family::Gemini => Profile {
            family: Family::Gemini,
            system_layer: GEMINI_LAYER,
            edit_format: EditFormat::EditWrite,
            effort: None,
            fetch_model: Some("gemini-2.5-flash"),
            tools: ToolSet::Full,
        },
        Family::Local => Profile {
            family: Family::Local,
            system_layer: LOCAL_LAYER,
            edit_format: EditFormat::EditWrite,
            effort: None,
            fetch_model: None,
            tools: ToolSet::Core,
        },
        Family::Generic => Profile {
            family: Family::Generic,
            system_layer: GENERIC_LAYER,
            edit_format: EditFormat::EditWrite,
            effort: None,
            fetch_model: None,
            tools: ToolSet::Full,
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
        for model in ["gemini-2.5-flash", "models/gemini-3-pro-preview"] {
            assert_eq!(Family::of(model), Family::Gemini, "{model}");
        }
    }

    #[test]
    fn an_endpoint_model_is_local_or_of_the_family_it_names_or_generic() {
        for model in [
            "ollama/qwen2.5-coder:7b",
            "lmstudio/llama-3.1-8b",
            "ollama/gpt-oss:20b",
        ] {
            assert_eq!(Family::of(model), Family::Local, "{model}");
        }
        assert_eq!(Family::of("openrouter/openai/gpt-5"), Family::Gpt);
        assert_eq!(
            Family::of("openrouter/google/gemini-2.5-pro"),
            Family::Gemini
        );
        assert_eq!(
            Family::of("openrouter/anthropic/claude-sonnet-4.5"),
            Family::Claude
        );
        for model in [
            "deepseek/deepseek-chat",
            "mistral/mistral-large-2411",
            "vllm/whatever",
        ] {
            assert_eq!(Family::of(model), Family::Generic, "{model}");
        }
    }

    #[test]
    fn a_local_model_gets_a_short_prompt_and_the_core_tools_and_any_other_the_full_set() {
        let local = profile("ollama/qwen3:8b");
        assert_eq!(local.tools, ToolSet::Core);
        assert_eq!(local.edit_format, EditFormat::EditWrite);
        assert!(local.system_layer.len() < 400);
        assert_eq!(profile("deepseek/deepseek-chat").tools, ToolSet::Full);
        let gemini = profile("gemini-2.5-pro");
        assert_eq!(gemini.tools, ToolSet::Full);
        assert_eq!(gemini.edit_format, EditFormat::EditWrite);
        assert_eq!(gemini.fetch_model, Some("gemini-2.5-flash"));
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

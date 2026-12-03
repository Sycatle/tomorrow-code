//! The model-family profile (ADR 0016): what depends on the family of a model and not on the
//! provider that serves it. The provider declares what the API can do (`Capabilities`); the
//! profile says how the family is best driven: the prompt layer, the edit format, the default
//! effort, the small model `WebFetch` reads with and the tools.
//!
//! The rest of the context work of ADR 0007 and 0015 lives elsewhere: the system prompt is
//! assembled by the headless run in `tmrw` (`headless/mod.rs`, which appends the layer of the
//! profile) and the cache breakpoints are placed by the adapters of `tmrw-provider`. The texts of
//! the compaction and of the masking, the [`RewritePolicy`] that says where they may run, the
//! window that says where ([`ContextWindow`]), the prices ([`Prices`]) and the cost model that
//! weighs them ([`CostModel`]) and the budget of a tool result ([`ToolOutputBudget`]) live here;
//! the session that applies them is in `tmrw-core`.

mod changes;
mod compaction;
mod cost;
mod dream;
mod environment;
mod instructions;
mod memory;
mod nested;
mod output_style;
mod policy;
mod prices;
mod relay;
mod rewrite;
mod role;
mod tool_output;
mod window;

pub use changes::Changes;
pub use dream::{Dream, EXTRACT_EVERY};
pub use environment::{Environment, GitHead, Surroundings};
pub use instructions::{Instructions, Loaded, MAX_IMPORT_DEPTH, Sources, managed_dir};
pub use memory::{AgentMemory, AutoMemory, INDEX};
pub use nested::{AddedRules, LazyLoad, Nested};
pub use output_style::{
    DEFAULT_STYLE, OutputStyle, OutputStyles, PluginStyles, StyleFolders, StyleTeller,
};
use tmrw_provider::{ANTHROPIC, Effort, GEMINI, OPENAI, is_local_endpoint, route, split_endpoint};

/// The small model `WebFetch` reads a page with on Anthropic.
const CLAUDE_FETCH_MODEL: &str = "claude-haiku-4-5";
/// The small model `WebFetch` reads a page with on Gemini.
const GEMINI_FETCH_MODEL: &str = "gemini-2.5-flash";

pub use compaction::{
    Summary, continuation, masked_output, shorter_summary_request, summary_request,
    superseded_output,
};
pub use cost::{
    Action, Candidate, CostInputs, CostModel, CostParams, Decision, Reason, TailInputs, Waiting,
};
pub use policy::{Autocompact, CacheTtls, ContextPolicy, RelayPolicy};
pub use prices::{PRICES_DATE, PriceOverride, Prices};
pub use relay::{GapLaw, Phase, Ping, Preparation, Recourse, RelayInputs, RelayPlanner, Return};
pub use rewrite::RewritePolicy;
pub use role::AgentRole;
pub use tool_output::{Bounded, Cut, MIN_TOKENS, ToolOutputBudget};
pub use window::{BYTES_PER_TOKEN, ContextMeter, ContextWindow, HARD_PERCENT, QUALITY_TOKENS};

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
        let Some((endpoint, name)) = split_endpoint(model) else {
            return Self::served_by(route(model));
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

    /// The family of the models a provider serves; a provider this crate does not know serves
    /// models nothing is known of.
    pub fn served_by(provider: &str) -> Self {
        match provider {
            ANTHROPIC => Self::Claude,
            OPENAI => Self::Gpt,
            GEMINI => Self::Gemini,
            _ => Self::Generic,
        }
    }

    /// Its name in the version of a prompt: `claude`, `gpt`, `gemini`, `local`, `generic`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Gpt => "gpt",
            Self::Gemini => "gemini",
            Self::Local => "local",
            Self::Generic => "generic",
        }
    }

    /// How this family is driven.
    pub fn profile(self) -> Profile {
        match self {
            Self::Claude => Profile {
                family: self,
                system_layer: "",
                edit_format: EditFormat::EditWrite,
                effort: None,
                fetch_model: Some(CLAUDE_FETCH_MODEL),
                tools: ToolSet::Full,
            },
            Self::Gpt => Profile {
                family: self,
                system_layer: GPT_LAYER,
                edit_format: EditFormat::ApplyPatch,
                effort: Some(Effort::Medium),
                fetch_model: None,
                tools: ToolSet::Full,
            },
            Self::Gemini => Profile {
                family: self,
                system_layer: GEMINI_LAYER,
                edit_format: EditFormat::EditWrite,
                effort: None,
                fetch_model: Some(GEMINI_FETCH_MODEL),
                tools: ToolSet::Full,
            },
            Self::Local => Profile {
                family: self,
                system_layer: LOCAL_LAYER,
                edit_format: EditFormat::EditWrite,
                effort: None,
                fetch_model: None,
                tools: ToolSet::Core,
            },
            Self::Generic => Profile {
                family: self,
                system_layer: GENERIC_LAYER,
                edit_format: EditFormat::EditWrite,
                effort: None,
                fetch_model: None,
                tools: ToolSet::Full,
            },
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

/// How a family of models is driven. Only [`Family::profile`] builds one, so the parts of a
/// profile always agree with its family; [`Profile::behind_endpoint`] is the one adjustment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    family: Family,
    system_layer: &'static str,
    edit_format: EditFormat,
    effort: Option<Effort>,
    fetch_model: Option<&'static str>,
    tools: ToolSet,
}

impl Profile {
    /// The profile of a model, by name.
    pub fn of(model: &str) -> Self {
        let profile = Family::of(model).profile().tuned_for(model);
        match split_endpoint(model) {
            Some(_) => profile.behind_endpoint(),
            None => profile,
        }
    }

    /// The profile with the layer the table of models gives `model`, when it has a line there.
    pub fn tuned_for(self, model: &str) -> Self {
        let name = model.to_ascii_lowercase();
        match MODEL_LAYERS
            .iter()
            .find(|(family, part, _)| *family == self.family && name.contains(part))
        {
            Some((_, _, layer)) => Self {
                system_layer: layer,
                ..self
            },
            None => self,
        }
    }

    /// The profile of a model reached through an endpoint only: the small model of its family
    /// is not reachable there, so `WebFetch` reads with the model of the session.
    pub fn behind_endpoint(self) -> Self {
        Self {
            fetch_model: None,
            ..self
        }
    }

    pub fn family(&self) -> Family {
        self.family
    }

    /// Appended to the base system prompt; empty when the base already suits the family.
    pub fn system_layer(&self) -> &'static str {
        self.system_layer
    }

    pub fn edit_format(&self) -> EditFormat {
        self.edit_format
    }

    /// The effort used when the user asks for none.
    pub fn effort(&self) -> Option<Effort> {
        self.effort
    }

    /// The small model `WebFetch` reads a page with; `None` uses the model of the session.
    pub fn fetch_model(&self) -> Option<&'static str> {
        self.fetch_model
    }

    pub fn tools(&self) -> ToolSet {
        self.tools
    }
}

const GPT_LAYER: &str = "Keep going until the task is done: do not stop at a plan, and do not ask \
before acting when you can find the answer in the code. Read before you edit. Edit files with the \
apply_patch tool, not with shell commands that rewrite them. Search with the Grep and Glob tools \
and read only what you need. Do not repeat a command that already gave you the answer. When you \
are done, say what changed in a few lines.";

/// The layers of single models, over their family's: the first line whose part the name holds
/// wins. A line is a whole layer, so that its fingerprint in the journal changes with it.
const MODEL_LAYERS: &[(Family, &str, &str)] = &[
    (
        Family::Gpt,
        "codex",
        "Keep going until the task is done: do not stop at a plan, and do not ask before acting \
when you can find the answer in the code. Read before you edit. Edit files with the apply_patch \
tool, not with shell commands that rewrite them. Search with the Grep and Glob tools and read \
only what you need. Do not repeat a command that already gave you the answer. Do not narrate \
each step: report once, in a few lines, when you are done.",
    ),
    (
        Family::Gemini,
        "flash",
        "Read a file before you edit it, and edit it with the Edit tool. Call independent tools \
in the same turn instead of one after the other. Search with the Grep and Glob tools and read \
only what you need. Keep going until the task is done, then say what changed in a few lines. \
Answer briefly: no preamble, no recap of what the tools showed.",
    ),
];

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
        let local = Profile::of("ollama/qwen3:8b");
        assert_eq!(local.tools(), ToolSet::Core);
        assert_eq!(local.edit_format(), EditFormat::EditWrite);
        assert!(local.system_layer().len() < 400);
        assert_eq!(Profile::of("deepseek/deepseek-chat").tools(), ToolSet::Full);
        let gemini = Profile::of("gemini-2.5-pro");
        assert_eq!(gemini.tools(), ToolSet::Full);
        assert_eq!(gemini.edit_format(), EditFormat::EditWrite);
        assert_eq!(gemini.fetch_model(), Some("gemini-2.5-flash"));
    }

    #[test]
    fn gpt_edits_with_patches_and_reasons_at_medium_by_default() {
        let gpt = Profile::of("gpt-5.5");
        assert_eq!(gpt.edit_format(), EditFormat::ApplyPatch);
        assert_eq!(gpt.effort(), Some(Effort::Medium));
        assert!(gpt.system_layer().contains("apply_patch"));
        assert_eq!(gpt.fetch_model(), None);

        let claude = Profile::of("claude-sonnet-4-5");
        assert_eq!(claude.edit_format(), EditFormat::EditWrite);
        assert_eq!(claude.effort(), None);
        assert!(claude.system_layer().is_empty());
        assert_eq!(claude.fetch_model(), Some("claude-haiku-4-5"));
    }

    #[test]
    fn a_model_behind_an_endpoint_has_no_small_model_to_fetch_with() {
        assert_eq!(
            Profile::of("claude-sonnet-4-5").fetch_model(),
            Family::Claude.profile().fetch_model()
        );
        let routed = Profile::of("openrouter/anthropic/claude-sonnet-4.5");
        assert_eq!(routed.family(), Family::Claude);
        assert_eq!(routed.fetch_model(), None);
        assert_eq!(routed, Family::Claude.profile().behind_endpoint());
        assert_eq!(
            Family::Local.profile().behind_endpoint(),
            Family::Local.profile()
        );
    }

    #[test]
    fn a_provider_is_served_by_its_family_and_an_unknown_one_by_generic() {
        assert_eq!(Family::served_by(ANTHROPIC), Family::Claude);
        assert_eq!(Family::served_by(OPENAI), Family::Gpt);
        assert_eq!(Family::served_by(GEMINI), Family::Gemini);
        assert_eq!(Family::served_by("compat"), Family::Generic);
        assert_eq!(Family::served_by("somewhere-new"), Family::Generic);
    }

    #[test]
    fn the_profile_of_each_family_is_pinned() {
        let claude = Family::Claude.profile();
        assert_eq!(claude.family(), Family::Claude);
        assert_eq!(claude.system_layer(), "");
        assert_eq!(claude.edit_format(), EditFormat::EditWrite);
        assert_eq!(claude.effort(), None);
        assert_eq!(claude.fetch_model(), Some("claude-haiku-4-5"));
        assert_eq!(claude.tools(), ToolSet::Full);

        let gpt = Family::Gpt.profile();
        assert_eq!(gpt.family(), Family::Gpt);
        assert_eq!(
            gpt.system_layer(),
            "Keep going until the task is done: do not stop at a plan, and do not ask \
before acting when you can find the answer in the code. Read before you edit. Edit files with the \
apply_patch tool, not with shell commands that rewrite them. Search with the Grep and Glob tools \
and read only what you need. Do not repeat a command that already gave you the answer. When you \
are done, say what changed in a few lines."
        );
        assert_eq!(gpt.edit_format(), EditFormat::ApplyPatch);
        assert_eq!(gpt.effort(), Some(Effort::Medium));
        assert_eq!(gpt.fetch_model(), None);
        assert_eq!(gpt.tools(), ToolSet::Full);

        let gemini = Family::Gemini.profile();
        assert_eq!(gemini.family(), Family::Gemini);
        assert_eq!(
            gemini.system_layer(),
            "Read a file before you edit it, and edit it with the Edit tool. Call \
independent tools in the same turn instead of one after the other. Search with the Grep and Glob \
tools and read only what you need. Keep going until the task is done, then say what changed in a \
few lines."
        );
        assert_eq!(gemini.edit_format(), EditFormat::EditWrite);
        assert_eq!(gemini.effort(), None);
        assert_eq!(gemini.fetch_model(), Some("gemini-2.5-flash"));
        assert_eq!(gemini.tools(), ToolSet::Full);

        let local = Family::Local.profile();
        assert_eq!(local.family(), Family::Local);
        assert_eq!(
            local.system_layer(),
            "Work in small steps. Call one tool at a time, and give its arguments as \
valid JSON that matches the tool's schema. Read a file before you edit it. Search with Grep and \
Glob, read only what you need. Answer in a few short lines."
        );
        assert_eq!(local.edit_format(), EditFormat::EditWrite);
        assert_eq!(local.effort(), None);
        assert_eq!(local.fetch_model(), None);
        assert_eq!(local.tools(), ToolSet::Core);

        let generic = Family::Generic.profile();
        assert_eq!(generic.family(), Family::Generic);
        assert_eq!(
            generic.system_layer(),
            "Read a file before you edit it. Give tool arguments as valid JSON \
that matches the tool's schema. Keep going until the task is done, then say what changed in a \
few lines."
        );
        assert_eq!(generic.edit_format(), EditFormat::EditWrite);
        assert_eq!(generic.effort(), None);
        assert_eq!(generic.fetch_model(), None);
        assert_eq!(generic.tools(), ToolSet::Full);
    }
}

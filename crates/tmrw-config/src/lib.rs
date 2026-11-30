//! `tmrw.jsonc`, Claude Code surfaces, `opencode.json`, `tomorrow.*` fields (ADR 0005, 0006).

mod config;
mod dirs;
mod jsonc;
mod jsonc_edit;
mod schema;
mod store;

pub use config::{Config, ConfigError, ToolOutputSettings};
pub use dirs::{Dirs, NoHome};
pub use jsonc::to_json as jsonc_to_json;
pub use schema::{Group, Kind, Lang, Localized, Schema, Scope, ScopeKind, Setting, ValueError};
pub use store::{Effective, Origin, SettingsError, SettingsStore};

pub const DEFAULT_MODEL: &str = "claude-sonnet-4-5";

/// `TMRW_MODEL` when set and not empty, else [`DEFAULT_MODEL`]. `--model` overrides both.
pub fn default_model() -> String {
    std::env::var("TMRW_MODEL")
        .ok()
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.into())
}

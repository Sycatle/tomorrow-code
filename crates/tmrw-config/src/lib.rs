//! `tmrw.jsonc`, Claude Code surfaces, `opencode.json`, `tomorrow.*` fields (ADR 0005, 0006).

mod config;
mod dirs;
mod env;
mod jsonc;
mod jsonc_edit;
mod machine;
mod overrides;
mod probe;
mod schema;
mod store;
mod tuning;

pub use config::{
    AutocompactSetting, ChannelSettings, Config, ConfigError, ContextSettings, KeepaliveSettings,
    NotifyMode, PriceSettings, PushSettings, RelaySettings, StagnationSettings, ToolOutputSettings,
    WebSettings, WebhookSettings, managed_dir, project_root,
};
pub use dirs::{Dirs, NoHome};
pub use env::Env;
pub use jsonc::to_json as jsonc_to_json;
pub use jsonc_edit::{Document, EditError};
pub use machine::{Disk, FirstRun, Gpu, Machine, Memory, Report, Role, Section, Tool};
pub use overrides::Overrides;
pub use probe::Probe;
pub use schema::{
    AUTO, Group, Kind, Lang, Localized, Schema, Scope, ScopeKind, Setting, ValueError,
};
pub use store::{Effective, Origin, SettingsError, SettingsStore};
pub use tuning::Tuning;

/// The model of Claude Code's `sonnet` alias, its default outside the Max and Team premium plans.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

/// `TMRW_MODEL` when set and not empty, else [`DEFAULT_MODEL`]. `--model` overrides both.
pub fn default_model() -> String {
    std::env::var("TMRW_MODEL")
        .ok()
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.into())
}

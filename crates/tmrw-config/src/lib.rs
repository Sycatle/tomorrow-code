//! `tmrw.jsonc`, Claude Code surfaces, `opencode.json`, `tomorrow.*` fields (ADR 0005, 0006).

use std::path::PathBuf;

pub const DEFAULT_MODEL: &str = "claude-sonnet-4-5";

/// `TMRW_MODEL` when set and not empty, else [`DEFAULT_MODEL`]. `--model` overrides both.
pub fn default_model() -> String {
    std::env::var("TMRW_MODEL")
        .ok()
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.into())
}

/// `$XDG_DATA_HOME/tmrw`, or `~/.local/share/tmrw`: where the login and the journal live.
pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".local")
                .join("share")
        })
        .join("tmrw")
}

pub fn journal_path() -> PathBuf {
    data_dir().join("journal.db")
}

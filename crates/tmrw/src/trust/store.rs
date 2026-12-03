//! Where the trust of a folder is kept: tmrw's own `~/.config/tmrw/trust.json`, which holds what
//! each trusted folder ran when it was trusted, and Claude Code's `~/.claude.json`, which tmrw
//! reads (`hasTrustDialogAccepted`) and never writes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::{Inventory, Key};

/// What tmrw noted of a folder when it was trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    fingerprint: String,
    runs: BTreeSet<Key>,
}

impl Record {
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The keys of what the folder ran when it was trusted.
    pub fn runs(&self) -> &BTreeSet<Key> {
        &self.runs
    }
}

/// `trust.json`: for each trusted folder, by its path, when it was trusted (`at`, in seconds
/// since the epoch), the fingerprint of what it ran and the keys of those things.
#[derive(Debug, Clone)]
pub struct TrustStore {
    path: PathBuf,
}

impl TrustStore {
    /// `trust.json` in tmrw's directory of settings (`~/.config/tmrw`).
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            path: dir.join("trust.json"),
        }
    }

    fn read(&self) -> Value {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}))
    }

    /// What was noted of `folder`, if it was trusted.
    pub fn record(&self, folder: &Path) -> Option<Record> {
        let entry = self.read().get(folder.to_string_lossy().as_ref())?.clone();
        Some(Record {
            fingerprint: entry.get("fingerprint")?.as_str()?.to_owned(),
            // A key this version cannot read counts as never trusted: the screen asks for it.
            runs: entry
                .get("runs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|key| serde_json::from_value(key.clone()).ok())
                .collect(),
        })
    }

    /// Notes that `folder` is trusted with what it runs now.
    ///
    /// # Errors
    /// The file cannot be written.
    pub fn trust(&self, folder: &Path, inventory: &Inventory) -> Result<(), String> {
        let mut all = self.read();
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        all[folder.to_string_lossy().as_ref()] = json!({
            "at": at,
            "fingerprint": inventory.fingerprint(),
            "runs": inventory.keys(),
        });
        let fail = |error: std::io::Error| format!("cannot write {}: {error}", self.path.display());
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        let text = serde_json::to_string_pretty(&all).map_err(|error| error.to_string())?;
        let partial = self.path.with_extension("json.partial");
        std::fs::write(&partial, text).map_err(fail)?;
        std::fs::rename(&partial, &self.path).map_err(fail)
    }
}

/// Whether Claude Code's `claude_json` (`~/.claude.json`) says that `folder`, or a folder above
/// it, was trusted. Read only: tmrw never writes this file.
pub fn claude_accepted(claude_json: &Path, folder: &Path) -> bool {
    let Some(projects) = std::fs::read_to_string(claude_json)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|root| root.get("projects").cloned())
    else {
        return false;
    };
    folder.ancestors().any(|dir| {
        projects
            .get(dir.to_string_lossy().as_ref())
            .and_then(|project| project.get("hasTrustDialogAccepted"))
            .and_then(Value::as_bool)
            == Some(true)
    })
}

/// Whether the `projects` of tmrw's `settings.json` (Codex's `projects`, `trust_level`) mark
/// `folder`, or a folder above it, as `"trusted"`. Read only.
pub fn project_trusted(settings: &Path, folder: &Path) -> bool {
    let Some(projects) = std::fs::read_to_string(settings)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|root| root.get("projects").cloned())
    else {
        return false;
    };
    folder.ancestors().any(|dir| {
        projects
            .get(dir.to_string_lossy().as_ref())
            .and_then(|project| project.get("trust_level"))
            .and_then(Value::as_str)
            == Some("trusted")
    })
}

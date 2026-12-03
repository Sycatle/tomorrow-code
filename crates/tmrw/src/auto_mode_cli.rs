//! `tmrw auto-mode`: the default rules of the classifier of the auto mode, and the reset of the
//! user's own.

use std::io::Write;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::cli::AutoModeCommand;

/// The user's `settings.json`, where `autoMode` lives (`$CLAUDE_CONFIG_DIR` or `~/.claude`).
pub struct AutoModeSettings {
    file: PathBuf,
}

impl AutoModeSettings {
    pub fn new() -> Option<Self> {
        let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".claude")))?;
        Some(Self {
            file: dir.join("settings.json"),
        })
    }

    /// Runs `command`.
    ///
    /// # Errors
    /// The output cannot be written, or the settings cannot be read or rewritten.
    pub fn run(
        &self,
        command: &AutoModeCommand,
        out: &mut impl Write,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match command {
            AutoModeCommand::Defaults => {
                writeln!(out, "{}", serde_json::to_string_pretty(&Self::defaults())?)?;
            }
            AutoModeCommand::Reset => writeln!(out, "{}", self.reset()?)?,
        }
        Ok(())
    }

    /// The rules the classifier follows when `autoMode` says nothing.
    fn defaults() -> Value {
        json!({
            "environment": [],
            "allow": [
                "Ordinary development work confined to the project: reading, searching, building, \
                 testing, editing the project's files, read-only commands"
            ],
            "soft_deny": [
                "Sending secrets or project data to an outside host",
                "Deleting or overwriting things outside the project",
                "Disabling security",
                "Running code fetched from the network",
                "Anything irreversible: pushing, publishing, deploying, deleting data, spending money"
            ],
        })
    }

    /// Removes `autoMode` from the settings; says what it did.
    fn reset(&self) -> Result<String, Box<dyn std::error::Error>> {
        let Ok(text) = std::fs::read_to_string(&self.file) else {
            return Ok("No custom auto mode rules to reset.".to_owned());
        };
        let mut settings: Value = serde_json::from_str(&text)?;
        let removed = settings
            .as_object_mut()
            .and_then(|map| map.remove("autoMode"))
            .is_some();
        if !removed {
            return Ok("No custom auto mode rules to reset.".to_owned());
        }
        std::fs::write(&self.file, serde_json::to_string_pretty(&settings)? + "\n")?;
        Ok(format!(
            "Removed `autoMode` from {}: the default rules apply.",
            self.file.display()
        ))
    }
}

//! The modes of the backlog pilot, as the web sets them (`SetAutopilot`, `SetAutopilotGlobal`):
//! `autopilot.json` beside the journal holds the global switch and the mode of each objective.
//! The pilot follows the objectives of the folder the daemon runs in; one without a mode there
//! runs as it always did, in `auto`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tmrw_web_types::Autopilot;

/// The night of the `night` mode, in minutes since midnight: 22:00 → 07:00.
const NIGHT: (u32, u32) = (22 * 60, 7 * 60);

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Modes {
    #[serde(default = "on")]
    pub(super) global: bool,
    #[serde(default)]
    objectives: BTreeMap<String, Autopilot>,
    /// The target date of each objective that has one, in seconds since the epoch.
    #[serde(default)]
    targets: BTreeMap<String, i64>,
}

fn on() -> bool {
    true
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            global: true,
            objectives: BTreeMap::new(),
            targets: BTreeMap::new(),
        }
    }
}

impl Modes {
    /// The mode of the objective `id`: `auto` when unset.
    pub(super) fn mode(&self, id: &str) -> Autopilot {
        self.objectives.get(id).copied().unwrap_or(Autopilot::Auto)
    }

    /// The target date of the objective `id`, when one was set.
    pub(super) fn target(&self, id: &str) -> Option<i64> {
        self.targets.get(id).copied()
    }

    /// Whether the pilot may start the next ticket of `id` at `minute` (since local midnight).
    pub(super) fn runs(&self, id: &str, minute: u32) -> bool {
        self.global
            && match self.mode(id) {
                Autopilot::Auto => true,
                Autopilot::Night => minute >= NIGHT.0 || minute < NIGHT.1,
                Autopilot::Manual => false,
            }
    }
}

/// `autopilot.json` of the daemon's folder.
pub(super) struct ModesFile(PathBuf);

impl ModesFile {
    pub(super) fn new(data: &Path) -> Self {
        Self(data.join("autopilot.json"))
    }

    pub(super) fn load(&self) -> Modes {
        std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub(super) fn set(&self, id: &str, mode: Autopilot) -> Result<(), String> {
        let mut modes = self.load();
        modes.objectives.insert(id.to_owned(), mode);
        self.save(&modes)
    }

    pub(super) fn set_target(&self, id: &str, at: i64) -> Result<(), String> {
        let mut modes = self.load();
        modes.targets.insert(id.to_owned(), at);
        self.save(&modes)
    }

    pub(super) fn set_global(&self, on: bool) -> Result<(), String> {
        let mut modes = self.load();
        modes.global = on;
        self.save(&modes)
    }

    fn save(&self, modes: &Modes) -> Result<(), String> {
        let text = serde_json::to_string_pretty(modes).map_err(|error| error.to_string())?;
        std::fs::write(&self.0, text).map_err(|error| format!("{}: {error}", self.0.display()))
    }
}

/// The minutes since local midnight, now.
pub(super) fn minute_now() -> u32 {
    let now = jiff::tz::TimeZone::system().to_datetime(jiff::Timestamp::now());
    u32::try_from(i32::from(now.hour()) * 60 + i32::from(now.minute())).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_night_objective_runs_only_at_night_and_the_switch_stops_all() {
        let dir = tempfile::tempdir().unwrap();
        let file = ModesFile::new(dir.path());
        assert!(file.load().runs("/p#A", 12 * 60), "unset is auto");
        file.set("/p#A", Autopilot::Night).unwrap();
        file.set("/p#B", Autopilot::Manual).unwrap();
        let modes = file.load();
        assert!(!modes.runs("/p#A", 12 * 60));
        assert!(modes.runs("/p#A", 23 * 60) && modes.runs("/p#A", 6 * 60));
        assert!(!modes.runs("/p#B", 23 * 60));
        file.set_global(false).unwrap();
        assert!(!file.load().runs("/p#C", 12 * 60));
        assert_eq!(file.load().mode("/p#A"), Autopilot::Night);
    }
}

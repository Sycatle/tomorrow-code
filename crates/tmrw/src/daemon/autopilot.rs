//! The modes of the backlog pilot, as the web sets them (`SetAutopilot`, `SetAutopilotGlobal`):
//! `autopilot.json` beside the journal holds the global switch and the mode of each objective.
//! The pilot follows the objectives of the projects of the daemon; one without a mode there follows
//! `autopilot.default` of its project: `auto` (`on`, the default) or `manual` (`off`).
//!
//! Migration: a file of an older version (without `version`) only holds the modes the person set
//! through `SetAutopilot`, so they stay as they are (a `manual` chosen by hand stays manual); the
//! objectives it does not name were `manual` by default and now follow `autopilot.default`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tmrw_web_types::Autopilot;

/// The night of the `night` mode, in minutes since midnight: 22:00 → 07:00.
const NIGHT: (u32, u32) = (22 * 60, 7 * 60);

/// The version of `autopilot.json` this daemon writes.
const VERSION: u32 = 2;

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Modes {
    #[serde(default)]
    version: u32,
    #[serde(default = "on")]
    pub(super) global: bool,
    #[serde(default)]
    objectives: BTreeMap<String, Autopilot>,
    /// The target date of each objective that has one, in seconds since the epoch.
    #[serde(default)]
    targets: BTreeMap<String, i64>,
    /// The projects whose pilot the person cut (`false`); one absent goes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    projects: BTreeMap<String, bool>,
    /// The projects whose next item the person asked for (« go »).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    go: BTreeSet<String>,
    /// Why the pilot of a project stopped, as the status line and the web show it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    stops: BTreeMap<String, String>,
}

fn on() -> bool {
    true
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            version: VERSION,
            global: true,
            objectives: BTreeMap::new(),
            targets: BTreeMap::new(),
            projects: BTreeMap::new(),
            go: BTreeSet::new(),
            stops: BTreeMap::new(),
        }
    }
}

impl Modes {
    /// The mode of the objective `id`: the one the person set, else `autopilot.default` of its
    /// project.
    pub(super) fn mode(&self, id: &str) -> Autopilot {
        self.objectives.get(id).copied().unwrap_or_else(|| {
            let project = id.split_once('#').map_or(id, |(project, _)| project);
            default_mode(Path::new(project))
        })
    }

    /// The target date of the objective `id`, when one was set.
    pub(super) fn target(&self, id: &str) -> Option<i64> {
        self.targets.get(id).copied()
    }

    /// Whether the pilot of `project` goes: the switch and the project's own.
    pub(super) fn on(&self, project: &str) -> bool {
        self.global && self.projects.get(project).copied().unwrap_or(true)
    }

    /// Whether the person asked for the next item of `project`.
    pub(super) fn asked(&self, project: &str) -> bool {
        self.go.contains(project)
    }

    /// Why the pilot of `project` stopped, when it did.
    pub(super) fn stop(&self, project: &str) -> Option<&str> {
        self.stops.get(project).map(String::as_str)
    }

    /// Whether the pilot may start the next ticket of `id` at `minute` (since local midnight).
    pub(super) fn runs(&self, id: &str, minute: u32) -> bool {
        let project = id.split_once('#').map_or(id, |(project, _)| project);
        self.on(project)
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

    /// Cuts or restarts the pilot of `project`.
    pub(super) fn set_project(&self, project: &str, on: bool) -> Result<(), String> {
        let mut modes = self.load();
        modes.projects.insert(project.to_owned(), on);
        self.save(&modes)
    }

    /// Asks for the next item of `project` (`true`), or takes the request once served.
    pub(super) fn set_go(&self, project: &str, go: bool) -> Result<(), String> {
        let mut modes = self.load();
        let changed = match go {
            true => modes.go.insert(project.to_owned()),
            false => modes.go.remove(project),
        };
        if changed { self.save(&modes) } else { Ok(()) }
    }

    /// Files why the pilot of `project` stopped, or that it goes on again (`None`).
    pub(super) fn set_stop(&self, project: &str, stop: Option<&str>) -> Result<(), String> {
        let mut modes = self.load();
        match stop {
            Some(reason) => modes.stops.insert(project.to_owned(), reason.to_owned()),
            None => modes.stops.remove(project),
        };
        self.save(&modes)
    }

    fn save(&self, modes: &Modes) -> Result<(), String> {
        let modes = Modes {
            version: VERSION,
            global: modes.global,
            objectives: modes.objectives.clone(),
            targets: modes.targets.clone(),
            projects: modes.projects.clone(),
            go: modes.go.clone(),
            stops: modes.stops.clone(),
        };
        let text = serde_json::to_string_pretty(&modes).map_err(|error| error.to_string())?;
        std::fs::write(&self.0, text).map_err(|error| format!("{}: {error}", self.0.display()))
    }
}

/// The pilot of the project that holds `params.root`, driven from the TUI: `pilot.switch` cuts or
/// restarts it (`on`, else it flips), `pilot.next` asks for its next item. Returns the project and
/// whether its pilot goes, with why it stopped when it did.
pub(super) fn drive(data: &Path, method: &str, params: &Value) -> Result<Value, String> {
    let root = Path::new(params["root"].as_str().unwrap_or_default());
    let project = super::projects::ProjectList::new(data)
        .paths()
        .into_iter()
        .filter(|project| root.starts_with(project))
        .max_by_key(String::len)
        .ok_or("this folder is not a project of the daemon: add it to pilot its backlog")?;
    let file = ModesFile::new(data);
    if method == super::protocol::PILOT_NEXT {
        file.set_go(&project, true)?;
    } else {
        let on = params["on"]
            .as_bool()
            .unwrap_or_else(|| !file.load().on(&project));
        file.set_project(&project, on)?;
    }
    let modes = file.load();
    Ok(json!({
        "project": project,
        "on": modes.on(&project),
        "stop": modes.stop(&project),
    }))
}

/// The mode of an objective of `project` the person did not set: `autopilot.default`.
fn default_mode(project: &Path) -> Autopilot {
    let on = tmrw_config::Dirs::from_env().ok().is_none_or(|dirs| {
        tmrw_config::Config::load(project, dirs.config())
            .autopilot_default()
            .unwrap_or(true)
    });
    if on {
        Autopilot::Auto
    } else {
        Autopilot::Manual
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

    #[test]
    fn an_older_file_keeps_the_chosen_manual_and_the_rest_follows_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let (on, off) = (dir.path().join("on"), dir.path().join("off"));
        for (project, value) in [(&on, "on"), (&off, "off")] {
            std::fs::create_dir_all(project.join(".tmrw")).unwrap();
            std::fs::write(
                project.join(".tmrw/tmrw.jsonc"),
                format!(r#"{{"autopilot": {{"default": "{value}"}}}}"#),
            )
            .unwrap();
        }
        let (on, off) = (on.display().to_string(), off.display().to_string());
        std::fs::write(
            dir.path().join("autopilot.json"),
            format!(r#"{{"global": true, "objectives": {{"{on}#Chosen": "manual"}}}}"#),
        )
        .unwrap();
        let file = ModesFile::new(dir.path());
        let modes = file.load();
        assert_eq!(modes.mode(&format!("{on}#Chosen")), Autopilot::Manual);
        assert_eq!(modes.mode(&format!("{on}#Framed")), Autopilot::Auto);
        assert_eq!(modes.mode(&format!("{off}#Framed")), Autopilot::Manual);
        file.set_global(true).unwrap();
        let text = std::fs::read_to_string(dir.path().join("autopilot.json")).unwrap();
        assert!(text.contains(r#""version": 2"#), "{text}");
        assert_eq!(file.load().mode(&format!("{on}#Chosen")), Autopilot::Manual);
    }
}

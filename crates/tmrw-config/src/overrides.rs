//! What the command line says about `tmrw.jsonc`: `--config key=value`, `--strict-config`,
//! `--ignore-user-config`. One per process, set once at startup, read by the loaders.

use std::path::Path;
use std::sync::OnceLock;

use serde_json::{Map, Value};

use crate::config::{FILE, ProjectFiles, home_from_env, project_root};
use crate::{Schema, jsonc};

static ACTIVE: OnceLock<Overrides> = OnceLock::new();

/// The top levels that `Config` reads and the settings schema does not list.
const OTHER_KEYS: [&str; 8] = [
    "account",
    "endpoints",
    "executors",
    "context",
    "web",
    "router",
    "remote",
    "objectives",
];

/// The interface settings that `--settings` hands to `Config::load`.
const INTERFACE_KEYS: [&str; 3] = ["theme", "keybindings", "statusLine"];

#[derive(Debug, Default)]
pub struct Overrides {
    ignore_user: bool,
    strict: bool,
    values: Map<String, Value>,
}

impl Overrides {
    /// The overrides of `assignments` (`key=value`, the value JSON when it is, else text; a dotted
    /// key sets a nested field).
    ///
    /// # Errors
    /// A message for an assignment without `=` or with an empty key.
    pub fn parse(assignments: &[String], strict: bool, ignore_user: bool) -> Result<Self, String> {
        let mut values = Map::new();
        for assignment in assignments {
            let (key, raw) = assignment
                .split_once('=')
                .filter(|(key, _)| !key.trim().is_empty())
                .ok_or_else(|| format!("--config expects key=value, got `{assignment}`"))?;
            let value = serde_json::from_str(raw.trim())
                .unwrap_or_else(|_| Value::String(raw.trim().to_owned()));
            let mut at = &mut values;
            let mut path = key.trim().split('.').peekable();
            while let Some(part) = path.next() {
                if path.peek().is_none() {
                    at.insert(part.to_owned(), value);
                    break;
                }
                let next = at
                    .entry(part.to_owned())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !next.is_object() {
                    *next = Value::Object(Map::new());
                }
                at = next.as_object_mut().expect("an object was just put");
            }
        }
        Ok(Self {
            ignore_user,
            strict,
            values,
        })
    }

    /// Adds the interface settings of `--settings` (a JSON object): a `--config` assignment wins.
    #[must_use]
    pub fn with_interface_of(mut self, settings: &str) -> Self {
        if let Ok(Value::Object(keys)) = serde_json::from_str(settings) {
            for key in INTERFACE_KEYS {
                if let Some(value) = keys.get(key) {
                    self.values
                        .entry(key.to_owned())
                        .or_insert_with(|| value.clone());
                }
            }
        }
        self
    }

    /// Makes these the overrides of the process, after `--strict-config` has checked the files.
    ///
    /// # Errors
    /// With `--strict-config`, the first key that is not a setting, in the overrides or the files.
    pub fn install(self, cwd: &Path, user_dir: &Path) -> Result<(), String> {
        if self.strict {
            self.check(cwd, user_dir)?;
        }
        let _ = ACTIVE.set(self);
        Ok(())
    }

    fn check(&self, cwd: &Path, user_dir: &Path) -> Result<(), String> {
        let known: Vec<&str> = Schema::builtin()
            .iter()
            .map(|setting| setting.key())
            .chain(OTHER_KEYS)
            .collect();
        let unknown = |keys: &Map<String, Value>, from: &str| {
            keys.keys()
                .find(|key| !known.contains(&key.as_str()))
                .map(|key| format!("{from}: `{key}` is not a setting (--strict-config)"))
        };
        if let Some(error) = unknown(&self.values, "--config") {
            return Err(error);
        }
        let project = ProjectFiles::of(&project_root(cwd, home_from_env().as_deref()));
        let mut files = vec![project.local, project.shared, project.legacy];
        if !self.ignore_user {
            files.push(user_dir.join(FILE));
        }
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            if let Ok(Value::Object(keys)) = serde_json::from_str(&jsonc::to_json(&text))
                && let Some(error) = unknown(&keys, &file.display().to_string())
            {
                return Err(error);
            }
        }
        Ok(())
    }

    /// The overrides in force.
    pub fn active() -> Option<&'static Self> {
        ACTIVE.get()
    }

    pub fn ignores_user(&self) -> bool {
        self.ignore_user
    }

    /// The fields that `--config` sets, over every file.
    pub fn values(&self) -> &Map<String, Value> {
        &self.values
    }
}

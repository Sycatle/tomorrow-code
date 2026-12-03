//! `shell_environment_policy`: which variables of tmrw's environment a Bash command starts with,
//! as Codex's setting of that name. Nothing is removed unless the user's settings carry it.

use std::ffi::OsStr;
use std::sync::OnceLock;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde_json::Value;
use tokio::process::Command;

/// What `inherit: "core"` keeps.
const CORE: [&str; 9] = [
    "HOME", "LOGNAME", "PATH", "SHELL", "USER", "USERNAME", "TMPDIR", "TEMP", "TMP",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inherit {
    All,
    Core,
    None,
}

#[derive(Debug, Clone)]
pub struct EnvPolicy {
    inherit: Inherit,
    /// Without `ignore_default_excludes`, names holding `KEY`, `SECRET` or `TOKEN` are dropped.
    default_excludes: Option<GlobSet>,
    exclude: GlobSet,
    include_only: Option<GlobSet>,
    set: Vec<(String, String)>,
}

fn globs(patterns: &[String]) -> GlobSet {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        if let Ok(glob) = GlobBuilder::new(pattern).case_insensitive(true).build() {
            set.add(glob);
        }
    }
    set.build().unwrap_or_else(|_| GlobSet::empty())
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    Some(
        value?
            .as_array()?
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
    )
}

static PROCESS: OnceLock<EnvPolicy> = OnceLock::new();

impl EnvPolicy {
    /// Makes `self` the policy of the processes tmrw starts besides Bash (hooks); the first
    /// one installed stays.
    pub fn install(self) {
        let _ = PROCESS.set(self);
    }

    /// The installed policy, when there is one.
    pub fn process() -> Option<&'static Self> {
        PROCESS.get()
    }

    /// The policy of a `shell_environment_policy` object, `None` when it is not one.
    pub fn from_settings(block: &Value) -> Option<Self> {
        let block = block.as_object()?;
        let inherit = match block.get("inherit").and_then(Value::as_str) {
            Some("core") => Inherit::Core,
            Some("none") => Inherit::None,
            _ => Inherit::All,
        };
        let keep_defaults = block
            .get("ignore_default_excludes")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let default_excludes = (!keep_defaults).then(|| {
            globs(&[
                "*KEY*".to_owned(),
                "*SECRET*".to_owned(),
                "*TOKEN*".to_owned(),
            ])
        });
        let set = block
            .get("set")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            inherit,
            default_excludes,
            exclude: globs(&strings(block.get("exclude")).unwrap_or_default()),
            include_only: strings(block.get("include_only")).map(|list| globs(&list)),
            set,
        })
    }

    fn drops(&self, name: &str) -> bool {
        let kept = match self.inherit {
            Inherit::All => true,
            Inherit::Core => CORE.contains(&name.to_ascii_uppercase().as_str()),
            Inherit::None => false,
        };
        !kept
            || self
                .default_excludes
                .as_ref()
                .is_some_and(|set| set.is_match(name))
            || self.exclude.is_match(name)
            || self
                .include_only
                .as_ref()
                .is_some_and(|set| !set.is_match(name))
    }

    /// Starts `command` without the variables of the environment the policy drops, and with those
    /// of `set`.
    pub fn apply(&self, command: &mut Command) {
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|name| self.drops(name)) {
                command.env_remove(OsStr::new(&name));
            }
        }
        for (name, value) in &self.set {
            command.env(name, value);
        }
    }
}

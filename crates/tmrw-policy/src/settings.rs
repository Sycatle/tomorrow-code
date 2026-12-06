//! The settings files of Claude Code: where they are, and what one of them adds to a policy.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::boundary::Boundary;
use crate::rule::{Behavior, Rule, Source};
use crate::sandbox::SandboxSettings;

/// What one settings file adds to a policy, validated as a whole: either all of it can be used or
/// none of it.
pub(crate) struct Settings {
    /// The sandbox settings once the file is merged into the ones it was read against.
    pub(crate) sandbox: Option<SandboxSettings>,
    pub(crate) rules: Vec<Rule>,
    /// The rules left out, each as `` permission rule `rule` is ignored: why ``: a repository's
    /// rule that would open a host.
    pub(crate) ignored: Vec<String>,
    pub(crate) directories: Vec<PathBuf>,
    /// `permissions.defaultMode`, by Claude Code's name for it.
    pub(crate) default_mode: Option<&'static str>,
    pub(crate) boundary: Boundary,
    /// The `boundary` rules of tmrw: what only a person lets run, in every mode.
    pub(crate) frontier: Vec<Rule>,
}

/// The modes `permissions.defaultMode` may name.
const MODE_NAMES: [&str; 6] = [
    "default",
    "acceptEdits",
    "plan",
    "auto",
    "dontAsk",
    "bypassPermissions",
];

/// The mode a settings file of `source` sets as the default, by its name: `manual` stands for
/// `default`, as in Claude Code. A file of the project, which a cloned repository brings,
/// cannot start a session in `auto` nor in `bypassPermissions`; an unknown name sets nothing.
fn default_mode(source: Source, value: &Value) -> Option<&'static str> {
    let name = match value.as_str()? {
        "manual" => "default",
        name => name,
    };
    let name = MODE_NAMES.into_iter().find(|known| *known == name)?;
    let from_project = matches!(source, Source::Project | Source::Local);
    (!(from_project && matches!(name, "auto" | "bypassPermissions"))).then_some(name)
}

/// The mode of an `autonomy` level: Prudent is `default`, Équilibré `acceptEdits`, Autonome
/// `bypassPermissions`. The boundary and the irreversible apply at every level.
fn autonomy_mode(source: Source, level: &Value) -> Option<&'static str> {
    let mode = match level.as_str()? {
        "cautious" => "default",
        "balanced" => "acceptEdits",
        "autonomous" => "bypassPermissions",
        _ => return None,
    };
    default_mode(source, &Value::from(mode))
}

impl Settings {
    /// Reads `permissions` and `sandbox` from the content of a settings file. `anchor` is what a
    /// leading `/` in a path rule is relative to: the project directory, or `~/.claude` for the
    /// user settings. `current` is what the policy holds, which the `sandbox` block adds to.
    /// `file`, when the content was read from one, is where its rules say they come from.
    pub(crate) fn parse(
        source: Source,
        anchor: &Path,
        file: Option<&Path>,
        home: Option<&Path>,
        current: &SandboxSettings,
        json: &str,
    ) -> Result<Self, String> {
        let settings = serde_json::from_str::<Value>(json).map_err(|error| error.to_string())?;
        let sandbox = settings
            .get("sandbox")
            .map(|block| current.merged(source, anchor, home, block))
            .transpose()?;
        let mut parsed = Self {
            sandbox,
            rules: Vec::new(),
            ignored: Vec::new(),
            directories: Vec::new(),
            default_mode: None,
            boundary: Boundary::default(),
            frontier: Vec::new(),
        };
        // `autonomy` is a preset of the modes; `permissions.defaultMode` below overrides it.
        parsed.default_mode = settings
            .get("autonomy")
            .and_then(|level| autonomy_mode(source, level));
        if let Some(list) = settings.get("boundary") {
            let texts = list
                .as_array()
                .and_then(|list| list.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
                .ok_or("`boundary` must be a list of strings")?;
            parsed.frontier = texts
                .into_iter()
                .filter_map(|text| Rule::parse(Behavior::Ask, source, anchor.to_path_buf(), text))
                .map(|rule| rule.held_in(file))
                .collect();
        }
        let Some(permissions) = settings.get("permissions") else {
            return Ok(parsed);
        };
        let permissions = permissions
            .as_object()
            .ok_or("`permissions` must be an object")?;
        let permissions = &with_profile(&settings, permissions)?;
        let strings = |key: &str| -> Result<Vec<&str>, String> {
            let Some(list) = permissions.get(key) else {
                return Ok(Vec::new());
            };
            list.as_array()
                .and_then(|list| list.iter().map(Value::as_str).collect())
                .ok_or(format!("`permissions.{key}` must be a list of strings"))
        };
        for (key, behavior) in [
            ("allow", Behavior::Allow),
            ("ask", Behavior::Ask),
            ("deny", Behavior::Deny),
        ] {
            let rules = strings(key)?
                .into_iter()
                .filter_map(|text| Rule::parse(behavior, source, anchor.to_path_buf(), text))
                .map(|rule| rule.held_in(file));
            for rule in rules {
                match rule.opens_hosts() && !source.loosens_sandbox() {
                    true => parsed.ignored.push(format!(
                        "permission rule `{}` is ignored: {} cannot open a host, only the user \
                         settings (~/.claude, ~/.config/tmrw) can",
                        rule.text,
                        source.label()
                    )),
                    false => parsed.rules.push(rule),
                }
            }
        }
        parsed.boundary = Boundary::parse(permissions)?;
        parsed.default_mode = permissions
            .get("defaultMode")
            .and_then(|value| default_mode(source, value))
            .or(parsed.default_mode);
        parsed.directories = strings("additionalDirectories")?
            .into_iter()
            .map(PathBuf::from)
            .collect();
        Ok(parsed)
    }
}

/// `permissions` with the profile `default_permissions` names (from `permissions.profiles`)
/// laid over it: its rule lists add to the ones of `permissions`, its other keys replace them.
fn with_profile(
    settings: &Value,
    permissions: &serde_json::Map<String, Value>,
) -> Result<serde_json::Map<String, Value>, String> {
    let Some(name) = settings.get("default_permissions") else {
        return Ok(permissions.clone());
    };
    let name = name
        .as_str()
        .ok_or("`default_permissions` must be a string")?;
    let profile = permissions
        .get("profiles")
        .and_then(|profiles| profiles.get(name))
        .and_then(Value::as_object)
        .ok_or(format!(
            "`default_permissions` names `{name}`, which `permissions.profiles` does not define"
        ))?;
    let mut merged = permissions.clone();
    for (key, value) in profile {
        match (merged.get_mut(key), value) {
            (Some(Value::Array(held)), Value::Array(more)) => held.extend(more.iter().cloned()),
            _ => {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    Ok(merged)
}

/// The settings a launch reads (`--setting-sources`, `--settings`): the levels kept, and the
/// settings of the command line over them, which count as the user's for trust.
#[derive(Debug, Clone, Default)]
pub struct SettingLayers {
    /// The levels `--setting-sources` leaves out; none without it.
    skipped: Vec<Source>,
    /// `--settings`, its JSONC already turned into JSON.
    flag: Option<(PathBuf, String)>,
    /// `--ignore-rules`: the `.rules` files are not read.
    rules_ignored: bool,
    /// The folder of the group of the project, whose settings come between the user's and the
    /// project's.
    group: Option<PathBuf>,
}

impl SettingLayers {
    /// Reads `--setting-sources` (`user,project,local`, comma-separated) and `--settings` (a JSON
    /// object, or the path of a file that holds one), relative paths from `cwd`.
    ///
    /// # Errors
    /// A message for the user, after Claude Code's: an unknown level, a missing file, JSON that
    /// is no object.
    pub fn parse(
        sources: Option<&str>,
        settings: Option<&str>,
        cwd: &Path,
    ) -> Result<Self, String> {
        let mut skipped = Vec::new();
        if let Some(sources) = sources {
            let mut kept = Vec::new();
            for name in sources
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                kept.push(match name {
                    "user" => Source::User,
                    "project" => Source::Project,
                    "local" => Source::Local,
                    other => {
                        return Err(format!(
                            "Error processing --setting-sources: Invalid setting source: {other}. \
                             Valid options are: user, project, local"
                        ));
                    }
                });
            }
            skipped = [Source::User, Source::Project, Source::Local]
                .into_iter()
                .filter(|source| !kept.contains(source))
                .collect();
        }
        let flag = match settings.map(str::trim) {
            None => None,
            Some(text) if text.starts_with('{') => Some((cwd.to_path_buf(), text.to_owned())),
            Some(path) => {
                let path = cwd.join(path);
                let text = std::fs::read_to_string(&path).map_err(|error| match error.kind() {
                    ErrorKind::NotFound => format!("Settings file not found: {}", path.display()),
                    _ => format!("Error reading settings file {}: {error}", path.display()),
                })?;
                let anchor = path
                    .parent()
                    .map_or_else(|| cwd.to_path_buf(), Path::to_path_buf);
                Some((anchor, tmrw_config::jsonc_to_json(&text)))
            }
        };
        if let Some((_, json)) = &flag
            && !serde_json::from_str::<Value>(json).is_ok_and(|value| value.is_object())
        {
            return Err(
                "Error processing settings: --settings must be a JSON object or the \
                        path of a file that holds one"
                    .into(),
            );
        }
        Ok(Self {
            skipped,
            flag,
            rules_ignored: false,
            group: None,
        })
    }

    /// `--restricted`: no settings file of the user, the project or the local level is read;
    /// the managed ones and `--settings` stay.
    pub fn restricted(mut self) -> Self {
        self.skipped = vec![Source::User, Source::Project, Source::Local];
        self
    }

    /// `--ignore-rules`: the `.rules` files of execpolicy are left out.
    pub fn ignoring_rules(mut self) -> Self {
        self.rules_ignored = true;
        self
    }

    /// The session runs in a project of the group of `folder`: the settings of that folder
    /// (`.claude/settings*.json`, `.tmrw/tmrw*.jsonc`) apply above the user's, below the project's.
    pub fn in_group(mut self, folder: &Path) -> Self {
        self.group = Some(folder.to_path_buf());
        self
    }

    /// `--settings` as JSON, when given.
    pub fn flag_json(&self) -> Option<&str> {
        self.flag.as_ref().map(|(_, json)| json.as_str())
    }

    /// Whether the `.rules` files are read.
    pub fn reads_rules(&self) -> bool {
        !self.rules_ignored
    }

    /// Whether the files of `source` are read.
    pub fn reads(&self, source: Source) -> bool {
        !self.skipped.contains(&source)
    }

    /// `files` without the levels left out, and with `--settings` last: over all of them.
    pub fn apply(&self, mut files: SettingsFiles) -> SettingsFiles {
        if let Some(group) = &self.group {
            let at = files
                .files
                .iter()
                .position(|file| file.source != Source::User)
                .unwrap_or(files.files.len());
            let shared = SettingsFiles::read_project(group);
            files.unreadable = files.unreadable.take().or(shared.unreadable);
            let fresh: Vec<SettingsFile> = shared
                .files
                .into_iter()
                .filter(|file| !files.files.iter().any(|known| known.path == file.path))
                .collect();
            files.files.splice(at..at, fresh);
        }
        files.files.retain(|file| self.reads(file.source));
        if let Some((anchor, json)) = &self.flag {
            files.files.push(SettingsFile {
                source: Source::User,
                path: anchor.join("<--settings>"),
                anchor: anchor.clone(),
                json: json.clone(),
            });
        }
        files
    }

    /// The user's `tmrw.jsonc`, unless the user level is left out; `--settings` is not in it.
    pub fn apply_user(&self, mut files: SettingsFiles) -> SettingsFiles {
        files.files.retain(|file| self.reads(file.source));
        files
    }
}

/// The shared settings file of tmrw in a project, from its root.
const TMRW_SHARED: &str = ".tmrw/tmrw.jsonc";
/// The personal settings file of tmrw in a project, from its root.
const TMRW_LOCAL: &str = ".tmrw/tmrw.local.jsonc";
/// The settings file of tmrw in the user's directory of tmrw.
const TMRW_USER: &str = "tmrw.jsonc";

/// A settings file that was read, its JSONC already turned into JSON.
pub struct SettingsFile {
    pub(crate) source: Source,
    pub(crate) path: PathBuf,
    pub(crate) anchor: PathBuf,
    pub(crate) json: String,
}

impl SettingsFile {
    pub fn source(&self) -> Source {
        self.source
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn json(&self) -> &str {
        &self.json
    }
}

/// The settings files found, in the order they apply, and why one of them could not be read.
pub struct SettingsFiles {
    pub(crate) files: Vec<SettingsFile>,
    pub(crate) unreadable: Option<String>,
}

impl SettingsFiles {
    /// Reads the three settings files of Claude Code: `settings.json` in `config_dir`
    /// (`~/.claude`), then `.claude/settings.json` and `.claude/settings.local.json` of the project `root`; and
    /// the files of tmrw (JSONC): the shared `.tmrw/tmrw.jsonc` beside the project settings, and
    /// the personal `.tmrw/tmrw.local.jsonc`, where "don't ask again" rules are kept, beside the
    /// local settings (ADR 0019). A missing file is skipped.
    pub fn read(root: &Path, config_dir: &Path) -> Self {
        let project = root.join(".claude");
        Self::from_candidates([
            (Source::User, config_dir.join("settings.json"), config_dir),
            (Source::Project, project.join("settings.json"), root),
            (Source::Project, root.join(TMRW_SHARED), root),
            (Source::Local, project.join("settings.local.json"), root),
            (Source::Local, root.join(TMRW_LOCAL), root),
        ])
    }

    /// Reads the files a project brings, without the user's: those of [`Self::read`] but
    /// `settings.json` of `~/.claude`.
    pub fn read_project(root: &Path) -> Self {
        let project = root.join(".claude");
        Self::from_candidates([
            (Source::Project, project.join("settings.json"), root),
            (Source::Project, root.join(TMRW_SHARED), root),
            (Source::Local, project.join("settings.local.json"), root),
            (Source::Local, root.join(TMRW_LOCAL), root),
        ])
    }

    /// Rewrites what the files of the project say: `sift` gets the content of each file a
    /// project brings and takes out what must not apply. A file that is not valid JSON is kept as
    /// it is, so that whoever reads it still says it is broken.
    pub fn sift(&mut self, mut sift: impl FnMut(&Path, &mut Value)) {
        for file in &mut self.files {
            if file.source == Source::User {
                continue;
            }
            if let Ok(mut value) = serde_json::from_str::<Value>(&file.json) {
                sift(&file.path, &mut value);
                file.json = value.to_string();
            }
        }
    }

    /// Reads the user's own file of tmrw, `tmrw.jsonc` in `tmrw_dir` (`~/.config/tmrw`), as a
    /// user settings file: its path rules are relative to `tmrw_dir` (ADR 0019). A missing file is
    /// skipped.
    pub fn read_user_tmrw(tmrw_dir: &Path) -> Self {
        Self::from_candidates([(Source::User, tmrw_dir.join(TMRW_USER), tmrw_dir)])
    }

    /// The files that were read, from the least specific (the user's) to the most (local).
    pub fn files(&self) -> &[SettingsFile] {
        &self.files
    }

    /// Why a file that exists could not be read.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    fn from_candidates<'a>(
        candidates: impl IntoIterator<Item = (Source, PathBuf, &'a Path)>,
    ) -> Self {
        let mut found = Self {
            files: Vec::new(),
            unreadable: None,
        };
        for (source, path, anchor) in candidates {
            match std::fs::read_to_string(&path) {
                Ok(text) => found.files.push(SettingsFile {
                    source,
                    json: if path.extension().is_some_and(|ext| ext == "jsonc") {
                        tmrw_config::jsonc_to_json(&text)
                    } else {
                        text
                    },
                    path,
                    anchor: anchor.to_path_buf(),
                }),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    found.unreadable = Some(format!("cannot read {}: {error}", path.display()));
                }
            }
        }
        found
    }
}

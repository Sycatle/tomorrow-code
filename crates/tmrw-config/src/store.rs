//! The settings as the files hold them: the user's `tmrw.jsonc`, the project's, and the
//! `objectives.<id>` of the project's. The most specific scope that sets a value wins, and a value
//! says where it comes from. Writing goes through the editor of `jsonc_edit`, which keeps the
//! comments.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{FILE, ProjectFiles, project_file};
use crate::jsonc;
use crate::jsonc_edit::{Document, EditError};
use crate::machine::Machine;
use crate::overrides::Overrides;
use crate::schema::{Group, Lang, Schema, Scope, Setting, ValueError};
use crate::tuning::Tuning;

/// Why a setting could not be read or written.
#[derive(Debug)]
pub enum SettingsError {
    UnknownKey(String),
    /// The setting cannot be set in this scope.
    Scope {
        key: &'static str,
        scope: Scope,
    },
    Value {
        key: &'static str,
        source: ValueError,
    },
    Unreadable {
        file: PathBuf,
        source: io::Error,
    },
    /// The file, or a value in it, is not usable.
    Invalid {
        file: PathBuf,
        message: String,
    },
    Unwritable {
        file: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey(key) => write!(f, "`{key}` is not a setting (see `tmrw config list`)"),
            Self::Scope { key, scope } => write!(f, "`{key}` cannot be set in the scope {scope}"),
            Self::Value { key, source } => write!(f, "`{key}`: {source}"),
            Self::Unreadable { file, source } => {
                write!(f, "cannot read {}: {source}", file.display())
            }
            Self::Invalid { file, message } => write!(f, "{}: {message}", file.display()),
            Self::Unwritable { file, source } => {
                write!(f, "cannot write {}: {source}", file.display())
            }
        }
    }
}

impl std::error::Error for SettingsError {}

/// Where an effective value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// No file sets it: the default of the schema, if it has one.
    Default,
    /// The scopes that set it, from the least to the most specific: one for a plain value, several
    /// for a table that the scopes add up.
    Scopes(Vec<Scope>),
}

/// A setting with the value that applies and where it comes from.
#[derive(Debug, Clone)]
pub struct Effective {
    setting: &'static Setting,
    value: Option<Value>,
    /// What an `auto` value comes to on this machine.
    resolved: Option<Value>,
    origin: Origin,
}

impl Effective {
    pub fn setting(&self) -> &'static Setting {
        self.setting
    }

    /// `None` when no file sets it and the schema has no default.
    pub fn value(&self) -> Option<&Value> {
        self.value.as_ref()
    }

    /// For a value that is `auto`, what the machine makes of it; `null` when nothing fits.
    /// `None` for a value set by hand, and when the store does not know the machine.
    pub fn resolved(&self) -> Option<&Value> {
        self.resolved.as_ref()
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The scope that decides the value: the most specific one that sets it.
    pub fn decided_by(&self) -> Option<&Scope> {
        match &self.origin {
            Origin::Default => None,
            Origin::Scopes(scopes) => scopes.last(),
        }
    }

    /// The value as a user types it: a string without quotes, the rest as JSON.
    pub fn typed(&self) -> String {
        self.value
            .as_ref()
            .map_or_else(|| "(not set)".to_owned(), plain)
    }

    /// [`Self::typed`], and what the machine makes of an `auto`: `auto (4)`.
    pub fn shown(&self) -> String {
        match &self.resolved {
            Some(Value::Null) => format!("{} (none)", self.typed()),
            Some(resolved) => format!("{} ({})", self.typed(), plain(resolved)),
            None => self.typed(),
        }
    }
}

fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    }
}

/// The settings files of one working directory.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    schema: Schema,
    user_file: PathBuf,
    cwd: PathBuf,
    /// The folder of the project's group, whose `.tmrw/tmrw.jsonc` comes between the user's file
    /// and the project's.
    group: Option<PathBuf>,
    /// When known, the settings that are `auto` say what they come to.
    machine: Option<Machine>,
}

/// What the files say, read once for one operation.
struct Layers {
    user: Value,
    project: Value,
}

impl Layers {
    /// The value of `key` in `scope`; a dotted key (`router.mode`) is a nested field.
    fn value(&self, scope: &Scope, key: &str) -> Option<&Value> {
        let root = match scope {
            Scope::User => &self.user,
            Scope::Project => &self.project,
            Scope::Objective(id) => self.project.get("objectives")?.get(id)?,
        };
        key.split('.').try_fold(root, |at, part| at.get(part))
    }
}

impl SettingsStore {
    pub fn open(schema: Schema, cwd: &Path, user_dir: &Path) -> Self {
        Self {
            schema,
            user_file: user_dir.join(FILE),
            cwd: cwd.to_path_buf(),
            group: None,
            machine: None,
        }
    }

    /// The same store for a project of the group of `folder`: the group's `.tmrw/tmrw.jsonc` is
    /// read over the user's file, under the project's. Its values count as the user's scope, the
    /// one a project overrides; writes still go to the user's or the project's file.
    #[must_use]
    pub fn in_group(mut self, folder: &Path) -> Self {
        self.group = Some(folder.to_path_buf());
        self
    }

    /// The same store, with the machine that the `auto` settings are worked out from.
    #[must_use]
    pub fn with_machine(mut self, machine: Machine) -> Self {
        self.machine = Some(machine);
        self
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// The file that holds `scope`. The project's is in the root of the project (the git
    /// repository, else the working directory), looked for each time: `.tmrw/tmrw.jsonc`, or the
    /// older `tmrw.jsonc` when that is all there is (ADR 0019).
    pub fn file_of(&self, scope: &Scope) -> PathBuf {
        match scope {
            Scope::User => self.user_file.clone(),
            Scope::Project | Scope::Objective(_) => project_file(&self.cwd),
        }
    }

    /// The effective value of `key`; `objective` adds the scope of that objective on top.
    ///
    /// # Errors
    /// The key is not a setting, a file cannot be used, or a value in it is not acceptable.
    pub fn get(&self, key: &str, objective: Option<&str>) -> Result<Effective, SettingsError> {
        let setting = self
            .schema
            .get(key)
            .ok_or_else(|| SettingsError::UnknownKey(key.to_owned()))?;
        let mut all = self.read_all(objective)?;
        self.fill_autos(&mut all, self.machine.as_ref());
        let at = all
            .iter()
            .position(|effective| effective.setting.key() == setting.key())
            .ok_or_else(|| SettingsError::UnknownKey(key.to_owned()))?;
        Ok(all.swap_remove(at))
    }

    /// The language of tmrw's words: the one the `lang` setting forces, else the one of the
    /// locale `lookup` reads. A file that cannot be read leaves it to the locale.
    pub fn lang(&self, lookup: impl Fn(&str) -> Option<String>) -> Lang {
        let effective = self.get("lang", None).ok();
        let chosen = effective
            .as_ref()
            .and_then(|effective| effective.value()?.as_str());
        Lang::chosen(chosen, lookup)
    }

    /// Every setting with its effective value, by group.
    ///
    /// # Errors
    /// A file cannot be used, or a value in it is not acceptable.
    pub fn list(
        &self,
        objective: Option<&str>,
    ) -> Result<Vec<(Group, Vec<Effective>)>, SettingsError> {
        let mut all = self.read_all(objective)?;
        self.fill_autos(&mut all, self.machine.as_ref());
        Ok(self
            .schema
            .grouped()
            .into_iter()
            .map(|(group, settings)| {
                let effective = settings
                    .into_iter()
                    .filter_map(|setting| {
                        let at = all.iter().position(|e| e.setting.key() == setting.key())?;
                        Some(all[at].clone())
                    })
                    .collect();
                (group, effective)
            })
            .collect())
    }

    /// What the `auto` settings come to on `machine`, the ones set by hand as they are.
    ///
    /// # Errors
    /// A file cannot be used, or a value in it is not acceptable.
    pub fn tuning(&self, machine: &Machine) -> Result<Tuning, SettingsError> {
        let all = self.read_all(None)?;
        Ok(Self::tuning_of(&all, machine))
    }

    fn tuning_of(all: &[Effective], machine: &Machine) -> Tuning {
        Tuning::resolve(machine, |key| {
            let effective = all
                .iter()
                .find(|effective| effective.setting.key() == key)?;
            let value = effective.value.as_ref()?;
            (!effective.setting.is_auto(value)).then(|| value.clone())
        })
    }

    /// Says what each `auto` value comes to, when the machine is known.
    fn fill_autos(&self, all: &mut [Effective], machine: Option<&Machine>) {
        let Some(machine) = machine else {
            return;
        };
        let tuning = Self::tuning_of(all, machine);
        for effective in all {
            let is_auto = effective
                .value
                .as_ref()
                .is_some_and(|value| effective.setting.is_auto(value));
            if is_auto {
                effective.resolved = tuning.value(effective.setting.key());
            }
        }
    }

    fn read_all(&self, objective: Option<&str>) -> Result<Vec<Effective>, SettingsError> {
        let layers = self.read_layers()?;
        self.schema
            .iter()
            .map(|setting| self.resolve(setting, &layers, objective))
            .collect()
    }

    /// Sets `key` in `scope` to what the user typed, after checking it. The file is created if it
    /// does not exist, and keeps its comments.
    ///
    /// # Errors
    /// The key is not a setting, the scope is not one of its scopes, the value is not acceptable,
    /// or the file cannot be read, understood or written.
    pub fn set(&self, key: &str, raw: &str, scope: &Scope) -> Result<(), SettingsError> {
        let setting = self
            .schema
            .get(key)
            .ok_or_else(|| SettingsError::UnknownKey(key.to_owned()))?;
        if !setting.allows(scope) {
            return Err(SettingsError::Scope {
                key: setting.key(),
                scope: scope.clone(),
            });
        }
        let value = setting.parse(raw).map_err(|source| SettingsError::Value {
            key: setting.key(),
            source,
        })?;
        let file = self.file_of(scope);
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(source) => return Err(SettingsError::Unreadable { file, source }),
        };
        let mut document = Document::new(text);
        let path = setting_path(setting, scope);
        document
            .set(&path, &value)
            .map_err(|error: EditError| SettingsError::Invalid {
                file: file.clone(),
                message: error.to_string(),
            })?;
        write(&file, document.text())
    }

    /// Writes `tickets.source` in the project file (`source`), or takes it out (`None`): the
    /// source of tickets the daemon connected stays after a restart.
    ///
    /// # Errors
    /// The file cannot be read, understood or written.
    pub fn set_tickets_source(&self, source: Option<&str>) -> Result<(), SettingsError> {
        let file = self.file_of(&Scope::Project);
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(source) => return Err(SettingsError::Unreadable { file, source }),
        };
        let mut document = Document::new(text);
        let path = ["tickets", "source"];
        let edited = match source {
            Some(source) => document.set(&path, &Value::String(source.to_owned())),
            None => document.remove(&path).map(|_| ()),
        };
        edited.map_err(|error: EditError| SettingsError::Invalid {
            file: file.clone(),
            message: error.to_string(),
        })?;
        write(&file, document.text())
    }

    /// Takes `key` out of `scope`: the value is inherited again. Whether `scope` set it.
    ///
    /// # Errors
    /// The key is not a setting, or the file cannot be read, understood or written.
    pub fn reset(&self, key: &str, scope: &Scope) -> Result<bool, SettingsError> {
        let setting = self
            .schema
            .get(key)
            .ok_or_else(|| SettingsError::UnknownKey(key.to_owned()))?;
        let file = self.file_of(scope);
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(source) => return Err(SettingsError::Unreadable { file, source }),
        };
        let mut document = Document::new(text);
        let path = setting_path(setting, scope);
        let removed =
            document
                .remove(&path)
                .map_err(|error: EditError| SettingsError::Invalid {
                    file: file.clone(),
                    message: error.to_string(),
                })?;
        if removed {
            write(&file, document.text())?;
        }
        Ok(removed)
    }

    fn read_layers(&self) -> Result<Layers, SettingsError> {
        let overrides = Overrides::active();
        let mut layers = Layers {
            user: if overrides.is_some_and(Overrides::ignores_user) {
                Value::Object(serde_json::Map::new())
            } else {
                read_object(&self.user_file)?
            },
            project: read_object(&self.file_of(&Scope::Project))?,
        };
        if let Some(folder) = &self.group {
            let shared = read_object(&ProjectFiles::of(folder).shared)?;
            merge(&mut layers.user, shared);
        }
        for (key, value) in overrides.into_iter().flat_map(|o| o.values()) {
            for layer in [&mut layers.user, &mut layers.project] {
                layer[key.as_str()] = value.clone();
            }
        }
        Ok(layers)
    }

    fn resolve(
        &self,
        setting: &'static Setting,
        layers: &Layers,
        objective: Option<&str>,
    ) -> Result<Effective, SettingsError> {
        let scopes: Vec<Scope> = [Scope::User, Scope::Project]
            .into_iter()
            .chain(objective.map(|id| Scope::Objective(id.to_owned())))
            .filter(|scope| setting.allows(scope))
            .collect();
        let mut values = Vec::with_capacity(scopes.len());
        for scope in &scopes {
            let value = layers.value(scope, setting.key());
            if let Some(value) = value.filter(|value| !value.is_null()) {
                setting
                    .accept(value)
                    .map_err(|error| SettingsError::Invalid {
                        file: self.file_of(scope).to_path_buf(),
                        message: format!("`{}`: {error}", setting.key()),
                    })?;
            }
            values.push(value);
        }
        let (value, from) = setting.combine(values);
        let (value, origin) = if from.is_empty() {
            (setting.default_value(), Origin::Default)
        } else {
            let from = from.into_iter().map(|at| scopes[at].clone()).collect();
            (value, Origin::Scopes(from))
        };
        Ok(Effective {
            setting,
            value,
            resolved: None,
            origin,
        })
    }
}

/// `over` laid on `under`, object by object: what `over` sets wins.
fn merge(under: &mut Value, over: Value) {
    match (under, over) {
        (Value::Object(under), Value::Object(over)) => {
            for (key, value) in over {
                merge(under.entry(key).or_insert(Value::Null), value);
            }
        }
        (under, over) => *under = over,
    }
}

/// The object of a file; empty for a file that does not exist.
/// Where `setting` lives in the file of `scope`: a dotted key is a nested field.
fn setting_path<'a>(setting: &'static Setting, scope: &'a Scope) -> Vec<&'a str> {
    let mut path = match scope {
        Scope::Objective(id) => vec!["objectives", id.as_str()],
        _ => Vec::new(),
    };
    path.extend(setting.key().split('.'));
    path
}

fn read_object(file: &Path) -> Result<Value, SettingsError> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(source) => {
            return Err(SettingsError::Unreadable {
                file: file.to_path_buf(),
                source,
            });
        }
    };
    let invalid = |message: String| SettingsError::Invalid {
        file: file.to_path_buf(),
        message,
    };
    // A file with nothing but comments says nothing.
    let json = jsonc::to_json(&text);
    if json.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    match serde_json::from_str(&json) {
        Ok(value @ Value::Object(_)) => Ok(value),
        Ok(_) => Err(invalid("must be a JSONC object".to_owned())),
        Err(error) => Err(invalid(format!("is not valid JSONC: {error}"))),
    }
}

/// Where `file` really lives: the target of the symlinks it is, however many, so that a rename
/// replaces the target and not the link.
fn link_target(file: &Path) -> PathBuf {
    let mut target = file.to_path_buf();
    // Bounded, like the system does, so that a loop of links ends.
    for _ in 0..40 {
        let Ok(link) = std::fs::read_link(&target) else {
            break;
        };
        target = target.parent().unwrap_or(Path::new(".")).join(link);
    }
    target
}

/// Writes the file whole or not at all: a temporary file in the same directory, then a rename over
/// it. A symlink is followed and stays a link, and the permissions of the file are kept (a new
/// file is readable by all, as `std::fs::write` made it).
fn write(file: &Path, text: &str) -> Result<(), SettingsError> {
    let unwritable = |source| SettingsError::Unwritable {
        file: file.to_path_buf(),
        source,
    };
    let target = link_target(file);
    let dir = target.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(unwritable)?;
    let mut temporary = tempfile::NamedTempFile::new_in(dir).map_err(unwritable)?;
    io::Write::write_all(&mut temporary, text.as_bytes()).map_err(unwritable)?;
    let permissions = match std::fs::metadata(&target) {
        Ok(existing) => existing.permissions(),
        Err(_) => std::os::unix::fs::PermissionsExt::from_mode(0o644),
    };
    temporary
        .as_file()
        .set_permissions(permissions)
        .map_err(unwritable)?;
    temporary
        .persist(&target)
        .map(drop)
        .map_err(|error| unwritable(error.error))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::PROJECT_DIR;
    use crate::schema::{Kind, Localized, ScopeKind};

    const SCOPES: &[ScopeKind] = &[ScopeKind::User, ScopeKind::Project, ScopeKind::Objective];

    /// A schema that every scope can set, to test the three layers.
    const LAYERED: [Setting; 3] = [
        Setting::new(
            "level",
            Group::Models,
            Kind::Integer {
                min: 1,
                max: 9,
                default: 5,
            },
            SCOPES,
            Localized::new("Niveau", "Level"),
            Localized::new("", ""),
        ),
        Setting::new(
            "name",
            Group::Models,
            Kind::Text { default: None },
            SCOPES,
            Localized::new("Nom", "Name"),
            Localized::new("", ""),
        ),
        Setting::new(
            "servers",
            Group::Models,
            Kind::Table,
            SCOPES,
            Localized::new("Serveurs", "Servers"),
            Localized::new("", ""),
        ),
    ];

    struct Dirs {
        user: tempfile::TempDir,
        project: tempfile::TempDir,
    }

    impl Dirs {
        fn new() -> Self {
            Self {
                user: tempfile::tempdir().unwrap(),
                project: tempfile::tempdir().unwrap(),
            }
        }

        fn store(&self, schema: Schema) -> SettingsStore {
            SettingsStore::open(schema, self.project.path(), self.user.path())
        }

        fn write(&self, scope: &Scope, text: &str) {
            let dir = match scope {
                Scope::User => self.user.path(),
                _ => self.project.path(),
            };
            std::fs::write(dir.join(FILE), text).unwrap();
        }

        /// The file of the scope: the project's is the one of `.tmrw/` if it exists.
        fn read(&self, scope: &Scope) -> String {
            let owned = self.project.path().join(PROJECT_DIR).join(FILE);
            let file = match scope {
                Scope::User => self.user.path().join(FILE),
                _ if owned.is_file() => owned,
                _ => self.project.path().join(FILE),
            };
            std::fs::read_to_string(file).unwrap()
        }
    }

    #[test]
    fn the_group_file_comes_between_the_user_and_the_project() {
        let dirs = Dirs::new();
        let group = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(group.path().join(PROJECT_DIR)).unwrap();
        std::fs::write(
            group.path().join(PROJECT_DIR).join(FILE),
            r#"{ "level": 7 }"#,
        )
        .unwrap();
        let store = dirs.store(Schema::new(&LAYERED)).in_group(group.path());
        dirs.write(&Scope::User, r#"{ "level": 2 }"#);
        assert_eq!(store.get("level", None).unwrap().value(), Some(&json!(7)));
        dirs.write(&Scope::Project, r#"{ "level": 3 }"#);
        assert_eq!(store.get("level", None).unwrap().value(), Some(&json!(3)));
    }

    #[test]
    fn the_most_specific_scope_wins_and_says_so() {
        let dirs = Dirs::new();
        let store = dirs.store(Schema::new(&LAYERED));
        let get = |objective| store.get("level", objective).unwrap();

        // Nothing is set: the default.
        let effective = get(None);
        assert_eq!(effective.value(), Some(&json!(5)));
        assert_eq!(effective.origin(), &Origin::Default);

        dirs.write(&Scope::User, r#"{ "level": 2 }"#);
        assert_eq!(get(None).value(), Some(&json!(2)));
        assert_eq!(get(None).decided_by(), Some(&Scope::User));

        dirs.write(
            &Scope::Project,
            r#"{ "level": 3, "objectives": { "o1": { "level": 4 } } }"#,
        );
        assert_eq!(get(None).value(), Some(&json!(3)));
        assert_eq!(get(None).decided_by(), Some(&Scope::Project));
        // The objective only counts when asked for, and only its own.
        assert_eq!(get(Some("o1")).value(), Some(&json!(4)));
        assert_eq!(
            get(Some("o1")).decided_by(),
            Some(&Scope::Objective("o1".into()))
        );
        assert_eq!(get(Some("o2")).value(), Some(&json!(3)));
    }

    #[test]
    fn a_table_adds_up_the_scopes_field_by_field() {
        let dirs = Dirs::new();
        dirs.write(
            &Scope::User,
            r#"{ "servers": { "a": { "url": "u", "key": "K" }, "b": {} } }"#,
        );
        dirs.write(
            &Scope::Project,
            r#"{ "servers": { "a": { "url": "p" }, "c": { "x": 1 } },
                 "objectives": { "o": { "servers": { "b": { "y": true } } } } }"#,
        );
        let store = dirs.store(Schema::new(&LAYERED));

        let effective = store.get("servers", Some("o")).unwrap();

        assert_eq!(
            effective.value(),
            Some(&json!({
                "a": { "url": "p", "key": "K" },
                "b": { "y": true },
                "c": { "x": 1 },
            }))
        );
        assert_eq!(
            effective.origin(),
            &Origin::Scopes(vec![
                Scope::User,
                Scope::Project,
                Scope::Objective("o".into())
            ])
        );
    }

    #[test]
    fn a_value_set_then_read_comes_back_in_the_scope_it_was_set_in() {
        let dirs = Dirs::new();
        let store = dirs.store(Schema::new(&LAYERED));

        store.set("level", "7", &Scope::User).unwrap();
        store.set("name", "ultra", &Scope::Project).unwrap();
        store
            .set("level", "8", &Scope::Objective("o1".into()))
            .unwrap();
        store
            .set("servers", r#"{"a": {"url": "u"}}"#, &Scope::User)
            .unwrap();

        let level = store.get("level", None).unwrap();
        assert_eq!(
            (level.value(), level.decided_by()),
            (Some(&json!(7)), Some(&Scope::User))
        );
        let level = store.get("level", Some("o1")).unwrap();
        assert_eq!(level.value(), Some(&json!(8)));
        assert_eq!(
            store.get("name", None).unwrap().value(),
            Some(&json!("ultra"))
        );
        assert_eq!(
            store.get("servers", None).unwrap().value(),
            Some(&json!({ "a": { "url": "u" } }))
        );
        assert!(dirs.read(&Scope::Project).contains("\"objectives\""));
    }

    #[test]
    fn a_dotted_key_is_a_nested_field() {
        let dirs = Dirs::new();
        dirs.write(&Scope::User, "{\"router\": {\"other\": 1}}");
        let store = dirs.store(Schema::builtin());
        assert_eq!(
            store.get("router.mode", None).unwrap().value(),
            Some(&json!("shadow"))
        );

        store.set("router.mode", "on", &Scope::User).unwrap();

        let user: Value = serde_json::from_str(&dirs.read(&Scope::User)).unwrap();
        assert_eq!(user["router"], json!({ "other": 1, "mode": "on" }));
        assert_eq!(
            store.get("router.mode", None).unwrap().value(),
            Some(&json!("on"))
        );
        assert!(store.set("router.mode", "always", &Scope::User).is_err());
        assert!(store.reset("router.mode", &Scope::User).unwrap());
    }

    #[test]
    fn writing_keeps_the_comments_of_the_file() {
        let dirs = Dirs::new();
        let before = "// my settings\n{\n  // who pays\n  \"account\": \"old\", // since May\n  \"endpoints\": {} /* none yet */\n}\n";
        dirs.write(&Scope::User, before);
        let store = dirs.store(Schema::builtin());

        store.set("account", "max", &Scope::User).unwrap();

        assert_eq!(
            dirs.read(&Scope::User),
            before.replace("\"old\"", "\"max\"")
        );
        let account = store.get("account", None).unwrap();
        assert_eq!(account.value(), Some(&json!("max")));
    }

    #[test]
    fn what_is_not_valid_is_refused_and_the_file_stays() {
        let dirs = Dirs::new();
        dirs.write(&Scope::User, r#"{ "account": "max" }"#);
        let store = dirs.store(Schema::builtin());

        let unknown = store.set("nope", "1", &Scope::User).unwrap_err();
        assert!(matches!(unknown, SettingsError::UnknownKey(_)));
        let scope = store
            .set("account", "x", &Scope::Objective("o".into()))
            .unwrap_err();
        assert!(scope.to_string().contains("objective:o"), "{scope}");
        let value = store.set("account", "", &Scope::User).unwrap_err();
        assert!(matches!(value, SettingsError::Value { .. }));
        let table = store.set("endpoints", "[]", &Scope::User).unwrap_err();
        assert!(table.to_string().contains("named objects"), "{table}");

        assert_eq!(dirs.read(&Scope::User), r#"{ "account": "max" }"#);
    }

    #[test]
    fn a_broken_file_or_value_is_an_error_naming_the_file() {
        let dirs = Dirs::new();
        let store = dirs.store(Schema::builtin());

        dirs.write(&Scope::Project, "{ nope");
        let broken = store.get("account", None).unwrap_err();
        assert!(broken.to_string().contains("not valid JSONC"), "{broken}");
        assert!(store.set("account", "x", &Scope::Project).is_err());

        dirs.write(&Scope::Project, r#"{ "account": 3 }"#);
        let wrong = store.get("account", None).unwrap_err();
        let message = wrong.to_string();
        assert!(
            message.contains("tmrw.jsonc") && message.contains("`account`"),
            "{message}"
        );
    }

    #[test]
    fn the_list_is_grouped_and_the_project_file_is_the_one_of_the_repository_root() {
        let dirs = Dirs::new();
        std::fs::create_dir(dirs.project.path().join(".git")).unwrap();
        dirs.write(&Scope::Project, r#"{ "account": "ultra" }"#);
        let nested = dirs.project.path().join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        let store = SettingsStore::open(Schema::builtin(), &nested, dirs.user.path());

        let list = store.list(None).unwrap();

        assert_eq!(list[0].0, Group::Accounts);
        assert_eq!(list[0].1[0].shown(), "ultra");
        assert_eq!(list[1].1[0].shown(), "(not set)");
        assert_eq!(
            store.file_of(&Scope::Project),
            dirs.project.path().join(FILE)
        );
    }

    #[test]
    fn a_write_follows_a_symlink_and_keeps_the_permissions_and_the_neighbours() {
        use std::os::unix::fs::PermissionsExt;
        let dirs = Dirs::new();
        let real = dirs.project.path().join("dotfiles/tmrw.jsonc");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "{ /* mine */ }\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dirs.user.path().join(FILE);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let store = dirs.store(Schema::builtin());

        store.set("account", "max", &Scope::User).unwrap();

        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        let text = std::fs::read_to_string(&real).unwrap();
        assert!(text.contains("\"account\": \"max\"") && text.contains("/* mine */"));
        assert_eq!(
            std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let leftovers = std::fs::read_dir(real.parent().unwrap()).unwrap().count();
        assert_eq!(leftovers, 1, "no temporary file stays");
    }

    #[test]
    fn a_new_file_is_readable_by_all_and_a_failed_write_leaves_the_file_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dirs = Dirs::new();
        let store = dirs.store(Schema::builtin());
        store.set("account", "max", &Scope::Project).unwrap();
        let file = store.file_of(&Scope::Project);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let before = std::fs::read_to_string(&file).unwrap();
        // A path below a file: the directory cannot be made, the write fails, the file stays.
        assert!(write(&file.join("x/y"), "{}").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    }

    #[test]
    fn a_missing_project_file_is_created_in_the_tmrw_directory() {
        let dirs = Dirs::new();
        let store = dirs.store(Schema::builtin());

        store.set("account", "max", &Scope::Project).unwrap();

        let owned = dirs.project.path().join(PROJECT_DIR).join(FILE);
        assert_eq!(
            std::fs::read_to_string(owned).unwrap(),
            "{\n  \"account\": \"max\"\n}\n"
        );
        assert!(!dirs.project.path().join(FILE).exists());
    }

    #[test]
    fn the_tmrw_directory_wins_over_the_older_file_at_the_root() {
        let dirs = Dirs::new();
        dirs.write(&Scope::Project, r#"{ "account": "root" }"#);
        let owned = dirs.project.path().join(PROJECT_DIR);
        std::fs::create_dir_all(&owned).unwrap();
        std::fs::write(owned.join(FILE), r#"{ "account": "owned" }"#).unwrap();
        let store = dirs.store(Schema::builtin());

        assert_eq!(
            store.get("account", None).unwrap().value(),
            Some(&json!("owned"))
        );
        assert_eq!(store.file_of(&Scope::Project), owned.join(FILE));
    }

    fn machine() -> Machine {
        use crate::machine::Memory;
        Machine::new(8, Some(Memory::new(16_000, 9_000)), None, None, vec![])
    }

    #[test]
    fn an_auto_setting_says_what_it_comes_to_and_a_value_by_hand_wins() {
        let dirs = Dirs::new();
        let store = dirs.store(Schema::builtin()).with_machine(machine());

        let effective = store.get("subagents", None).unwrap();
        assert_eq!(effective.value(), Some(&json!("auto")));
        assert_eq!(effective.resolved(), Some(&json!(7)));
        assert_eq!(effective.shown(), "auto (7)");
        assert_eq!(effective.typed(), "auto");
        assert_eq!(
            store.get("local_model", None).unwrap().shown(),
            "auto (qwen2.5-coder:3b)"
        );
        let nothing = Machine::new(2, None, None, None, vec![]);
        let bare = dirs.store(Schema::builtin()).with_machine(nothing);
        assert_eq!(
            bare.get("local_model", None).unwrap().shown(),
            "auto (none)"
        );

        store.set("subagents", "2", &Scope::User).unwrap();
        let effective = store.get("subagents", None).unwrap();
        assert_eq!(effective.value(), Some(&json!(2)));
        assert_eq!(effective.resolved(), None);
        assert_eq!(effective.shown(), "2");

        // Back to auto, in the project: the more specific scope leaves it to the machine again.
        store.set("subagents", "auto", &Scope::Project).unwrap();
        assert_eq!(store.get("subagents", None).unwrap().shown(), "auto (7)");
    }

    #[test]
    fn without_a_machine_an_auto_setting_stays_auto_and_a_bad_value_is_refused() {
        let dirs = Dirs::new();
        let store = dirs.store(Schema::builtin());

        assert_eq!(store.get("workers", None).unwrap().shown(), "auto");
        assert!(store.set("workers", "0", &Scope::User).is_err());
        assert!(store.set("workers", "many", &Scope::User).is_err());
        assert!(
            store.set("workers", "3", &Scope::Project).is_err(),
            "user only"
        );
        assert!(store.set("workers", "3", &Scope::User).is_ok());
    }

    #[test]
    fn the_lang_setting_wins_over_the_locale() {
        let dirs = Dirs::new();
        let store = dirs.store(Schema::builtin());
        let french = |name: &str| (name == "LANG").then(|| "fr_FR.UTF-8".to_owned());

        assert_eq!(store.lang(french), Lang::Fr);
        store.set("lang", "en", &Scope::User).unwrap();
        assert_eq!(store.lang(french), Lang::En);
    }

    #[test]
    fn the_tuning_is_worked_out_from_the_files_and_the_machine() {
        let dirs = Dirs::new();
        let store = dirs.store(Schema::builtin());
        store.set("workers", "1", &Scope::User).unwrap();
        store
            .set("local_model", "llama3.2:1b", &Scope::Project)
            .unwrap();

        let tuning = store.tuning(&machine()).unwrap();

        assert_eq!(tuning.workers(), 1);
        assert_eq!(tuning.local_model(), Some("llama3.2:1b"));
        assert_eq!(tuning.subagents(), 7);
    }
}

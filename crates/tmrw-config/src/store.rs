//! The settings as the files hold them: the user's `tmrw.jsonc`, the project's, and the
//! `objectives.<id>` of the project's. The most specific scope that sets a value wins, and a value
//! says where it comes from. Writing goes through the editor of `jsonc_edit`, which keeps the
//! comments.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{FILE, PROJECT_DIR, project_file};
use crate::jsonc;
use crate::jsonc_edit::{Document, EditError};
use crate::schema::{Group, Schema, Scope, Setting, ValueError};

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

    /// The value as a line of text: a string without quotes, the rest as JSON.
    pub fn shown(&self) -> String {
        match &self.value {
            None => "(not set)".to_owned(),
            Some(Value::String(text)) => text.clone(),
            Some(value) => value.to_string(),
        }
    }
}

/// The settings files of one working directory.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    schema: Schema,
    user_file: PathBuf,
    cwd: PathBuf,
}

/// What the files say, read once for one operation.
struct Layers {
    user: Value,
    project: Value,
}

impl Layers {
    fn value(&self, scope: &Scope, key: &str) -> Option<&Value> {
        match scope {
            Scope::User => self.user.get(key),
            Scope::Project => self.project.get(key),
            Scope::Objective(id) => self.project.get("objectives")?.get(id)?.get(key),
        }
    }
}

impl SettingsStore {
    pub fn open(schema: Schema, cwd: &Path, user_dir: &Path) -> Self {
        Self {
            schema,
            user_file: user_dir.join(FILE),
            cwd: cwd.to_path_buf(),
        }
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// The file that holds `scope`. The project's is the nearest one from the working directory
    /// up, looked for each time; `.tmrw/tmrw.jsonc` of the working directory when there is none
    /// yet (ADR 0019).
    pub fn file_of(&self, scope: &Scope) -> PathBuf {
        match scope {
            Scope::User => self.user_file.clone(),
            Scope::Project | Scope::Objective(_) => {
                project_file(&self.cwd).unwrap_or_else(|| self.cwd.join(PROJECT_DIR).join(FILE))
            }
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
        self.resolve(setting, &self.read_layers()?, objective)
    }

    /// Every setting with its effective value, by group.
    ///
    /// # Errors
    /// A file cannot be used, or a value in it is not acceptable.
    pub fn list(
        &self,
        objective: Option<&str>,
    ) -> Result<Vec<(Group, Vec<Effective>)>, SettingsError> {
        let layers = self.read_layers()?;
        self.schema
            .grouped()
            .into_iter()
            .map(|(group, settings)| {
                let effective = settings
                    .into_iter()
                    .map(|setting| self.resolve(setting, &layers, objective))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((group, effective))
            })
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
        let path: Vec<&str> = match scope {
            Scope::Objective(id) => vec!["objectives", id, setting.key()],
            _ => vec![setting.key()],
        };
        document
            .set(&path, &value)
            .map_err(|error: EditError| SettingsError::Invalid {
                file: file.clone(),
                message: error.to_string(),
            })?;
        write(&file, document.text())
    }

    fn read_layers(&self) -> Result<Layers, SettingsError> {
        Ok(Layers {
            user: read_object(&self.user_file)?,
            project: read_object(&self.file_of(&Scope::Project))?,
        })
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
            origin,
        })
    }
}

/// The object of a file; empty for a file that does not exist.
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

/// Writes the file whole or not at all: a temporary file beside it, then a rename.
fn write(file: &Path, text: &str) -> Result<(), SettingsError> {
    let unwritable = |source| SettingsError::Unwritable {
        file: file.to_path_buf(),
        source,
    };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(unwritable)?;
    }
    let temporary = file.with_extension("jsonc.tmp");
    std::fs::write(&temporary, text).map_err(unwritable)?;
    std::fs::rename(&temporary, file).map_err(unwritable)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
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
    fn the_list_is_grouped_and_the_project_file_is_the_nearest_one() {
        let dirs = Dirs::new();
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
}

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::jsonc;

pub(crate) const FILE: &str = "tmrw.jsonc";
const LOCAL_FILE: &str = "tmrw.local.jsonc";
/// The directory of the project where tmrw keeps what it owns (ADR 0019).
pub(crate) const PROJECT_DIR: &str = ".tmrw";

/// Why a `tmrw.jsonc` could not be used.
#[derive(Debug)]
pub enum ConfigError {
    Unreadable {
        file: PathBuf,
        source: io::Error,
    },
    Invalid {
        file: PathBuf,
        source: serde_json::Error,
    },
    /// `account` is not the name of an account.
    Account {
        file: PathBuf,
    },
    /// `endpoints` is not an object of named endpoints.
    Endpoints {
        file: PathBuf,
    },
    /// The endpoint `name` is not an object.
    Endpoint {
        file: PathBuf,
        name: String,
    },
    /// `context.tool_output` does not have the shape of the budget of tool results.
    ToolOutput {
        file: PathBuf,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { file, source } => {
                write!(f, "cannot read {}: {source}", file.display())
            }
            Self::Invalid { file, source } => {
                write!(f, "{} is not valid JSONC: {source}", file.display())
            }
            Self::Account { file } => write!(
                f,
                "{}: `account` must be the name of an account",
                file.display()
            ),
            Self::Endpoints { file } => write!(
                f,
                "{}: `endpoints` must be an object of named endpoints",
                file.display()
            ),
            Self::Endpoint { file, name } => {
                write!(f, "{}: endpoint `{name}` must be an object", file.display())
            }
            Self::ToolOutput { file } => write!(
                f,
                "{}: `context.tool_output` must be an object with `budget_tokens` and \
                 `preview_chars` (numbers or null) and `per_tool` (tool names and numbers)",
                file.display()
            ),
        }
    }
}

impl std::error::Error for ConfigError {}

/// An endpoint of one file: its name and its fields.
type Endpoint = (String, Map<String, Value>);

/// `context.tool_output`: how much of a tool result the model is shown before it gets a preview
/// and a reference to the full output (ADR 0018). A field left out keeps its default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolOutputSettings {
    /// The budget of every tool, in tokens.
    pub budget_tokens: Option<u64>,
    /// The characters of a preview, head and tail together.
    pub preview_chars: Option<usize>,
    /// The budget, in tokens, of the tools named.
    pub per_tool: BTreeMap<String, u64>,
}

impl ToolOutputSettings {
    fn from_value(file: &Path, value: &Value) -> Result<Self, ConfigError> {
        let invalid = || ConfigError::ToolOutput { file: file.into() };
        let number = |value: &Value| match value {
            Value::Null => Ok(None),
            Value::Number(number) => number.as_u64().map(Some).ok_or_else(invalid),
            _ => Err(invalid()),
        };
        let section = match &value["context"]["tool_output"] {
            Value::Null => return Ok(Self::default()),
            Value::Object(section) => section,
            _ => return Err(invalid()),
        };
        let mut per_tool = BTreeMap::new();
        match section.get("per_tool") {
            None | Some(Value::Null) => {}
            Some(Value::Object(tools)) => {
                for (name, tokens) in tools {
                    per_tool.insert(name.clone(), number(tokens)?.ok_or_else(invalid)?);
                }
            }
            Some(_) => return Err(invalid()),
        }
        Ok(Self {
            budget_tokens: number(section.get("budget_tokens").unwrap_or(&Value::Null))?,
            preview_chars: number(section.get("preview_chars").unwrap_or(&Value::Null))?
                .map(|chars| usize::try_from(chars).unwrap_or(usize::MAX)),
            per_tool,
        })
    }
}

/// What one file says. A field of the wrong type is kept as its error and reported only to the
/// reader of that field: the file that `account` stops at is not blamed for its `endpoints`.
struct Settings {
    account: Result<Option<String>, ConfigError>,
    endpoints: Result<Vec<Endpoint>, ConfigError>,
    tool_output: Result<ToolOutputSettings, ConfigError>,
}

impl Settings {
    /// A top level that is not an object says nothing.
    fn from_value(file: &Path, value: &Value) -> Self {
        Self {
            account: match &value["account"] {
                Value::Null => Ok(None),
                Value::String(name) if !name.is_empty() => Ok(Some(name.clone())),
                _ => Err(ConfigError::Account { file: file.into() }),
            },
            endpoints: Self::endpoints_from(file, &value["endpoints"]),
            tool_output: ToolOutputSettings::from_value(file, value),
        }
    }

    fn endpoints_from(file: &Path, value: &Value) -> Result<Vec<Endpoint>, ConfigError> {
        let found = match value {
            Value::Null => return Ok(Vec::new()),
            Value::Object(found) => found,
            _ => return Err(ConfigError::Endpoints { file: file.into() }),
        };
        found
            .iter()
            .map(|(name, endpoint)| match endpoint {
                Value::Object(fields) => Ok((name.clone(), fields.clone())),
                _ => Err(ConfigError::Endpoint {
                    file: file.into(),
                    name: name.clone(),
                }),
            })
            .collect()
    }
}

/// A file that exists: its settings, or why it cannot give any.
enum Layer {
    Unusable(ConfigError),
    Settings(Settings),
}

impl Layer {
    /// `None` for a missing file, which chooses nothing; an unreadable or malformed one is an
    /// error, not a silent fallback to another file.
    fn read(file: &Path) -> Option<Self> {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(source) => {
                return Some(Self::Unusable(ConfigError::Unreadable {
                    file: file.into(),
                    source,
                }));
            }
        };
        Some(match serde_json::from_str(&jsonc::to_json(&text)) {
            Ok(value) => Self::Settings(Settings::from_value(file, &value)),
            Err(source) => Self::Unusable(ConfigError::Invalid {
                file: file.into(),
                source,
            }),
        })
    }

    fn settings(&self) -> Result<&Settings, &ConfigError> {
        match self {
            Self::Unusable(error) => Err(error),
            Self::Settings(settings) => Ok(settings),
        }
    }
}

/// The files of a project, by priority (ADR 0019): the personal one, the shared one, and the
/// `tmrw.jsonc` at the root that tmrw still reads.
struct ProjectFiles {
    local: PathBuf,
    shared: PathBuf,
    legacy: PathBuf,
}

impl ProjectFiles {
    fn of(dir: &Path) -> Self {
        let own = dir.join(PROJECT_DIR);
        Self {
            local: own.join(LOCAL_FILE),
            shared: own.join(FILE),
            legacy: dir.join(FILE),
        }
    }

    fn exists(&self) -> bool {
        self.local.is_file() || self.shared.is_file() || self.legacy.is_file()
    }
}

/// The root of the project of `cwd`: the root of the git repository that holds it (a `.git`
/// directory or file), else `cwd` itself. The search never goes up to `home` or beyond, so that a
/// repository of dotfiles does not make the whole home directory a project. The settings of the
/// project (tmrw, Claude Code) are the files of this directory, for the config and the policy alike.
pub fn project_root(cwd: &Path, home: Option<&Path>) -> PathBuf {
    let real_home = home.and_then(|home| home.canonicalize().ok());
    let is_home = |dir: &Path| {
        home == Some(dir)
            || real_home
                .as_deref()
                .is_some_and(|real| dir.canonicalize().is_ok_and(|dir| dir == real))
    };
    cwd.ancestors()
        .take_while(|dir| !is_home(dir))
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd)
        .to_path_buf()
}

/// The `HOME` of the process, which bounds the search for the project root.
fn home_from_env() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// The project's shared `tmrw.jsonc` that the settings read and write: `.tmrw/tmrw.jsonc` of the
/// project root, or the older `tmrw.jsonc` at its root when that is all there is.
pub(crate) fn project_file(cwd: &Path) -> PathBuf {
    let project = ProjectFiles::of(&project_root(cwd, home_from_env().as_deref()));
    if project.legacy.is_file() && !project.shared.is_file() {
        project.legacy
    } else {
        project.shared
    }
}

/// The `tmrw.jsonc` files, read once: those of the project root (`.tmrw/tmrw.local.jsonc`, then
/// `.tmrw/tmrw.jsonc`, then `tmrw.jsonc` at the root), and the user file. Nothing is judged at
/// load: each reader meets the errors of the files it reaches, as it did when it read them itself.
pub struct Config {
    /// By priority: the project files first.
    layers: Vec<Layer>,
    warnings: Vec<String>,
}

impl Config {
    pub fn load(cwd: &Path, user_dir: &Path) -> Self {
        let project = Some(ProjectFiles::of(&project_root(
            cwd,
            home_from_env().as_deref(),
        )))
        .filter(ProjectFiles::exists);
        let mut warnings = Vec::new();
        let mut files = Vec::new();
        if let Some(project) = project {
            if project.legacy.is_file() {
                warnings.push(format!(
                    "{} is read, but project settings belong in {}: move it there",
                    project.legacy.display(),
                    project.shared.display()
                ));
            }
            files.extend([project.local, project.shared, project.legacy]);
        }
        files.push(user_dir.join(FILE));
        let layers = files.iter().filter_map(|file| Layer::read(file)).collect();
        Self { layers, warnings }
    }

    /// What the person should know about the files read: a `tmrw.jsonc` that sits where it no
    /// longer belongs.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The `account` of the nearest project file, else the one of the user file. `--account`
    /// overrides both; with none, the provider's default account applies.
    pub fn account(&self) -> Result<Option<&str>, &ConfigError> {
        for layer in &self.layers {
            if let Some(name) = layer.settings()?.account.as_ref()? {
                return Ok(Some(name.as_str()));
            }
        }
        Ok(None)
    }

    /// The named endpoints (`"endpoints": { "name": { "base_url": ... } }`): those of the user
    /// file, each overridden field by field by the nearest project file's. The fields are those
    /// of `tmrw-provider`'s `Endpoint`, which validates them.
    pub fn endpoints(&self) -> Result<Map<String, Value>, &ConfigError> {
        let mut merged = Map::new();
        // The user file first, so that the project file overrides it.
        for layer in self.layers.iter().rev() {
            for (name, fields) in layer.settings()?.endpoints.as_ref()? {
                let entry = merged
                    .entry(name.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(into) = entry {
                    into.extend(fields.clone());
                }
            }
        }
        Ok(merged)
    }

    /// The budget of the tool results: each field from the nearest file that sets it, the tools
    /// of `per_tool` merged with the project file's first.
    pub fn tool_output(&self) -> Result<ToolOutputSettings, &ConfigError> {
        let mut merged = ToolOutputSettings::default();
        for layer in &self.layers {
            let found = layer.settings()?.tool_output.as_ref()?;
            merged.budget_tokens = merged.budget_tokens.or(found.budget_tokens);
            merged.preview_chars = merged.preview_chars.or(found.preview_chars);
            for (tool, tokens) in &found.per_tool {
                merged.per_tool.entry(tool.clone()).or_insert(*tokens);
            }
        }
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, text: &str) {
        std::fs::write(dir.join(FILE), text).unwrap();
    }

    #[test]
    fn the_project_account_wins_over_the_user_account() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let nested = project.path().join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(project.path().join(".git")).unwrap();
        let account = || {
            Config::load(&nested, user.path())
                .account()
                .map(|name| name.map(str::to_owned))
                .map_err(ToString::to_string)
        };

        assert_eq!(account(), Ok(None));
        write(user.path(), r#"{ "account": "max" } // user"#);
        assert_eq!(account(), Ok(Some("max".into())));
        write(project.path(), r#"{ "account": "ultra", }"#);
        assert_eq!(account(), Ok(Some("ultra".into())));
        // A project file without `account` leaves the choice to the user file.
        write(project.path(), r#"{ "other": 1 }"#);
        assert_eq!(account(), Ok(Some("max".into())));
    }

    #[test]
    fn the_project_root_is_the_git_root_else_the_working_directory_and_never_reaches_home() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("code/app");
        let nested = project.join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();

        // No repository: the working directory.
        assert_eq!(project_root(&nested, Some(home.path())), nested);
        // A repository (a `.git` file, as in a worktree, counts too).
        std::fs::write(project.join(".git"), "gitdir: x").unwrap();
        assert_eq!(project_root(&nested, Some(home.path())), project);
        assert_eq!(project_root(&project, Some(home.path())), project);
        // A repository of dotfiles at home does not make home the project.
        std::fs::remove_file(project.join(".git")).unwrap();
        std::fs::create_dir(home.path().join(".git")).unwrap();
        assert_eq!(project_root(&nested, Some(home.path())), nested);
        assert_eq!(project_root(home.path(), Some(home.path())), home.path());
    }

    #[test]
    fn the_project_files_are_the_ones_of_the_root_not_of_a_directory_in_between() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let nested = project.path().join("pkg");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(project.path().join(".git")).unwrap();
        write_in_tmrw(project.path(), FILE, r#"{ "account": "root" }"#);
        write_in_tmrw(&nested, FILE, r#"{ "account": "pkg" }"#);

        let config = Config::load(&nested, user.path());

        assert_eq!(
            config
                .account()
                .map(|name| name.map(str::to_owned))
                .map_err(ToString::to_string),
            Ok(Some("root".into()))
        );
    }

    #[test]
    fn the_project_file_of_the_tmrw_directory_is_read_before_the_one_at_the_root() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write(project.path(), r#"{ "account": "root" }"#);
        let account = || {
            Config::load(project.path(), user.path())
                .account()
                .map(|name| name.map(str::to_owned))
                .map_err(ToString::to_string)
        };
        assert_eq!(account(), Ok(Some("root".into())));

        let owned = project.path().join(PROJECT_DIR);
        std::fs::create_dir_all(&owned).unwrap();
        write(&owned, r#"{ "account": "owned" }"#);
        assert_eq!(account(), Ok(Some("owned".into())));
    }

    #[test]
    fn a_broken_file_is_an_error_not_a_fallback() {
        let user = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(cwd.path(), "{ nope");
        assert!(
            Config::load(cwd.path(), user.path())
                .account()
                .unwrap_err()
                .to_string()
                .contains("not valid JSONC")
        );
        write(cwd.path(), r#"{ "account": 3 }"#);
        assert!(
            Config::load(cwd.path(), user.path())
                .account()
                .unwrap_err()
                .to_string()
                .contains("must be the name")
        );
    }

    #[test]
    fn a_reader_is_only_blamed_for_the_files_and_fields_it_reaches() {
        let user = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(user.path(), "{ nope");
        write(cwd.path(), r#"{ "account": "ultra", "endpoints": [] }"#);
        let config = Config::load(cwd.path(), user.path());
        // The project file settles `account`: the broken user file is not read as a fallback.
        assert_eq!(config.account().unwrap(), Some("ultra"));
        // `endpoints` reaches both files.
        assert!(
            config
                .endpoints()
                .unwrap_err()
                .to_string()
                .contains("not valid JSONC")
        );
    }

    #[test]
    fn the_project_endpoints_override_the_user_ones_field_by_field() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        assert!(
            Config::load(project.path(), user.path())
                .endpoints()
                .unwrap()
                .is_empty()
        );
        write(
            user.path(),
            r#"{ "endpoints": { "vllm": { "base_url": "http://a/v1", "api_key_env": "A" }, "x": {} } }"#,
        );
        write(
            project.path(),
            r#"{ "endpoints": { "vllm": { "base_url": "http://b/v1" }, "y": { "local": true }, }, }"#,
        );
        let merged = Config::load(project.path(), user.path())
            .endpoints()
            .unwrap();
        assert_eq!(
            Value::Object(merged),
            serde_json::json!({
                "vllm": { "base_url": "http://b/v1", "api_key_env": "A" },
                "x": {},
                "y": { "local": true },
            })
        );
    }

    fn write_in_tmrw(dir: &Path, file: &str, text: &str) {
        std::fs::create_dir_all(dir.join(PROJECT_DIR)).unwrap();
        std::fs::write(dir.join(PROJECT_DIR).join(file), text).unwrap();
    }

    #[test]
    fn the_local_file_wins_over_the_shared_one_which_wins_over_the_root_one() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let nested = project.path().join("src");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(project.path().join(".git")).unwrap();
        let account = || {
            Config::load(&nested, user.path())
                .account()
                .map(|name| name.map(str::to_owned))
                .map_err(ToString::to_string)
        };

        write(user.path(), r#"{ "account": "user" }"#);
        assert_eq!(account(), Ok(Some("user".into())));
        write(project.path(), r#"{ "account": "root" }"#);
        assert_eq!(account(), Ok(Some("root".into())));
        write_in_tmrw(project.path(), FILE, r#"{ "account": "shared" }"#);
        assert_eq!(account(), Ok(Some("shared".into())));
        write_in_tmrw(project.path(), LOCAL_FILE, r#"{ "account": "local", }"#);
        assert_eq!(account(), Ok(Some("local".into())));
        // A local file that says nothing about `account` leaves it to the next file.
        write_in_tmrw(project.path(), LOCAL_FILE, "{}");
        assert_eq!(account(), Ok(Some("shared".into())));
    }

    #[test]
    fn endpoints_merge_field_by_field_across_the_project_files() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_in_tmrw(
            project.path(),
            FILE,
            r#"{ "endpoints": { "vllm": { "base_url": "http://shared/v1", "api_key_env": "K" } } }"#,
        );
        write_in_tmrw(
            project.path(),
            LOCAL_FILE,
            r#"{ "endpoints": { "vllm": { "base_url": "http://mine/v1" } } }"#,
        );
        let merged = Config::load(project.path(), user.path())
            .endpoints()
            .unwrap();
        assert_eq!(
            Value::Object(merged),
            serde_json::json!({ "vllm": { "base_url": "http://mine/v1", "api_key_env": "K" } })
        );
    }

    #[test]
    fn a_file_at_the_root_is_read_with_a_warning_that_points_to_the_tmrw_directory() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_in_tmrw(project.path(), FILE, r#"{ "account": "shared" }"#);
        assert!(
            Config::load(project.path(), user.path())
                .warnings()
                .is_empty()
        );

        write(project.path(), r#"{ "other": 1 }"#);
        let config = Config::load(project.path(), user.path());
        let [warning] = config.warnings() else {
            panic!("one warning");
        };
        assert!(warning.contains("move it"), "{warning}");
        assert!(warning.contains(".tmrw"), "{warning}");
        assert_eq!(config.account().unwrap(), Some("shared"));
    }

    #[test]
    fn the_tool_output_budget_comes_from_the_nearest_file_that_sets_each_field() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        assert_eq!(
            Config::load(project.path(), user.path())
                .tool_output()
                .unwrap(),
            ToolOutputSettings::default()
        );
        write(
            user.path(),
            r#"{ "context": { "tool_output": { "budget_tokens": 10000, "preview_chars": 500,
                "per_tool": { "Bash": 3000, "Read": 4000 } } } }"#,
        );
        write(
            project.path(),
            r#"{ "context": { "tool_output": { "budget_tokens": null, "preview_chars": 800,
                "per_tool": { "Read": 6000 } } } }"#,
        );
        let settings = Config::load(project.path(), user.path())
            .tool_output()
            .unwrap();
        assert_eq!(settings.budget_tokens, Some(10_000));
        assert_eq!(settings.preview_chars, Some(800));
        assert_eq!(
            settings.per_tool,
            BTreeMap::from([("Bash".to_owned(), 3_000), ("Read".to_owned(), 6_000)])
        );
        write(
            project.path(),
            r#"{ "context": { "tool_output": { "per_tool": [] } } }"#,
        );
        assert!(
            Config::load(project.path(), user.path())
                .tool_output()
                .unwrap_err()
                .to_string()
                .contains("context.tool_output")
        );
    }

    #[test]
    fn malformed_endpoints_are_an_error() {
        let user = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(cwd.path(), r#"{ "endpoints": [] }"#);
        assert!(
            Config::load(cwd.path(), user.path())
                .endpoints()
                .unwrap_err()
                .to_string()
                .contains("`endpoints` must be an object")
        );
        write(cwd.path(), r#"{ "endpoints": { "a": 1 } }"#);
        assert!(
            Config::load(cwd.path(), user.path())
                .endpoints()
                .unwrap_err()
                .to_string()
                .contains("endpoint `a` must be an object")
        );
    }
}

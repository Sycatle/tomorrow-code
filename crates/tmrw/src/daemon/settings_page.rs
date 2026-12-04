//! The Settings page of the web (`GET /api/settings?scope=`, `SetSetting`, `ResetSetting`): the
//! typed schema of `tmrw-config`, read at the user's scope (`global`) or at one project's, the
//! one `/config` and `tmrw config` read too.

use std::path::{Path, PathBuf};

use serde_json::Value;
use tmrw_config::{AUTO, Effective, Group, Kind, Lang, Origin, Schema, Scope, SettingsStore};
use tmrw_web_types::{
    Control, ControlKind, ScopeInfo, Setting, SettingValue, SettingsDoc, SettingsSection,
};

/// The id of the user's scope on the page.
const GLOBAL: &str = "global";

/// The settings of the page: the user's, and each project's.
pub(super) struct SettingsPage {
    user_dir: PathBuf,
    data: PathBuf,
    /// The projects of the daemon, by id (their folder).
    projects: Vec<String>,
}

impl SettingsPage {
    pub(super) fn new(user_dir: PathBuf, data: PathBuf, projects: Vec<String>) -> Self {
        Self {
            user_dir,
            data,
            projects,
        }
    }

    /// The store of `scope`, and the scope of the files: a project's id is its folder.
    fn store(&self, scope: &str) -> Result<(SettingsStore, Scope), String> {
        let (cwd, kind) = match scope {
            // No project: the root holds no project file.
            GLOBAL => (PathBuf::from("/"), Scope::User),
            project if self.projects.iter().any(|known| known == project) => {
                (PathBuf::from(project), Scope::Project)
            }
            other => return Err(format!("{other} is not a scope of the settings")),
        };
        let machine = tmrw_config::Probe::new(&self.data).light();
        let store =
            SettingsStore::open(Schema::builtin(), &cwd, &self.user_dir).with_machine(machine);
        Ok((store, kind))
    }

    pub(super) fn doc(&self, scope: &str) -> Result<SettingsDoc, String> {
        let (store, at) = self.store(scope)?;
        let grouped = store.list(None).map_err(|error| error.to_string())?;
        let mut modified = 0;
        let mut toml = String::new();
        let sections = grouped
            .into_iter()
            .map(|(group, settings)| {
                let items: Vec<Setting> = settings
                    .iter()
                    .filter(|effective| effective.setting().allows(&at))
                    .filter_map(|effective| self.item(effective, &at, scope))
                    .collect();
                for item in items.iter().filter(|item| item.modified) {
                    modified += 1;
                    toml.push_str(&format!("{} = {}\n", item.key, toml_value(&item.value)));
                }
                section(group, items)
            })
            .filter(|section| !section.items.is_empty())
            .collect();
        let mut scopes = vec![ScopeInfo {
            id: GLOBAL.to_owned(),
            label: "Global".to_owned(),
            parent: None,
            file: store.file_of(&Scope::User).display().to_string(),
            modified: 0,
        }];
        scopes.extend(self.projects.iter().map(|project| {
            ScopeInfo {
                id: project.clone(),
                label: Path::new(project).file_name().map_or_else(
                    || project.clone(),
                    |name| name.to_string_lossy().into_owned(),
                ),
                parent: Some(GLOBAL.to_owned()),
                file: SettingsStore::open(Schema::builtin(), Path::new(project), &self.user_dir)
                    .file_of(&Scope::Project)
                    .display()
                    .to_string(),
                modified: 0,
            }
        }));
        let current = scopes
            .iter_mut()
            .find(|info| info.id == scope)
            .map(|info| {
                info.modified = modified;
                info.clone()
            })
            .ok_or_else(|| format!("{scope} is not a scope of the settings"))?;
        Ok(SettingsDoc {
            scope: current,
            scopes,
            sections,
            toml,
            needs_ticket_source: None,
        })
    }

    /// One row of the page; `None` for a setting the page cannot edit (a table, an object).
    fn item(&self, effective: &Effective, at: &Scope, scope: &str) -> Option<Setting> {
        let setting = effective.setting();
        let control = control(setting.kind(), effective)?;
        let value = match effective.value() {
            Some(value) if setting.is_auto(value) => SettingValue::Auto,
            Some(Value::Bool(on)) => SettingValue::Bool { v: *on },
            Some(Value::Number(number)) if number.is_i64() => SettingValue::Number {
                v: number.as_i64().unwrap_or_default(),
            },
            Some(Value::Array(items)) => SettingValue::List {
                v: items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect(),
            },
            Some(Value::String(text)) => SettingValue::Text { v: text.clone() },
            Some(other) => SettingValue::Text {
                v: other.to_string(),
            },
            None => match setting.kind() {
                Kind::List => SettingValue::List { v: Vec::new() },
                _ => SettingValue::Text { v: String::new() },
            },
        };
        let from = match effective.origin() {
            Origin::Default => "default".to_owned(),
            Origin::Scopes(scopes) => match scopes.last() {
                Some(Scope::User) | None => GLOBAL.to_owned(),
                Some(Scope::Project) => self.project_of(scope),
                Some(Scope::Objective(id)) => id.clone(),
            },
        };
        Some(Setting {
            key: setting.key().to_owned(),
            label: setting.label(Lang::Fr).to_owned(),
            hint: setting.description(Lang::Fr).to_owned(),
            control,
            modified: effective.decided_by() == Some(at),
            value,
            from,
            wide: matches!(
                setting.kind(),
                Kind::List | Kind::Text { .. } | Kind::AutoText
            ),
        })
    }

    /// The project a value read at `scope` comes from: `scope` itself when it is a project.
    fn project_of(&self, scope: &str) -> String {
        match scope {
            GLOBAL => GLOBAL.to_owned(),
            project => project.to_owned(),
        }
    }

    /// `SetSetting`: the value the page sent, checked by the schema, in the file of `scope`.
    pub(super) fn set(&self, scope: &str, key: &str, value: &SettingValue) -> Result<(), String> {
        let (store, at) = self.store(scope)?;
        let setting = store
            .schema()
            .get(key)
            .ok_or_else(|| format!("{key} is not a setting"))?;
        let raw = match value {
            SettingValue::Auto => AUTO.to_owned(),
            SettingValue::Bool { v } => v.to_string(),
            SettingValue::Number { v } => v.to_string(),
            SettingValue::List { v } => serde_json::to_string(v).unwrap_or_default(),
            SettingValue::Text { v } => match setting.kind() {
                Kind::Text { .. } | Kind::Choice { .. } | Kind::AutoText => v.clone(),
                _ => v.trim().to_owned(),
            },
        };
        store.set(key, &raw, &at).map_err(|error| error.to_string())
    }

    /// `ResetSetting`: the value set at `scope` goes; the one above applies again.
    pub(super) fn reset(&self, scope: &str, key: &str) -> Result<(), String> {
        let (store, at) = self.store(scope)?;
        store
            .reset(key, &at)
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

/// The section of the page for `group`.
fn section(group: Group, items: Vec<Setting>) -> SettingsSection {
    let (id, icon) = match group {
        Group::Accounts => ("comptes", "gauge"),
        Group::Models => ("modeles", "zap"),
        Group::Context => ("contexte", "layers"),
        Group::Agents => ("agents", "bot"),
        Group::Advanced => ("avance", "server"),
        Group::Interface => ("apparence", "contrast"),
    };
    SettingsSection {
        id: id.to_owned(),
        icon: icon.to_owned(),
        name: group.name(Lang::Fr).to_owned(),
        desc: String::new(),
        items,
    }
}

/// How the page edits a setting of `kind`; `None` when it cannot.
fn control(kind: &Kind, effective: &Effective) -> Option<Control> {
    let mut control = Control {
        kind: ControlKind::Text,
        options: Vec::new(),
        mono: false,
        min: None,
        max: None,
        step: None,
        unit: None,
        auto: None,
        link: None,
    };
    match *kind {
        Kind::Text { .. } | Kind::AutoText => {}
        Kind::Bool { .. } => control.kind = ControlKind::Switch,
        Kind::Integer { min, max, .. } | Kind::AutoInteger { min, max } => {
            control.kind = ControlKind::Number;
            control.min = Some(min);
            control.max = Some(max);
            control.step = Some(1);
            control.auto = effective.resolved().and_then(Value::as_i64);
        }
        Kind::Choice { options, .. } => {
            control.kind = match options.len() {
                0..=3 => ControlKind::Seg,
                _ => ControlKind::Select,
            };
            control.options = options.iter().map(|option| (*option).to_owned()).collect();
        }
        Kind::List => {
            control.kind = ControlKind::Tags;
            control.mono = true;
        }
        Kind::Usd => {
            control.mono = true;
            control.unit = Some("$".to_owned());
        }
        Kind::Table | Kind::Object | Kind::Section => return None,
    }
    Some(control)
}

fn toml_value(value: &SettingValue) -> String {
    match value {
        SettingValue::Text { v } => format!("{v:?}"),
        SettingValue::Bool { v } => v.to_string(),
        SettingValue::Number { v } => v.to_string(),
        SettingValue::Auto => "\"auto\"".to_owned(),
        SettingValue::List { v } => format!("{v:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_set_on_the_page_is_read_back_modified_then_reset() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let id = project.path().display().to_string();
        let page = SettingsPage::new(
            home.path().join("tmrw"),
            home.path().join("data"),
            vec![id.clone()],
        );

        let doc = page.doc(GLOBAL).unwrap();
        assert_eq!(doc.scope.id, GLOBAL);
        assert_eq!(doc.scopes.len(), 2);
        assert!(doc.toml.is_empty());
        let lang = doc
            .sections
            .iter()
            .flat_map(|section| &section.items)
            .find(|item| item.key == "lang")
            .expect("lang is on the page");
        assert_eq!(lang.from, "default");
        assert!(!lang.modified);

        page.set(GLOBAL, "lang", &SettingValue::Text { v: "fr".into() })
            .unwrap();
        let doc = page.doc(GLOBAL).unwrap();
        assert_eq!(doc.scope.modified, 1);
        assert_eq!(doc.toml, "lang = \"fr\"\n");
        let project_doc = page.doc(&id).unwrap();
        let inherited = project_doc
            .sections
            .iter()
            .flat_map(|section| &section.items)
            .find(|item| item.key == "lang");
        if let Some(inherited) = inherited {
            assert_eq!(inherited.from, GLOBAL);
            assert!(!inherited.modified);
        }

        page.reset(GLOBAL, "lang").unwrap();
        assert!(page.doc(GLOBAL).unwrap().toml.is_empty());
        assert!(page.doc("/nowhere").is_err());
        assert!(
            page.set(
                GLOBAL,
                "lang",
                &SettingValue::Text {
                    v: "klingon".into()
                }
            )
            .is_err()
        );
    }
}

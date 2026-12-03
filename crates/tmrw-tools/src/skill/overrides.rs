//! `skillOverrides` of Claude Code's settings: how each skill is shown, by its name.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use serde_json::Value;

use super::SkillDef;

/// How a `skillOverrides` entry shows a skill, from the least hidden to the most.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Visibility {
    /// Listed with its description: the skill has no entry.
    #[default]
    On,
    /// Listed without its description.
    NameOnly,
    /// Hidden from the model; the person still invokes it with `/name`.
    UserInvocableOnly,
    /// Hidden from both.
    Off,
}

impl Visibility {
    fn parse(value: &Value) -> Option<Self> {
        Self::named(value.as_str()?)
    }

    /// The visibility named `name` in the settings.
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "on" => Some(Self::On),
            "name-only" => Some(Self::NameOnly),
            "user-invocable-only" => Some(Self::UserInvocableOnly),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Its name in the settings.
    pub fn name(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::NameOnly => "name-only",
            Self::UserInvocableOnly => "user-invocable-only",
            Self::Off => "off",
        }
    }

    /// Whether the model sees the skill and may load it.
    pub fn for_model(self) -> bool {
        self <= Self::NameOnly
    }

    /// Whether the person may invoke it with `/name`.
    pub fn for_user(self) -> bool {
        self != Self::Off
    }
}

/// The `skillOverrides` entries of the settings, by skill name. Shared by its clones: an entry the
/// `/skills` dialog sets applies to the whole session.
#[derive(Debug, Clone, Default)]
pub struct SkillOverrides(Arc<RwLock<HashMap<String, Visibility>>>);

impl SkillOverrides {
    /// The `skillOverrides` objects of the settings files, the most specific first: the first
    /// that names a skill wins, as in Claude Code. A value it does not know sets nothing.
    pub fn from_settings<'a>(blocks: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut entries = HashMap::new();
        for block in blocks {
            let Some(block) = block.as_object() else {
                continue;
            };
            for (name, value) in block {
                if let Some(visibility) = Visibility::parse(value) {
                    entries.entry(name.clone()).or_insert(visibility);
                }
            }
        }
        Self(Arc::new(RwLock::new(entries)))
    }

    /// Shows the skill `name` as `visibility` from now on.
    pub fn set(&self, name: &str, visibility: Visibility) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), visibility);
    }

    fn entries(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, Visibility>> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// How `def` is shown: the entry of its name, else of its other name.
    pub fn of(&self, def: &SkillDef) -> Visibility {
        let entries = self.entries();
        entries
            .get(def.name())
            .or_else(|| def.alias().and_then(|alias| entries.get(alias)))
            .copied()
            .unwrap_or_default()
    }

    /// Whether the model sees the skill named `name`.
    pub(crate) fn shows(&self, name: &str) -> bool {
        self.entries()
            .get(name)
            .is_none_or(|visibility| visibility.for_model())
    }

    /// The line of `def` in a listing of the `Skill` tool, if the model sees it.
    pub(crate) fn line(&self, def: &SkillDef) -> Option<String> {
        if !def.is_model_invocable() {
            return None;
        }
        match self.of(def) {
            Visibility::On => Some(def.listing_line()),
            Visibility::NameOnly => Some(format!("- {}", def.name())),
            Visibility::UserInvocableOnly | Visibility::Off => None,
        }
    }
}

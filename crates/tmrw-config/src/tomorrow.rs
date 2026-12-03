//! The `tomorrow.*` fields, version 1 (spec 3): the `tomorrow` block of a plugin's `plugin.json`
//! (its method, proofs and boundary) and the `tomorrow.role` of an agent's frontmatter. Claude
//! Code reads none of them; `tmrw` reads them, and warns of what it cannot use.

use std::fmt;

use serde_json::Value;

/// The version of the fields this build reads.
const VERSION: u64 = 1;

/// A phase of a plugin's method, and the key that names it under `method`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Intent, grouped questions, plan.
    Frame,
    /// The work itself.
    Deliver,
    /// The proofs.
    Verify,
    /// The review.
    Review,
}

impl Phase {
    pub const ALL: [Self; 4] = [Self::Frame, Self::Deliver, Self::Verify, Self::Review];

    pub fn key(self) -> &'static str {
        match self {
            Self::Frame => "frame",
            Self::Deliver => "deliver",
            Self::Verify => "verify",
            Self::Review => "review",
        }
    }

    fn of(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|phase| phase.key() == key)
    }
}

/// A plugin's method: the skill (`<plugin>:<skill>`) each phase calls. Its presence turns off
/// the built-in method, and a phase it does not name calls no skill.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Method {
    phases: Vec<(Phase, String)>,
}

impl Method {
    /// The skill of `phase`, as `<plugin>:<skill>`.
    pub fn skill(&self, phase: Phase) -> Option<&str> {
        self.phases
            .iter()
            .find(|(own, _)| *own == phase)
            .map(|(_, skill)| skill.as_str())
    }
}

/// A ticket size the person decides on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    S,
    M,
    L,
}

impl Size {
    fn of(text: &str) -> Option<Self> {
        match text {
            "S" => Some(Self::S),
            "M" => Some(Self::M),
            "L" => Some(Self::L),
            _ => None,
        }
    }
}

/// What goes back to the person: the ticket sizes they decide on, and the commands whose
/// non-zero exit sends the decision to them (`{base}` in place).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Boundary {
    sizes: Vec<Size>,
    commands: Vec<String>,
}

impl Boundary {
    pub fn sizes(&self) -> &[Size] {
        &self.sizes
    }

    pub fn commands(&self) -> &[String] {
        &self.commands
    }
}

/// The `tomorrow` block of a plugin's manifest, as far as it can be read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginFields {
    method: Option<Method>,
    proofs: Option<Vec<String>>,
    boundary: Option<Boundary>,
}

impl PluginFields {
    /// The block `tomorrow` of the manifest of `plugin`; `None` when there is none, or when it
    /// cannot be used (no `version`, or one this build does not know). `has_skill` says whether
    /// the plugin has the skill `<plugin>:<skill>`. What is set aside is said in `warnings`.
    pub fn read(
        block: Option<&Value>,
        plugin: &str,
        has_skill: impl Fn(&str) -> bool,
        warnings: &mut Vec<String>,
    ) -> Option<Self> {
        let mut warn = |what: String| warnings.push(format!("plugin {plugin}: tomorrow: {what}"));
        let fields = match block? {
            Value::Object(fields) => fields,
            _ => {
                warn("not an object; the block is ignored".into());
                return None;
            }
        };
        if fields.is_empty() {
            return None;
        }
        match fields.get("version") {
            None => {
                warn("version is required; the block is ignored".into());
                return None;
            }
            Some(version) if version.as_u64() != Some(VERSION) => {
                warn(format!(
                    "version {version} is not known (this build reads {VERSION}); the block is \
                     ignored and the built-in method stays"
                ));
                return None;
            }
            Some(_) => {}
        }
        let mut read = Self::default();
        for (key, value) in fields {
            match key.as_str() {
                "version" => {}
                "method" => read.method = method(value, plugin, &has_skill, &mut warn),
                "proofs" => read.proofs = strings(value, "proofs", &mut warn),
                "boundary" => read.boundary = boundary(value, &mut warn),
                other => warn(format!("unknown field {other} is ignored")),
            }
        }
        Some(read)
    }

    pub fn method(&self) -> Option<&Method> {
        self.method.as_ref()
    }

    /// The commands of `proofs`; `None` when the field is absent, and AGENTS.md or the detection
    /// apply.
    pub fn proofs(&self) -> Option<&[String]> {
        self.proofs.as_deref()
    }

    pub fn boundary(&self) -> Option<&Boundary> {
        self.boundary.as_ref()
    }
}

/// `method`: phase → skill of the plugin, `<skill>` or `<plugin>:<skill>`.
fn method(
    value: &Value,
    plugin: &str,
    has_skill: &impl Fn(&str) -> bool,
    warn: &mut impl FnMut(String),
) -> Option<Method> {
    let Value::Object(entries) = value else {
        warn("method is not an object; it is ignored".into());
        return None;
    };
    let mut method = Method::default();
    for (key, skill) in entries {
        let Some(phase) = Phase::of(key) else {
            warn(format!("method: unknown phase {key} is ignored"));
            continue;
        };
        let Some(skill) = skill.as_str().filter(|skill| !skill.is_empty()) else {
            warn(format!(
                "method.{key} is not the name of a skill; it is ignored"
            ));
            continue;
        };
        let bare = skill
            .strip_prefix(plugin)
            .and_then(|rest| rest.strip_prefix(':'))
            .unwrap_or(skill);
        let qualified = format!("{plugin}:{bare}");
        match has_skill(&qualified) {
            true => method.phases.push((phase, qualified)),
            false => warn(format!(
                "method.{key}: the plugin has no skill {qualified}; the phase calls none"
            )),
        }
    }
    Some(method)
}

/// `boundary`: `sizes` and `commands`.
fn boundary(value: &Value, warn: &mut impl FnMut(String)) -> Option<Boundary> {
    let Value::Object(entries) = value else {
        warn("boundary is not an object; it is ignored".into());
        return None;
    };
    let mut boundary = Boundary::default();
    for (key, value) in entries {
        match key.as_str() {
            "sizes" => {
                for size in strings(value, "boundary.sizes", warn).unwrap_or_default() {
                    match Size::of(&size) {
                        Some(size) => boundary.sizes.push(size),
                        None => warn(format!(
                            "boundary.sizes: {size} is not S, M or L; it is ignored"
                        )),
                    }
                }
            }
            "commands" => {
                boundary.commands = strings(value, "boundary.commands", warn).unwrap_or_default();
            }
            other => warn(format!("unknown field boundary.{other} is ignored")),
        }
    }
    Some(boundary)
}

/// An array of strings; an item that is not one is left out.
fn strings(value: &Value, field: &str, warn: &mut impl FnMut(String)) -> Option<Vec<String>> {
    let Value::Array(items) = value else {
        warn(format!("{field} is not an array; it is ignored"));
        return None;
    };
    let mut found = Vec::new();
    for item in items {
        match item.as_str() {
            Some(text) => found.push(text.to_owned()),
            None => warn(format!("{field}: {item} is not a string; it is ignored")),
        }
    }
    Some(found)
}

/// The `tomorrow.role` of an agent: what `tmrw` launches it for before "Delivered".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRole {
    Reviewer,
    Security,
}

impl AgentRole {
    /// The role of the `tomorrow` object of an agent's frontmatter or `--agents` entry; `None`
    /// when it names none this build knows.
    pub fn of_block(block: &Value) -> Option<Self> {
        match block.get("role")?.as_str()?.trim() {
            "reviewer" => Some(Self::Reviewer),
            "security" => Some(Self::Security),
            _ => None,
        }
    }
}

impl fmt::Display for AgentRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Reviewer => "reviewer",
            Self::Security => "security",
        })
    }
}

/// The `tomorrow` blocks of the session's plugins, in the order decision D7 ranks them: the
/// plugin enabled in the closest scope first (project before user), then in the order of
/// `enabledPlugins`.
#[derive(Debug, Clone, Default)]
pub struct PluginMethods {
    plugins: Vec<(String, PluginFields)>,
}

impl PluginMethods {
    /// `plugins`, already ranked; each `method` after the first one is ignored, with a warning
    /// that names the one kept.
    pub fn new(plugins: Vec<(String, PluginFields)>, warnings: &mut Vec<String>) -> Self {
        let mut winner = None;
        for (plugin, fields) in &plugins {
            if fields.method.is_none() {
                continue;
            }
            match winner {
                None => winner = Some(plugin.as_str()),
                Some(kept) => warnings.push(format!(
                    "plugin {plugin}: tomorrow.method is ignored: the method of plugin {kept} \
                     is the one kept"
                )),
            }
        }
        Self { plugins }
    }

    /// The method the session follows, and its plugin; `None` keeps the built-in one.
    pub fn method(&self) -> Option<(&str, &Method)> {
        self.plugins
            .iter()
            .find_map(|(plugin, fields)| Some((plugin.as_str(), fields.method.as_ref()?)))
    }

    /// The proofs of every plugin that declares some, concatenated in rank order; `None` when
    /// none does.
    pub fn proofs(&self) -> Option<Vec<&str>> {
        let declared = self
            .plugins
            .iter()
            .filter_map(|(_, fields)| fields.proofs.as_deref())
            .collect::<Vec<_>>();
        (!declared.is_empty()).then(|| declared.into_iter().flatten().map(String::as_str).collect())
    }

    /// The boundaries of the plugins, in rank order: all of them apply.
    pub fn boundaries(&self) -> impl Iterator<Item = (&str, &Boundary)> {
        self.plugins
            .iter()
            .filter_map(|(plugin, fields)| Some((plugin.as_str(), fields.boundary.as_ref()?)))
    }

    /// Each plugin with its block.
    pub fn plugins(&self) -> impl Iterator<Item = (&str, &PluginFields)> {
        self.plugins
            .iter()
            .map(|(plugin, fields)| (plugin.as_str(), fields))
    }
}

#[cfg(test)]
mod tests;

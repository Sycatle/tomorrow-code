//! The method a mission follows: the built-in one, or the one a plugin brings under
//! `tomorrow.method` (spec 3). The mechanics (proofs, boundary, cold reviewer, worktrees, budgets)
//! stay the engine's either way; the method only says which skill each phase calls.

use serde_json::Value;

/// The phases a method names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodPhase {
    Frame,
    Deliver,
    Verify,
    Review,
}

impl MethodPhase {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Frame, "frame"),
        (Self::Deliver, "deliver"),
        (Self::Verify, "verify"),
        (Self::Review, "review"),
    ];
}

/// The skills of a plugin, one per phase it names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginMethod {
    plugin: String,
    skills: [Option<String>; 4],
}

impl PluginMethod {
    fn skill(&self, phase: MethodPhase) -> Option<&str> {
        self.skills[phase as usize].as_deref()
    }
}

/// What a mission follows: the built-in method, or a plugin's, which replaces it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Method {
    #[default]
    Builtin,
    Plugin(PluginMethod),
}

impl Method {
    /// Reads `tomorrow.method` of the manifest of `plugin`. No `tomorrow` block, or no `method`
    /// in it: `None`. A `version` the engine does not know ignores the whole block, with a
    /// warning pushed to `warnings`; so does a `method` that is not an object of skill names.
    pub fn from_manifest(
        plugin: &str,
        manifest: &Value,
        warnings: &mut Vec<String>,
    ) -> Option<Self> {
        let block = manifest.get("tomorrow")?;
        let Some(block) = block.as_object() else {
            warnings.push(format!(
                "plugin {plugin}: tomorrow is not an object, ignored"
            ));
            return None;
        };
        if !block.is_empty() && block.get("version").and_then(Value::as_i64) != Some(1) {
            warnings.push(format!(
                "plugin {plugin}: tomorrow.version is missing or unknown, the block is ignored"
            ));
            return None;
        }
        let method = block.get("method")?;
        let Some(method) = method.as_object() else {
            warnings.push(format!(
                "plugin {plugin}: tomorrow.method is not an object, ignored"
            ));
            return None;
        };
        let mut skills: [Option<String>; 4] = Default::default();
        for (phase, name) in MethodPhase::ALL {
            skills[phase as usize] = method.get(name).and_then(Value::as_str).map(str::to_owned);
        }
        for key in method.keys() {
            if MethodPhase::ALL.iter().all(|(_, name)| name != key) {
                warnings.push(format!(
                    "plugin {plugin}: tomorrow.method.{key} is unknown, ignored"
                ));
            }
        }
        Some(Self::Plugin(PluginMethod {
            plugin: plugin.to_owned(),
            skills,
        }))
    }

    /// The sentence that opens a phase's task: the skill to run for a plugin's method, nothing for
    /// a phase it leaves out, the built-in guidance otherwise.
    pub fn directive(&self, phase: MethodPhase) -> Option<String> {
        match self {
            Self::Plugin(method) => method.skill(phase).map(|skill| {
                format!("Follow the method of the plugin {}: run the skill /{skill} for this phase.\n\n", method.plugin)
            }),
            Self::Builtin => Some(
                match phase {
                    MethodPhase::Frame => "Frame first: group the open questions with a recommendation each, then give a short plan.",
                    MethodPhase::Deliver => "Deliver exactly the scope, test first when a test can name the behaviour.",
                    MethodPhase::Verify => "Run every proof command and read its result before you say it is done.",
                    MethodPhase::Review => "Judge the diff cold, against the scope and the criteria only.",
                }
                .to_owned()
                    + "\n\n",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_method_replaces_the_built_in_one_and_an_unknown_version_is_ignored() {
        let mut warnings = Vec::new();
        let manifest = json!({ "tomorrow": { "version": 1, "method": { "deliver": "p:tdd" } } });
        let method = Method::from_manifest("p", &manifest, &mut warnings).unwrap();
        assert!(
            method
                .directive(MethodPhase::Deliver)
                .unwrap()
                .contains("/p:tdd")
        );
        assert!(method.directive(MethodPhase::Frame).is_none());
        let future = json!({ "tomorrow": { "version": 9, "method": { "deliver": "x" } } });
        assert!(Method::from_manifest("p", &future, &mut warnings).is_none());
        assert_eq!(warnings.len(), 1);
    }
}

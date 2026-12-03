//! The permission update entries of Claude Code: what a `PermissionRequest` hook asks to change
//! when it allows a call (`updatedPermissions`).

use serde_json::Value;

/// Which rules an `addRules` entry adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleBehavior {
    Allow,
    Ask,
    Deny,
}

/// One entry of `updatedPermissions`. The entries tmrw does not apply (`replaceRules`,
/// `removeRules`, `removeDirectories`) and the malformed ones are left out when reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionUpdate {
    /// Rules written `Tool` or `Tool(content)`. `lasting` is a destination other than `session`.
    AddRules {
        behavior: RuleBehavior,
        rules: Vec<String>,
        lasting: bool,
    },
    /// The name of a permission mode, as Claude Code writes it.
    SetMode(String),
    AddDirectories(Vec<String>),
}

impl PermissionUpdate {
    /// One entry as Claude Code writes it; `None` for one tmrw does not apply.
    pub fn parse(entry: &Value) -> Option<Self> {
        let strings = |key: &str| -> Vec<String> {
            entry
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        match entry.get("type")?.as_str()? {
            "addRules" => {
                let behavior = match entry.get("behavior")?.as_str()? {
                    "allow" => RuleBehavior::Allow,
                    "ask" => RuleBehavior::Ask,
                    "deny" => RuleBehavior::Deny,
                    _ => return None,
                };
                let rules = entry
                    .get("rules")?
                    .as_array()?
                    .iter()
                    .filter_map(|rule| {
                        let tool = rule.get("toolName")?.as_str()?;
                        Some(match rule.get("ruleContent").and_then(Value::as_str) {
                            Some(content) => format!("{tool}({content})"),
                            None => tool.to_owned(),
                        })
                    })
                    .collect();
                let lasting = entry.get("destination").and_then(Value::as_str) != Some("session");
                Some(Self::AddRules {
                    behavior,
                    rules,
                    lasting,
                })
            }
            "setMode" => Some(Self::SetMode(entry.get("mode")?.as_str()?.to_owned())),
            "addDirectories" => Some(Self::AddDirectories(strings("directories"))),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn entries_are_read_into_rules_modes_and_directories() {
        let add = json!({"type": "addRules", "behavior": "allow", "destination": "localSettings",
            "rules": [{"toolName": "Bash", "ruleContent": "npm test"}, {"toolName": "Read"}]});
        assert_eq!(
            PermissionUpdate::parse(&add),
            Some(PermissionUpdate::AddRules {
                behavior: RuleBehavior::Allow,
                rules: vec!["Bash(npm test)".into(), "Read".into()],
                lasting: true,
            })
        );
        let mode = json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"});
        assert_eq!(
            PermissionUpdate::parse(&mode),
            Some(PermissionUpdate::SetMode("acceptEdits".into()))
        );
        assert_eq!(
            PermissionUpdate::parse(&json!({"type": "removeRules"})),
            None
        );
    }
}

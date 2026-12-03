//! `/permissions`, as Claude Code 2.1.330's command ("Manage allow & deny tool permission
//! rules"): the rules in force with the file of each and the working directories; a rule added
//! to the session, the project's `.tmrw/tmrw.local.jsonc` or the user's `tmrw.jsonc`; a rule
//! removed.

use tmrw_policy::Behavior;
use tmrw_tools::RuleScope;

use super::permissions::Permissions;

/// What `/permissions` acts on.
#[derive(Clone)]
pub struct PermissionRules {
    permissions: Permissions,
}

impl PermissionRules {
    pub fn new(permissions: Permissions) -> Self {
        Self { permissions }
    }

    /// `/permissions args`: what the person is told.
    pub fn command(&self, args: &str) -> String {
        let args = args.trim();
        let (verb, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
        let behavior = match verb {
            "" | "list" => return self.permissions.listing(),
            "remove" | "rm" if !rest.trim().is_empty() => {
                return self.permissions.remove_rule(rest);
            }
            "allow" => Behavior::Allow,
            "ask" => Behavior::Ask,
            "deny" => Behavior::Deny,
            _ => return USAGE.to_owned(),
        };
        let rest = rest.trim();
        let (rule, scope) = match rest.rsplit_once(char::is_whitespace) {
            Some((rule, "session")) => (rule, RuleScope::Session),
            Some((rule, "local")) => (rule, RuleScope::LocalSettings),
            Some((rule, "user")) => (rule, RuleScope::UserSettings),
            _ => (rest, RuleScope::LocalSettings),
        };
        if rule.trim().is_empty() {
            return USAGE.to_owned();
        }
        self.permissions.add_rule(behavior, rule, scope)
    }

    /// `/sandbox args`: what the person is told.
    pub fn sandbox(&self, args: &str) -> String {
        self.permissions.sandbox_command(args)
    }
}

const USAGE: &str =
    "Usage: /permissions [allow|ask|deny <rule> [session|local|user] | remove <rule>]";

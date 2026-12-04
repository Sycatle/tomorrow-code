//! `/permissions`, as Claude Code 2.1.330's command ("Manage allow & deny tool permission
//! rules"): the rules in force with the file of each and the working directories; a rule added
//! to the session, the project's `.tmrw/tmrw.local.jsonc` or the user's `tmrw.jsonc`; a rule
//! removed.

use tmrw_policy::Behavior;
use tmrw_tools::RuleScope;
use tmrw_tui::{BlockedCall, PermissionsDialog, RuleKind, RuleRow, RuleWhere};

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

    /// What the `/permissions` dialog shows.
    pub fn dialog(&self) -> PermissionsDialog {
        let (rules, dirs) = self.permissions.rule_rows();
        let of = |behavior: Behavior| {
            rules
                .iter()
                .filter(|(b, _, _)| *b == behavior)
                .map(|(_, text, origin)| RuleRow {
                    text: text.clone(),
                    origin: origin.clone(),
                })
                .collect()
        };
        PermissionsDialog {
            blocked: self
                .permissions
                .blocked()
                .rows()
                .into_iter()
                .map(|row| BlockedCall {
                    call: row.call,
                    reason: row.reason,
                })
                .collect(),
            allow: of(Behavior::Allow),
            ask: of(Behavior::Ask),
            deny: of(Behavior::Deny),
            workspace: dirs
                .into_iter()
                .map(|(text, origin)| RuleRow { text, origin })
                .collect(),
        }
    }

    /// Adds `rule` from the dialog: what the person is told.
    pub fn add(&self, kind: RuleKind, rule: &str, place: RuleWhere) -> String {
        let behavior = match kind {
            RuleKind::Allow => Behavior::Allow,
            RuleKind::Ask => Behavior::Ask,
            RuleKind::Deny => Behavior::Deny,
        };
        let scope = match place {
            RuleWhere::Local => RuleScope::LocalSettings,
            RuleWhere::User => RuleScope::UserSettings,
            RuleWhere::Session => RuleScope::Session,
        };
        self.permissions.add_rule(behavior, rule, scope)
    }

    /// Removes `rule` from the dialog: what the person is told.
    pub fn remove(&self, rule: &str) -> String {
        self.permissions.remove_rule(rule)
    }

    /// Grants the blocked calls of `rows`: the calls, and what the model reads.
    pub fn approve(&self, rows: &[usize], now: bool) -> Option<(Vec<String>, String)> {
        let approved = self.permissions.blocked().approve(rows, now)?;
        Some((approved.calls, approved.told))
    }

    /// `/sandbox args`: what the person is told.
    pub fn sandbox(&self, args: &str) -> String {
        self.permissions.sandbox_command(args)
    }
}

const USAGE: &str =
    "Usage: /permissions [allow|ask|deny <rule> [session|local|user] | remove <rule>]";

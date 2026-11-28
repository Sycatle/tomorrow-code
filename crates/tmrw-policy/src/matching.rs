//! Matching rules against the parts of a call, and what the mode decides when no rule does.

use std::path::Path;

use serde_json::Value;

use crate::path::Pattern;
use crate::rule::{Behavior, Match, Rule, Source, is_agent_tool};
use crate::units::{Access, Subject, Unit};
use crate::{Mode, Policy, bash, web};

/// What a rule says about a path.
enum PathRule {
    /// The tool, anywhere.
    Anywhere,
    /// `Edit(*)`: the tool inside the working directories.
    WorkingDirectories,
    /// Accepted, but never matches: `Write(docs/**)`, `Grep(src)`.
    Never,
    Unevaluable,
    Pattern(Pattern),
}

impl Policy {
    /// The first deny or ask rule that covers this part of the call, and whether it matched or
    /// could not be evaluated.
    pub(crate) fn hit(
        &self,
        behavior: Behavior,
        unit: &Unit,
        input: &Value,
    ) -> Option<(&Rule, Match)> {
        if let Subject::Path {
            access,
            requested,
            resolved,
        } = &unit.subject
        {
            return self.path_hit(behavior, unit, *access, [requested, resolved]);
        }
        self.rules
            .iter()
            .filter(|rule| rule.behavior == behavior && rule.names(&unit.tool))
            .map(|rule| (rule, self.rule_match(rule, unit, input)))
            .find(|(_, found)| *found != Match::No)
    }

    pub(crate) fn allowed_by_rule(&self, unit: &Unit, input: &Value) -> bool {
        let mut rules = self
            .rules
            .iter()
            .filter(|rule| rule.behavior == Behavior::Allow && rule.names(&unit.tool));
        if let Subject::Path {
            requested,
            resolved,
            ..
        } = &unit.subject
        {
            return rules.any(|rule| match self.path_rule(rule) {
                PathRule::Anywhere => true,
                PathRule::WorkingDirectories => {
                    self.in_working_directories(requested) && self.in_working_directories(resolved)
                }
                PathRule::Pattern(pattern) => [requested, resolved]
                    .into_iter()
                    .all(|path| pattern.matches_path(path) || pattern.matches_parent(path)),
                PathRule::Never | PathRule::Unevaluable => false,
            });
        }
        rules.any(|rule| self.rule_match(rule, unit, input) == Match::Yes)
    }

    /// `Some(reason)` when the mode does not allow this part of the call by itself.
    pub(crate) fn needs_approval(&self, tool: &str, unit: &Unit) -> Option<String> {
        if self.mode == Mode::BypassPermissions {
            return None;
        }
        let reason = match &unit.subject {
            Subject::Path {
                access,
                requested,
                resolved,
            } => {
                let readable = |path: &Path| {
                    self.in_working_directories(path)
                        || (*access == Access::Read
                            && self
                                .read_directories
                                .iter()
                                .any(|directory| path.starts_with(directory)))
                };
                let inside = readable(requested) && readable(resolved);
                let edits = *access == Access::Edit;
                if !inside {
                    format!(
                        "{tool} needs approval for {} outside the working directories",
                        requested.display()
                    )
                } else if edits && self.mode != Mode::AcceptEdits {
                    format!("{tool} needs approval to edit files")
                } else {
                    return None;
                }
            }
            Subject::Command(_) if self.mode == Mode::AcceptEdits => format!(
                "{tool} needs approval: acceptEdits approves file edits, not shell commands"
            ),
            Subject::Command(_) => format!("{tool} needs approval to run this command"),
            Subject::Domain(host) => format!("{tool} needs approval to fetch {host}"),
            // Launching a subagent is free: what it does is checked tool by tool, with these rules.
            // `TaskStop` only ends what the session started, `Skill` only loads instructions: what
            // a skill makes the model do is checked tool by tool.
            Subject::Opaque if matches!(tool, "TodoWrite" | "TaskStop" | "Skill") => return None,
            Subject::Opaque if is_agent_tool(tool) => return None,
            Subject::Opaque => format!("{tool} needs approval"),
            Subject::Missing => format!("{tool} needs approval: its input cannot be read"),
            Subject::Unanalyzable(why) => format!("{tool} needs approval: {why}"),
        };
        Some(reason)
    }

    fn in_working_directories(&self, path: &Path) -> bool {
        self.directories
            .iter()
            .any(|directory| path.starts_with(directory))
    }

    /// A rule that is not about a file path.
    fn rule_match(&self, rule: &Rule, unit: &Unit, input: &Value) -> Match {
        let Some(specifier) = rule.specifier.as_deref().map(str::trim) else {
            return Match::Yes;
        };
        if let Some((name, value)) = rule.parameter() {
            return rule.parameter_match(name, value, input);
        }
        if specifier == "*" {
            return Match::Yes;
        }
        match &unit.subject {
            Subject::Command(command) => {
                let forms = match rule.behavior {
                    Behavior::Allow => &command.allow_forms,
                    _ => &command.deny_forms,
                };
                flag(forms.iter().any(|form| bash::matches(specifier, form)))
            }
            Subject::Domain(host) => match specifier.strip_prefix("domain:") {
                Some(domain) => flag(web::domain_matches(domain, host)),
                None => Match::Unevaluable,
            },
            Subject::Unanalyzable(_) => Match::No,
            // `Agent(Explore)` names the agent type the call launches.
            Subject::Opaque if is_agent_tool(&rule.tool) && is_agent_tool(&unit.tool) => {
                let agent = input
                    .get("subagent_type")
                    .and_then(Value::as_str)
                    .unwrap_or("general-purpose");
                flag(bash::wildcard(specifier, agent))
            }
            // `Skill(name)` is exact, `Skill(name *)` takes the skill and the ones in its namespace.
            Subject::Opaque if rule.tool == "Skill" && unit.tool == "Skill" => {
                let skill = input.get("skill").and_then(Value::as_str);
                flag(
                    skill.is_some_and(|skill| {
                        skill_matches(specifier, skill.trim_start_matches('/'))
                    }),
                )
            }
            Subject::Path { .. } | Subject::Opaque | Subject::Missing => Match::Unevaluable,
        }
    }

    fn path_rule(&self, rule: &Rule) -> PathRule {
        let Some(specifier) = rule.specifier.as_deref().map(str::trim) else {
            return PathRule::Anywhere;
        };
        if specifier == "*" {
            return match rule.behavior {
                Behavior::Allow => PathRule::WorkingDirectories,
                _ => PathRule::Anywhere,
            };
        }
        // Claude Code accepts a path on these tools but only checks `Read` and `Edit` paths.
        if matches!(
            rule.tool.as_str(),
            "Write" | "NotebookEdit" | "MultiEdit" | "apply_patch" | "Glob" | "Grep"
        ) {
            return PathRule::Never;
        }
        let allow = rule.behavior == Behavior::Allow;
        match Pattern::new(
            specifier,
            &rule.anchor,
            &self.cwd,
            self.home.as_deref(),
            allow,
        ) {
            Some(pattern) => PathRule::Pattern(pattern),
            None => PathRule::Unevaluable,
        }
    }

    /// Deny and ask rules on a path. Rules of one source are read in order, so that `Read(!x)`
    /// carves `x` out of the rules above it, unless a directory above `x` is blocked whole. A
    /// path blocked either as requested or once symlinks are resolved is blocked.
    fn path_hit(
        &self,
        behavior: Behavior,
        unit: &Unit,
        access: Access,
        paths: [&std::path::PathBuf; 2],
    ) -> Option<(&Rule, Match)> {
        // A `Read` deny rule also stops edits of the same path.
        let covers = |rule: &Rule| {
            rule.names(&unit.tool)
                || (behavior == Behavior::Deny && access == Access::Edit && rule.tool == "Read")
        };
        let rules = self
            .rules
            .iter()
            .filter(|rule| rule.behavior == behavior && covers(rule))
            .map(|rule| (rule, self.path_rule(rule)))
            .collect::<Vec<_>>();
        if let Some((rule, _)) = rules
            .iter()
            .find(|(_, path_rule)| matches!(path_rule, PathRule::Unevaluable))
        {
            return Some((rule, Match::Unevaluable));
        }
        for source in Source::ALL {
            let group = rules.iter().filter(|(rule, _)| rule.source == source);
            for path in paths {
                if let Some(rule) = blocker(group.clone(), path) {
                    return Some((rule, Match::Yes));
                }
            }
        }
        None
    }
}

fn skill_matches(specifier: &str, skill: &str) -> bool {
    match specifier.strip_suffix(" *") {
        Some(prefix) => {
            skill == prefix
                || skill
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with(':'))
        }
        None => specifier == skill,
    }
}

fn flag(matched: bool) -> Match {
    match matched {
        true => Match::Yes,
        false => Match::No,
    }
}

fn blocker<'a: 'b, 'b>(
    group: impl Iterator<Item = &'b (&'a Rule, PathRule)>,
    path: &Path,
) -> Option<&'a Rule> {
    let mut blocker = None;
    let mut directory_blocked = false;
    for (rule, path_rule) in group {
        match path_rule {
            PathRule::Anywhere => blocker = Some(*rule),
            PathRule::Pattern(pattern) if !pattern.negated => {
                if pattern.matches_path(path) {
                    blocker = Some(*rule);
                }
                if pattern.matches_parent(path) {
                    blocker = Some(*rule);
                    directory_blocked = true;
                }
            }
            PathRule::Pattern(pattern) => {
                let carved = pattern.matches_path(path) || pattern.matches_parent(path);
                if carved && !directory_blocked {
                    blocker = None;
                }
            }
            PathRule::WorkingDirectories | PathRule::Never | PathRule::Unevaluable => {}
        }
    }
    blocker
}

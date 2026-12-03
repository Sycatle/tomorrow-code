//! Matching rules against the parts of a call.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::path::Pattern;
use crate::rule::{Behavior, Match, Rule, Source};
use crate::secret_path;
use crate::tool::ToolKind;
use crate::units::{Access, Subject, Unit};
use crate::web;
use crate::wildcard::wildcard;
use crate::workspace::Workspace;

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

impl PathRule {
    fn of(rule: &Rule, workspace: &Workspace) -> Self {
        let Some(specifier) = rule.specifier.as_deref() else {
            return Self::Anywhere;
        };
        // `Edit(replace_all:true)` is about a field of the call, not its path.
        if rule.parameter().is_some() {
            return Self::Never;
        }
        if specifier == "*" {
            return match rule.behavior {
                Behavior::Allow => Self::WorkingDirectories,
                _ => Self::Anywhere,
            };
        }
        // Claude Code accepts a path on these tools but only checks `Read` and `Edit` paths.
        if ToolKind::of(&rule.tool).ignores_path_specifier() {
            return Self::Never;
        }
        let context = workspace.pattern_context(&rule.anchor);
        match Pattern::new(specifier, context, rule.behavior) {
            Some(pattern) => Self::Pattern(pattern),
            None => Self::Unevaluable,
        }
    }
}

/// The paths the `Read` and `Edit` rules give the sandbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RulePaths {
    pub deny_read: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    pub allow_write: Vec<PathBuf>,
}

/// The rules of a policy, in the order they were added.
#[derive(Debug, Clone, Default)]
pub(crate) struct RuleSet(Vec<Rule>);

impl RuleSet {
    pub(crate) fn extend(&mut self, rules: impl IntoIterator<Item = Rule>) {
        self.0.extend(rules);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Rule> {
        self.0.iter()
    }

    /// Drops the rules of `behavior` written `text`; how many it dropped.
    pub(crate) fn remove(&mut self, behavior: Behavior, text: &str) -> usize {
        let before = self.0.len();
        self.0
            .retain(|rule| !(rule.behavior == behavior && rule.text == text));
        before - self.0.len()
    }

    /// The paths of the `Read` and `Edit` rules the sandbox takes, with no wildcard left once a
    /// trailing `/**` or `/*` is cut: what a deny `Read` rule hides, what a deny `Edit` rule
    /// keeps unwritten, and what an allow `Edit` rule of the user's own settings opens.
    pub(crate) fn sandbox_paths(&self, workspace: &Workspace) -> RulePaths {
        let mut paths = RulePaths::default();
        for rule in &self.0 {
            let edit = matches!(ToolKind::of(&rule.tool), ToolKind::Edit(_));
            let list = match rule.behavior {
                Behavior::Deny if rule.is_read_rule() => &mut paths.deny_read,
                Behavior::Deny if edit => &mut paths.deny_write,
                Behavior::Allow if edit && rule.source.loosens_sandbox() => &mut paths.allow_write,
                _ => continue,
            };
            let Some(specifier) = rule.specifier.as_deref() else {
                continue;
            };
            let mut text = specifier;
            while let Some(cut) = text.strip_suffix("/**").or_else(|| text.strip_suffix("/*")) {
                text = cut;
            }
            if text.is_empty() || text.contains(['*', '?', '[', '{', '!']) {
                continue;
            }
            let path = if let Some(absolute) = text.strip_prefix("//") {
                PathBuf::from("/").join(absolute)
            } else if let Some(rest) = text.strip_prefix("~/") {
                let Some(home) = workspace.home() else {
                    continue;
                };
                home.join(rest)
            } else if let Some(rest) = text.strip_prefix('/') {
                rule.anchor.join(rest)
            } else {
                workspace.absolute(text)
            };
            if !list.contains(&path) {
                list.push(path);
            }
        }
        paths
    }

    /// Whether a `Read` rule denies something.
    pub(crate) fn denies_reads(&self) -> bool {
        self.0
            .iter()
            .any(|rule| rule.behavior == Behavior::Deny && rule.is_read_rule())
    }

    /// The warnings of the rules, in the order they were added: see [`Rule::warning`].
    pub(crate) fn warnings(&self) -> Vec<String> {
        self.0.iter().filter_map(Rule::warning).collect()
    }

    /// The `WebFetch(domain:...)` rules of one behavior.
    pub(crate) fn fetch_domains(&self, behavior: Behavior) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .filter(move |rule| {
                rule.behavior == behavior && ToolKind::of(&rule.tool) == ToolKind::Web
            })
            .filter_map(|rule| rule.specifier.as_deref()?.strip_prefix("domain:"))
    }

    /// The first deny or ask rule that covers this part of the call, and whether it matched or
    /// could not be evaluated.
    pub(crate) fn hit(
        &self,
        behavior: Behavior,
        unit: &Unit,
        input: &Value,
        workspace: &Workspace,
    ) -> Option<(&Rule, Match)> {
        if let Subject::Path {
            access,
            requested,
            resolved,
        } = &unit.subject
        {
            return self.parameter_hit(behavior, unit, input).or_else(|| {
                self.path_hit(behavior, unit, *access, [requested, resolved], workspace)
            });
        }
        self.0
            .iter()
            .filter(|rule| rule.behavior == behavior && rule.names(&unit.tool))
            .map(|rule| (rule, rule_match(rule, unit, input)))
            .find(|(_, found)| *found != Match::No)
    }

    pub(crate) fn allowed_by_rule(
        &self,
        unit: &Unit,
        input: &Value,
        workspace: &Workspace,
    ) -> bool {
        let mut rules = self
            .0
            .iter()
            .filter(|rule| rule.behavior == Behavior::Allow && rule.names(&unit.tool));
        if let Subject::Path {
            requested,
            resolved,
            ..
        } = &unit.subject
        {
            return rules.any(|rule| match PathRule::of(rule, workspace) {
                PathRule::Anywhere => true,
                PathRule::WorkingDirectories => {
                    workspace.in_working_directories(requested)
                        && workspace.in_working_directories(resolved)
                }
                PathRule::Pattern(pattern) => [requested, resolved]
                    .into_iter()
                    .all(|path| pattern.matches_path(path) || pattern.matches_parent(path)),
                PathRule::Never | PathRule::Unevaluable => false,
            });
        }
        rules.any(|rule| rule_match(rule, unit, input) == Match::Yes)
    }

    /// Whether an allow rule of `Read` names the file of this part of the call itself, as
    /// requested or through its links, without a wildcard: the consent a file that looks like it
    /// holds secrets needs (#70).
    pub(crate) fn names_file(&self, unit: &Unit, workspace: &Workspace) -> bool {
        let Subject::Path {
            requested,
            resolved,
            ..
        } = &unit.subject
        else {
            return false;
        };
        self.0
            .iter()
            .filter(|rule| rule.behavior == Behavior::Allow && rule.is_read_rule())
            .filter(|rule| {
                rule.specifier
                    .as_deref()
                    .is_some_and(|spec| !spec.contains(secret_path::LITERAL_BREAKERS))
            })
            .any(|rule| match PathRule::of(rule, workspace) {
                PathRule::Pattern(pattern) => [requested, resolved]
                    .into_iter()
                    .any(|path| pattern.matches_path(path)),
                _ => false,
            })
    }

    /// Deny and ask `Tool(param:value)` rules of a file tool, which look at a field of the call
    /// rather than at its path.
    fn parameter_hit(
        &self,
        behavior: Behavior,
        unit: &Unit,
        input: &Value,
    ) -> Option<(&Rule, Match)> {
        self.0
            .iter()
            .filter(|rule| rule.behavior == behavior && rule.names(&unit.tool))
            .find_map(|rule| {
                let (name, value) = rule.parameter()?;
                let found = rule.parameter_match(name, value, input);
                (found != Match::No).then_some((rule, found))
            })
    }

    /// Deny and ask rules on a path. Rules of one source are read in order, so that `Read(!x)`
    /// carves `x` out of the rules above it, unless a directory above `x` is blocked whole. A
    /// path blocked either as requested or once symlinks are resolved is blocked.
    fn path_hit(
        &self,
        behavior: Behavior,
        unit: &Unit,
        access: Access,
        paths: [&PathBuf; 2],
        workspace: &Workspace,
    ) -> Option<(&Rule, Match)> {
        // A `Read` deny rule also stops edits of the same path.
        let covers = |rule: &Rule| {
            rule.names(&unit.tool)
                || (behavior == Behavior::Deny && access == Access::Edit && rule.is_read_rule())
        };
        let rules = self
            .0
            .iter()
            .filter(|rule| rule.behavior == behavior && covers(rule))
            .map(|rule| (rule, PathRule::of(rule, workspace)))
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

/// A rule that is not about a file path.
fn rule_match(rule: &Rule, unit: &Unit, input: &Value) -> Match {
    let Some(specifier) = rule.specifier.as_deref() else {
        return Match::Yes;
    };
    if let Some((name, value)) = rule.parameter() {
        return rule.parameter_match(name, value, input);
    }
    if specifier == "*" {
        return Match::Yes;
    }
    let (rule_kind, kind) = (ToolKind::of(&rule.tool), ToolKind::of(&unit.tool));
    match &unit.subject {
        Subject::Command(command) => flag(match rule.behavior {
            Behavior::Allow => command.matches_allow(specifier),
            _ => command.matches_deny(specifier),
        }),
        Subject::Domain(host) => match specifier.strip_prefix("domain:") {
            Some(domain) => flag(web::domain_matches(domain, host)),
            None => Match::Unevaluable,
        },
        Subject::Unanalyzable(_) => Match::No,
        // `Agent(Explore)` names the agent type the call launches.
        Subject::Opaque if rule_kind == ToolKind::Agent && kind == ToolKind::Agent => {
            let agent = input
                .get("subagent_type")
                .and_then(Value::as_str)
                .unwrap_or("general-purpose");
            flag(wildcard(specifier, agent))
        }
        // `Skill(name)` is exact, `Skill(name *)` takes the skill and the ones in its namespace.
        Subject::Opaque if rule_kind == ToolKind::Skill && kind == ToolKind::Skill => {
            let skill = input.get("skill").and_then(Value::as_str);
            flag(skill.is_some_and(|skill| skill_matches(specifier, skill.trim_start_matches('/'))))
        }
        Subject::Path { .. } | Subject::Opaque | Subject::Missing => Match::Unevaluable,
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
            PathRule::Pattern(pattern) if !pattern.is_negated() => {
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

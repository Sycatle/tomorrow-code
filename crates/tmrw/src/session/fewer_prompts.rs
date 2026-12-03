//! `/fewer-permission-prompts`, as Claude Code 2.1.330's command ("Pre-approve safe read-only
//! commands based on your usage"), deterministic: the Bash and MCP calls the journal holds for
//! the project that the rules in force would ask about and the policy knows to only read, most
//! frequent first, as allow rules; `apply` writes the chosen ones to the project's
//! `.tmrw/tmrw.jsonc`. No model is called.

use std::collections::HashMap;
use std::path::PathBuf;

use super::permissions::Permissions;

/// Most rules proposed at once.
const LIMIT: usize = 20;

#[derive(Clone)]
pub struct FewerPrompts {
    permissions: Permissions,
    journal: PathBuf,
    cwd: PathBuf,
}

impl FewerPrompts {
    pub fn new(permissions: Permissions, journal: PathBuf, cwd: PathBuf) -> Self {
        Self {
            permissions,
            journal,
            cwd,
        }
    }

    /// `/fewer-permission-prompts [apply <numbers>|all]`: what the person is told.
    pub fn command(&self, args: &str) -> String {
        let proposals = match self.proposals() {
            Ok(proposals) => proposals,
            Err(error) => return format!("Cannot read the journal: {error}"),
        };
        let args = args.trim();
        let Some(choice) = args.strip_prefix("apply") else {
            return Self::listing(&proposals);
        };
        let choice = choice.trim();
        let chosen: Vec<&(String, usize)> = if choice == "all" {
            proposals.iter().collect()
        } else {
            choice
                .split([',', ' '])
                .filter_map(|n| n.trim().parse::<usize>().ok())
                .filter_map(|n| proposals.get(n.checked_sub(1)?))
                .collect()
        };
        if chosen.is_empty() {
            return "Usage: /fewer-permission-prompts [apply <numbers>|all]".to_owned();
        }
        let lines: Vec<String> = chosen
            .iter()
            .map(|(rule, _)| match self.permissions.keep_in_project(rule) {
                Ok(()) => format!("Allowed {rule}"),
                Err(error) => error,
            })
            .collect();
        format!(
            "{}\nSaved in {}",
            lines.join("\n"),
            self.cwd.join(".tmrw/tmrw.jsonc").display()
        )
    }

    fn listing(proposals: &[(String, usize)]) -> String {
        if proposals.is_empty() {
            return "No read-only command or MCP call of this project asks for approval."
                .to_owned();
        }
        let mut lines = vec![
            "Read-only calls of this project that ask for approval, most used first:".to_owned(),
        ];
        lines.extend(
            proposals
                .iter()
                .enumerate()
                .map(|(i, (rule, count))| format!("{}. {rule} ({count} calls)", i + 1)),
        );
        lines.push("Allow some with /fewer-permission-prompts apply 1,3 (or all).".to_owned());
        lines.join("\n")
    }

    /// The allow rules to propose and how many calls each stands for, most frequent first.
    fn proposals(&self) -> Result<Vec<(String, usize)>, String> {
        let journal = tmrw_store::Journal::open(&self.journal).map_err(|e| e.to_string())?;
        let calls = journal
            .shell_and_mcp_calls(&self.cwd.to_string_lossy())
            .map_err(|e| e.to_string())?;
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (tool, input) in calls {
            if !self.permissions.asks_read_only(&tool, &input) {
                continue;
            }
            if let Some(rule) = super::rules::rule_for(&tool, &input, &self.cwd) {
                *counts.entry(rule).or_default() += 1;
            }
        }
        let mut proposals: Vec<_> = counts.into_iter().collect();
        proposals.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        proposals.truncate(LIMIT);
        Ok(proposals)
    }
}

//! What refused a call: the reason a client reads beside the text of the refusal.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What refused a call before it ran, or stopped it. `stream-json` gives it as the `refusal` of
/// each entry of `permission_denials`, an extension that the clients of Claude Code ignore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum Refusal {
    /// A deny rule: its text, and the settings file that holds it; none for a rule of the
    /// command line, of a hook or of a skill.
    Rule {
        rule: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<PathBuf>,
    },
    /// A `PreToolUse` or `PermissionRequest` hook.
    Hook,
    /// The network rules of the sandbox.
    Sandbox,
    /// The person said no.
    Person,
    /// The MCP tool of `--permission-prompt-tool` said no, or gave no answer it could read.
    PromptTool,
    /// The permission mode: `dontAsk` refuses what would ask, plan mode holds a change.
    Mode,
    /// The call needs an answer and nobody can give it: `-p` without a prompt tool.
    Unanswered,
    /// The judge of the gray zone, in mode `on`, refused it, for this reason (#73).
    Judge { reason: String },
    /// The rest of the policy: settings it cannot read, a file no call may change, the working
    /// directories as a wall.
    Policy,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_refusal_names_its_source_and_a_rule_its_file() {
        let rule = Refusal::Rule {
            rule: "Bash(rm:*)".into(),
            file: Some("/p/.claude/settings.json".into()),
        };
        assert_eq!(
            serde_json::to_value(&rule).unwrap(),
            json!({ "source": "rule", "rule": "Bash(rm:*)", "file": "/p/.claude/settings.json" })
        );
        let cli = Refusal::Rule {
            rule: "Read".into(),
            file: None,
        };
        assert_eq!(
            serde_json::to_value(&cli).unwrap(),
            json!({ "source": "rule", "rule": "Read" })
        );
        assert_eq!(
            serde_json::to_value(Refusal::PromptTool).unwrap(),
            json!({ "source": "prompt_tool" })
        );
    }
}

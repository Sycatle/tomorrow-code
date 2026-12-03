//! How Claude Code reads what one hook answered: its exit code, then its stdout as JSON output
//! or plain text, validated against the output schema.

use serde_json::{Map, Value};

use crate::event::HookEvent;
use crate::handler::Response;

/// The fields of the JSON output that make an object an answer of a hook.
const OUTPUT_FIELDS: [&str; 8] = [
    "continue",
    "stopReason",
    "suppressOutput",
    "systemMessage",
    "decision",
    "reason",
    "hookSpecificOutput",
    "terminalSequence",
];

/// The top-level `decision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TopDecision {
    /// Deprecated on `PreToolUse`, where it means `allow`.
    Approve,
    Block,
}

/// A JSON output that passed validation.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Output {
    /// `continue: false`, with its `stopReason`.
    pub(crate) stop: Option<String>,
    pub(crate) system_message: Option<String>,
    pub(crate) decision: Option<TopDecision>,
    pub(crate) reason: Option<String>,
    /// `hookSpecificOutput`, without its `hookEventName`; empty when absent.
    pub(crate) specific: Map<String, Value>,
}

impl Output {
    /// Validates `object` as the output of a hook of `event`.
    fn parse(object: Map<String, Value>, event: HookEvent) -> Result<Self, String> {
        let string = |key: &str| -> Result<Option<String>, String> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text.clone())),
                Some(_) => Err(format!("{key}: expected string")),
            }
        };
        let proceed = match object.get("continue") {
            None | Some(Value::Null) => true,
            Some(Value::Bool(proceed)) => *proceed,
            Some(_) => return Err("continue: expected boolean".into()),
        };
        if let Some(value) = object.get("suppressOutput")
            && !value.is_boolean()
            && !value.is_null()
        {
            return Err("suppressOutput: expected boolean".into());
        }
        let stop_reason = string("stopReason")?;
        let decision = match string("decision")?.as_deref() {
            None => None,
            Some("approve") => Some(TopDecision::Approve),
            Some("block") => Some(TopDecision::Block),
            Some(other) => {
                return Err(format!(
                    "Unknown hook decision type: {other}. Valid types are: approve, block"
                ));
            }
        };
        let specific = match object.get("hookSpecificOutput") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(specific)) => {
                let mut specific = specific.clone();
                let named = specific.remove("hookEventName");
                let named = named.as_ref().and_then(Value::as_str).unwrap_or_default();
                if named != event.name() {
                    return Err(format!(
                        "Hook returned incorrect event name: expected '{}' but got '{named}'. \
                         Full stdout: {}",
                        event.name(),
                        serde_json::to_string_pretty(&Value::Object(object.clone()))
                            .unwrap_or_default()
                    ));
                }
                validate_specific(&specific, event)?;
                specific
            }
            Some(_) => return Err("hookSpecificOutput: expected object".into()),
        };
        Ok(Self {
            stop: (!proceed).then(|| stop_reason.unwrap_or_default()),
            system_message: string("systemMessage")?,
            decision,
            reason: string("reason")?,
            specific,
        })
    }

    pub(crate) fn specific_str(&self, key: &str) -> Option<&str> {
        self.specific.get(key).and_then(Value::as_str)
    }
}

/// The values of `hookSpecificOutput` that Claude Code rejects.
fn validate_specific(specific: &Map<String, Value>, event: HookEvent) -> Result<(), String> {
    for key in ["additionalContext", "permissionDecisionReason"] {
        if specific.get(key).is_some_and(|value| !value.is_string()) {
            return Err(format!("hookSpecificOutput.{key}: expected string"));
        }
    }
    // `PreModelSwitch` takes the decisions of `PreToolUse` but `defer`.
    let decisions: &[&str] = match event {
        HookEvent::PreToolUse | HookEvent::PreSkillShellCommand => {
            &["allow", "deny", "ask", "defer"]
        }
        HookEvent::PreModelSwitch => &["allow", "deny", "ask"],
        _ => &[],
    };
    if !decisions.is_empty()
        && let Some(decision) = specific.get("permissionDecision")
        && !decision
            .as_str()
            .is_some_and(|decision| decisions.contains(&decision))
    {
        return Err(format!(
            "Unknown hook permissionDecision type: {}. Valid types are: {}",
            decision
                .as_str()
                .map_or_else(|| decision.to_string(), str::to_owned),
            decisions.join(", ")
        ));
    }
    if let Some(paths) = specific.get("watchPaths")
        && !paths
            .as_array()
            .is_some_and(|paths| paths.iter().all(Value::is_string))
    {
        return Err("hookSpecificOutput.watchPaths: expected array of strings".into());
    }
    if specific
        .get("updatedInput")
        .is_some_and(|input| !input.is_object())
    {
        return Err("hookSpecificOutput.updatedInput: expected object".into());
    }
    if event == HookEvent::PermissionRequest
        && let Some(decision) = specific.get("decision")
    {
        let behavior = decision.get("behavior").and_then(Value::as_str);
        if !matches!(behavior, Some("allow" | "deny")) {
            return Err("hookSpecificOutput.decision.behavior: expected allow or deny".into());
        }
    }
    Ok(())
}

/// What a hook printed on stdout, read the way Claude Code reads it.
enum Stdout {
    /// One JSON object and nothing around it but whitespace.
    Json(Map<String, Value>),
    /// Anything that does not start with `{` and end with `}`, a JSON array, lines of JSON none
    /// of which sets an output field. Empty when nothing was printed.
    Plain(String),
    /// Starts with `{` and ends with `}` without being one valid object.
    Unparsable(String),
}

impl Stdout {
    fn classify(stdout: &str) -> Self {
        let text = stdout.trim();
        if !(text.starts_with('{') && text.ends_with('}')) {
            return Self::Plain(text.to_owned());
        }
        let error = match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(object)) => return Self::Json(object),
            Ok(_) => return Self::Plain(text.to_owned()),
            Err(error) => error,
        };
        let lines = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line.trim()).ok())
            .collect::<Option<Vec<_>>>();
        match lines {
            Some(lines) if lines.len() > 1 => {
                let sets_a_field = lines.iter().any(|line| {
                    line.as_object()
                        .is_some_and(|object| OUTPUT_FIELDS.iter().any(|f| object.contains_key(*f)))
                });
                match sets_a_field {
                    true => Self::Unparsable(
                        "several JSON values on stdout: print the output object alone".into(),
                    ),
                    false => Self::Plain(text.to_owned()),
                }
            }
            _ => Self::Unparsable(error.to_string()),
        }
    }
}

/// What one hook's run comes to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reply {
    /// It succeeded: its JSON output applies, or its plain stdout (empty when it printed none).
    Success {
        output: Option<Output>,
        plain: String,
    },
    /// Exit code 2: `reason` is `[<command>]: <stderr>`. The JSON output, when valid, is still
    /// read.
    Blocking {
        reason: String,
        output: Option<Output>,
    },
    /// A non-blocking error: the action goes ahead. The message is the notice's.
    Error(String),
    /// A failure of a hook with `onFailure: "block"`: it does what exit code 2 does on the
    /// event, and denies on `PermissionRequest`.
    Failure(String),
}

/// Reads `response`, the run of hook `label` on `event`. `block_on_failure` is its
/// `onFailure: "block"` where the event honors it.
pub(crate) fn read(
    event: HookEvent,
    response: Response,
    label: &str,
    block_on_failure: bool,
) -> Reply {
    let failed = |what: &str, detail: &str| match block_on_failure {
        true => Reply::Failure(
            format!("[{label}]: {what}; blocking because onFailure is \"block\"\n{detail}")
                .trim_end()
                .to_owned(),
        ),
        false => Reply::Error(
            format!("{what}: {detail}")
                .trim_end_matches([':', ' '])
                .to_owned(),
        ),
    };
    let (code, stdout, stderr) = match response {
        // A model switch does not go ahead on a hook that did not answer.
        Response::TimedOut if event == HookEvent::PreModelSwitch => {
            return Reply::Failure(format!(
                "PreModelSwitch hook {label} did not respond before its timeout"
            ));
        }
        Response::TimedOut => return failed("timed out", ""),
        Response::Failed(detail) => return failed("failed", &detail),
        Response::Exited {
            code,
            stdout,
            stderr,
        } => (code, stdout, stderr),
    };
    let parsed = match Stdout::classify(&stdout) {
        Stdout::Json(object) => match Output::parse(object, event) {
            Ok(output) => Parsed::Valid(output),
            Err(error) => Parsed::Invalid(error),
        },
        Stdout::Plain(text) => Parsed::Plain(text),
        Stdout::Unparsable(error) => Parsed::Invalid(error),
    };
    // Claude Code keeps stderr as it is, final newline included.
    let stderr_or_none = match stderr.trim() {
        "" => "No stderr output",
        _ => stderr.as_str(),
    };
    match (code, parsed) {
        (Some(0), Parsed::Valid(output)) => Reply::Success {
            output: Some(output),
            plain: String::new(),
        },
        (Some(0), Parsed::Plain(plain)) => Reply::Success {
            output: None,
            plain,
        },
        (Some(0), Parsed::Invalid(error)) => failed("failed", &error),
        (Some(2), parsed) => Reply::Blocking {
            reason: format!("[{label}]: {stderr_or_none}"),
            output: match parsed {
                Parsed::Valid(output) => Some(output),
                _ => None,
            },
        },
        (_, Parsed::Valid(output)) if !block_on_failure => Reply::Success {
            output: Some(output),
            plain: String::new(),
        },
        (code, Parsed::Valid(_)) => {
            let status = code.map_or_else(|| "a signal".to_owned(), |code| code.to_string());
            failed("failed", &format!("exit code {status}\n{}", stderr.trim()))
        }
        (_, Parsed::Invalid(error)) => failed("failed", &error),
        (_, Parsed::Plain(_)) if block_on_failure => failed("failed", stderr.trim()),
        (_, Parsed::Plain(_)) => Reply::Error(format!(
            "Failed with non-blocking status code: {stderr_or_none}"
        )),
    }
}

/// Stdout once read against the output schema.
enum Parsed {
    Valid(Output),
    Invalid(String),
    Plain(String),
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn exited(code: i32, stdout: &str, stderr: &str) -> Response {
        Response::Exited {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    fn pre(response: Response) -> Reply {
        read(HookEvent::PreToolUse, response, "guard.sh", false)
    }

    #[test]
    fn exit_0_with_one_object_applies_its_fields() {
        let reply = pre(exited(
            0,
            "  {\"hookSpecificOutput\": {\"hookEventName\": \"PreToolUse\",\n \
             \"permissionDecision\": \"deny\"}}\n",
            "",
        ));
        let Reply::Success {
            output: Some(output),
            ..
        } = reply
        else {
            panic!("{reply:?}");
        };
        assert_eq!(output.specific_str("permissionDecision"), Some("deny"));
    }

    #[test]
    fn exit_0_with_text_an_array_or_json_lines_without_fields_is_plain_text() {
        for stdout in ["hello", "[1, 2]", "{\"a\":1}\n{\"b\":2}", "{ no json", ""] {
            let reply = pre(exited(0, stdout, ""));
            match stdout {
                "{ no json" => assert!(matches!(reply, Reply::Success { .. }), "{reply:?}"),
                _ => assert!(
                    matches!(&reply, Reply::Success { output: None, plain } if plain == stdout.trim()),
                    "{stdout}: {reply:?}"
                ),
            }
        }
    }

    #[test]
    fn an_unparsable_or_invalid_object_is_a_non_blocking_error() {
        assert!(matches!(
            pre(exited(0, "{ not json }", "")),
            Reply::Error(_)
        ));
        assert!(matches!(
            pre(exited(0, "{\"continue\":\"no\"}", "")),
            Reply::Error(_)
        ));
        let Reply::Error(message) = pre(exited(0, "{\"decision\":\"maybe\"}", "")) else {
            panic!("invalid decision");
        };
        assert!(
            message.contains("Unknown hook decision type: maybe"),
            "{message}"
        );
        let wrong = json!({"hookSpecificOutput": {"hookEventName": "PostToolUse"}}).to_string();
        let Reply::Error(message) = pre(exited(0, &wrong, "")) else {
            panic!("wrong event");
        };
        assert!(
            message.contains("expected 'PreToolUse' but got 'PostToolUse'"),
            "{message}"
        );
        let two = "{\"decision\":\"block\"}\n{\"a\":1}";
        assert!(matches!(pre(exited(0, two, "")), Reply::Error(_)));
    }

    #[test]
    fn exit_2_blocks_with_stderr_and_still_reads_valid_json() {
        assert_eq!(
            pre(exited(2, "", "Blocked: rm is not allowed\n")),
            Reply::Blocking {
                reason: "[guard.sh]: Blocked: rm is not allowed\n".into(),
                output: None,
            }
        );
        let Reply::Blocking { reason, output } = pre(exited(2, "{\"reason\":\"r\"}", "")) else {
            panic!("blocks");
        };
        assert_eq!(reason, "[guard.sh]: No stderr output");
        assert_eq!(output.unwrap().reason.as_deref(), Some("r"));
    }

    #[test]
    fn another_exit_code_is_a_non_blocking_error_unless_valid_json_decides() {
        assert_eq!(
            pre(exited(1, "", "something broke")),
            Reply::Error("Failed with non-blocking status code: something broke".into())
        );
        let json = "{\"systemMessage\":\"hi\"}";
        assert!(matches!(
            pre(exited(1, json, "")),
            Reply::Success {
                output: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn with_on_failure_block_every_failure_blocks_and_says_why() {
        let block = |response| read(HookEvent::PreToolUse, response, "node check.js", true);
        assert_eq!(
            block(Response::TimedOut),
            Reply::Failure(
                "[node check.js]: timed out; blocking because onFailure is \"block\"".into()
            )
        );
        let Reply::Failure(message) = block(exited(1, "", "Error: Cannot find module")) else {
            panic!("exit 1 fails");
        };
        assert_eq!(
            message,
            "[node check.js]: failed; blocking because onFailure is \"block\"\nError: Cannot \
             find module"
        );
        let allow = json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}});
        assert!(matches!(
            block(exited(1, &allow.to_string(), "")),
            Reply::Failure(_)
        ));
        assert!(matches!(
            block(exited(0, "plain text", "")),
            Reply::Success { .. }
        ));
        assert!(matches!(
            block(Response::Failed("spawn".into())),
            Reply::Failure(_)
        ));
    }

    #[test]
    fn continue_false_carries_its_stop_reason() {
        let Reply::Success {
            output: Some(output),
            ..
        } = pre(exited(
            0,
            "{\"continue\":false,\"stopReason\":\"Build failed\"}",
            "",
        ))
        else {
            panic!("valid");
        };
        assert_eq!(output.stop.as_deref(), Some("Build failed"));
    }
}

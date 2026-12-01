//! The `hooks` of the settings files: events, matcher groups and hook handlers, read at the
//! protocol of Claude Code.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use tmrw_policy::Source;

use crate::command::CommandHook;
use crate::event::HookEvent;
use crate::handler::Handler;
use crate::matcher::Matcher;

/// Where a hook was defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A settings file: user, project or local.
    Settings(Source),
}

/// How a hook runs against the action that fired it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// The action waits for it.
    Blocking,
    /// `async: true`: in the background, it neither blocks nor decides.
    Async,
    /// `asyncRewake: true`: in the background, and wakes the model on exit code 2.
    AsyncRewake,
}

/// One hook handler of the configuration, with its common fields.
#[derive(Debug, Clone)]
pub(crate) struct Hook {
    pub(crate) handler: Arc<dyn Handler>,
    /// `if`: a permission rule the call must match.
    pub(crate) condition: Option<String>,
    pub(crate) timeout: Option<Duration>,
    pub(crate) block_on_failure: bool,
    pub(crate) mode: Mode,
    pub(crate) origin: Origin,
}

/// A matcher group of one event.
#[derive(Debug, Clone)]
pub(crate) struct Group {
    pub(crate) event: HookEvent,
    pub(crate) matcher: Matcher,
    pub(crate) hooks: Vec<Hook>,
}

/// The hooks of a session, from every settings file, in the order they were added.
#[derive(Debug, Clone, Default)]
pub struct HookSet {
    groups: Vec<Group>,
    /// `disableAllHooks` of the most specific file that sets it.
    disabled: bool,
}

impl HookSet {
    /// Adds the `hooks` and `disableAllHooks` of a settings file, given from the least specific
    /// file to the most. Returns a warning for each entry that cannot be used; the others are
    /// kept.
    pub fn add_settings(&mut self, origin: Origin, settings: &Value) -> Vec<String> {
        if let Some(disabled) = settings.get("disableAllHooks").and_then(Value::as_bool) {
            self.disabled = disabled;
        }
        let mut warnings = Vec::new();
        match settings.get("hooks") {
            None | Some(Value::Null) => {}
            Some(Value::Object(events)) => {
                for (name, groups) in events {
                    self.add_event(origin, name, groups, &mut warnings);
                }
            }
            Some(_) => warnings.push("`hooks` must be an object".into()),
        }
        warnings
    }

    fn add_event(
        &mut self,
        origin: Origin,
        name: &str,
        groups: &Value,
        warnings: &mut Vec<String>,
    ) {
        let Some(event) = HookEvent::parse(name) else {
            warnings.push(format!("unknown hook event `{name}`"));
            return;
        };
        let Some(groups) = groups.as_array() else {
            warnings.push(format!("hooks.{name} must be a list of matcher groups"));
            return;
        };
        for group in groups {
            let Some(group) = group.as_object() else {
                warnings.push(format!("hooks.{name}: a matcher group must be an object"));
                continue;
            };
            let matcher = group.get("matcher").and_then(Value::as_str);
            let hooks = group
                .get("hooks")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .filter_map(|hook| match parse_hook(hook, origin) {
                    Ok(hook) => Some(hook),
                    Err(error) => {
                        warnings.push(format!("hooks.{name}: {error}"));
                        None
                    }
                })
                .collect::<Vec<_>>();
            if !hooks.is_empty() {
                self.groups.push(Group {
                    event,
                    matcher: Matcher::new(matcher, event.matcher_kind()),
                    hooks,
                });
            }
        }
    }

    /// `disableAllHooks` is set: no hook runs.
    pub fn disabled(&self) -> bool {
        self.disabled
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub(crate) fn groups(&self) -> &[Group] {
        &self.groups
    }
}

fn parse_hook(hook: &Value, origin: Origin) -> Result<Hook, String> {
    let hook = hook.as_object().ok_or("a hook handler must be an object")?;
    let kind = hook
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("command");
    let handler = handler(kind, hook)?;
    let flag = |key: &str| hook.get(key).and_then(Value::as_bool) == Some(true);
    let timeout = match hook.get("timeout") {
        None | Some(Value::Null) => None,
        Some(seconds) => Some(
            seconds
                .as_f64()
                .filter(|seconds| *seconds > 0.0 && seconds.is_finite())
                .map(Duration::from_secs_f64)
                .ok_or("`timeout` must be a positive number of seconds")?,
        ),
    };
    let block_on_failure = match hook.get("onFailure").and_then(Value::as_str) {
        None | Some("continue") => false,
        Some("block") => true,
        Some(other) => {
            return Err(format!(
                "`onFailure` must be continue or block, not {other}"
            ));
        }
    };
    // Only command hooks run in the background.
    let mode = match kind {
        "command" if flag("asyncRewake") => Mode::AsyncRewake,
        "command" if flag("async") => Mode::Async,
        _ => Mode::Blocking,
    };
    Ok(Hook {
        handler,
        condition: hook.get("if").and_then(Value::as_str).map(str::to_owned),
        timeout,
        block_on_failure,
        mode,
        origin,
    })
}

/// The handler of a hook of type `kind`: the one place that knows every type.
fn handler(kind: &str, hook: &Map<String, Value>) -> Result<Arc<dyn Handler>, String> {
    match kind {
        "command" => {
            let command = hook
                .get("command")
                .and_then(Value::as_str)
                .filter(|command| !command.is_empty())
                .ok_or("a command hook needs `command`")?;
            let args = match hook.get("args") {
                None | Some(Value::Null) => None,
                Some(args) => Some(
                    args.as_array()
                        .and_then(|args| {
                            args.iter()
                                .map(|arg| arg.as_str().map(str::to_owned))
                                .collect::<Option<Vec<_>>>()
                        })
                        .ok_or("`args` must be a list of strings")?,
                ),
            };
            Ok(Arc::new(CommandHook::new(command.to_owned(), args)))
        }
        "http" | "mcp_tool" | "prompt" | "agent" => {
            Err(format!("hooks of type `{kind}` do not run in tmrw yet"))
        }
        other => Err(format!("unknown hook type `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn groups_handlers_and_their_fields_are_read() {
        let mut set = HookSet::default();
        let warnings = set.add_settings(
            Origin::Settings(Source::Project),
            &json!({"hooks": {
                "PreToolUse": [{"matcher": "Bash", "hooks": [{
                    "type": "command", "command": "guard.sh", "if": "Bash(rm *)",
                    "timeout": 5, "onFailure": "block", "statusMessage": "Checking"
                }]}],
                "PostToolUse": [{"hooks": [{"command": "lint", "async": true}]}]
            }}),
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let groups = set.groups();
        assert_eq!(groups.len(), 2);
        let pre = groups
            .iter()
            .find(|g| g.event == HookEvent::PreToolUse)
            .unwrap();
        let post = groups
            .iter()
            .find(|g| g.event == HookEvent::PostToolUse)
            .unwrap();
        let guard = &pre.hooks[0];
        assert_eq!(guard.condition.as_deref(), Some("Bash(rm *)"));
        assert_eq!(guard.timeout, Some(Duration::from_secs(5)));
        assert!(guard.block_on_failure);
        assert_eq!(guard.handler.label(), "guard.sh");
        assert_eq!(post.hooks[0].mode, Mode::Async);
    }

    #[test]
    fn a_bad_entry_is_told_and_the_others_are_kept() {
        let mut set = HookSet::default();
        let warnings = set.add_settings(
            Origin::Settings(Source::User),
            &json!({"hooks": {
                "PreToolUse": [{"hooks": [{"type": "command"}, {"command": "ok"}]}],
                "NoSuchEvent": [],
                "Stop": [{"hooks": [{"type": "magic", "command": "x"}]}]
            }}),
        );
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert_eq!(set.groups().len(), 1);
    }

    #[test]
    fn the_most_specific_disable_all_hooks_wins() {
        let mut set = HookSet::default();
        set.add_settings(
            Origin::Settings(Source::User),
            &json!({"disableAllHooks": true}),
        );
        assert!(set.disabled());
        set.add_settings(
            Origin::Settings(Source::Project),
            &json!({"disableAllHooks": false}),
        );
        assert!(!set.disabled());
        set.add_settings(Origin::Settings(Source::Local), &json!({}));
        assert!(!set.disabled());
    }
}

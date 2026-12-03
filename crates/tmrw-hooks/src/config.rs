//! The `hooks` of the settings files: events, matcher groups and hook handlers, read at the
//! protocol of Claude Code.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};
use tmrw_policy::Source;

use crate::callback::{CallbackHook, HostCaller};
use crate::command::CommandHook;
use crate::event::HookEvent;
use crate::handler::Handler;
use crate::http::HttpHook;
use crate::matcher::Matcher;
use crate::mcp::McpToolHook;
use crate::model::ModelHook;

/// Where a hook was defined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// A settings file: user, project or local.
    Settings(Source),
    /// The `hooks/hooks.json` of an enabled plugin, by its id (`name@marketplace`).
    Plugin(Arc<str>),
    /// The frontmatter of a skill, by its name: its hooks run once it is invoked.
    Skill(Arc<str>),
    /// The frontmatter of an agent, by its name: its hooks run while it does.
    Agent(Arc<str>),
}

/// An enabled plugin of Claude Code, as installed: an absolute root, and the files a manifest
/// names only below it.
#[derive(Debug, Clone)]
pub struct Plugin {
    /// `name@marketplace`.
    id: String,
    /// `CLAUDE_PLUGIN_ROOT`: where it is installed, absolute.
    root: PathBuf,
    /// `CLAUDE_PLUGIN_DATA`: its data that outlives its updates.
    data: PathBuf,
    /// Its `pluginConfigs` options: `${user_config.KEY}` and `CLAUDE_PLUGIN_OPTION_KEY`.
    options: Vec<(String, String)>,
}

impl Plugin {
    /// # Errors
    /// The root or the data folder is not absolute.
    pub fn new(id: &str, root: &Path, data: &Path) -> Result<Self, String> {
        if !root.is_absolute() || !data.is_absolute() {
            return Err(format!(
                "its installPath {} and data folder {} must be absolute",
                root.display(),
                data.display()
            ));
        }
        Ok(Self {
            id: id.to_owned(),
            root: root.to_path_buf(),
            data: data.to_path_buf(),
            options: Vec::new(),
        })
    }

    /// The options the user set for it in `pluginConfigs`.
    pub fn set_options(&mut self, options: Vec<(String, String)>) {
        self.options = options;
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn options(&self) -> &[(String, String)] {
        &self.options
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn data(&self) -> &Path {
        &self.data
    }

    /// `relative`, a path a manifest gives, below the root: `None` when it is absolute, goes up,
    /// or leads out through a link.
    pub fn inside(&self, relative: &str) -> Option<PathBuf> {
        let path = Path::new(relative);
        let below = path.is_relative()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
        if !below {
            return None;
        }
        let joined = self.root.join(path);
        match (joined.canonicalize(), self.root.canonicalize()) {
            (Ok(target), Ok(root)) if !target.starts_with(&root) => None,
            _ => Some(joined),
        }
    }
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
    /// `once: true` of a skill's hook: removed after its first run that succeeds.
    pub(crate) once: bool,
    /// `statusMessage`: what the wait line says while the hook runs.
    pub(crate) status: Option<String>,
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
    /// `allowedHttpHookUrls`, merged over the files; `None` when no file sets it.
    http_urls: Option<Vec<String>>,
    /// `httpHookAllowedEnvVars`, merged over the files; `None` when no file sets it.
    http_env: Option<Vec<String>>,
    /// Skills or agents of the session declare hooks, which join while it runs
    /// ([`crate::Hooks::scope`]).
    scoped: bool,
}

impl HookSet {
    /// Adds the `hooks` and `disableAllHooks` of a settings file, given from the least specific
    /// file to the most. Returns a warning for each entry that cannot be used; the others are
    /// kept.
    pub fn add_settings(&mut self, origin: Origin, settings: &Value) -> Vec<String> {
        if let Some(disabled) = settings.get("disableAllHooks").and_then(Value::as_bool) {
            self.disabled = disabled;
        }
        if let Some(object) = settings.as_object() {
            for (key, list) in [
                ("allowedHttpHookUrls", &mut self.http_urls),
                ("httpHookAllowedEnvVars", &mut self.http_env),
            ] {
                if object.get(key).is_some_and(Value::is_array) {
                    list.get_or_insert_with(Vec::new)
                        .extend(strings(object, key));
                }
            }
        }
        let mut warnings = Vec::new();
        match settings.get("hooks") {
            None | Some(Value::Null) => {}
            Some(Value::Object(events)) => {
                for (name, groups) in events {
                    self.add_event(&origin, name, groups, &[], &mut warnings);
                }
            }
            Some(_) => warnings.push("`hooks` must be an object".into()),
        }
        warnings
    }

    /// Adds the hooks of `plugin`, the content of its hooks file: after those of the settings,
    /// which keep their order. Its command hooks get `CLAUDE_PLUGIN_ROOT` and
    /// `CLAUDE_PLUGIN_DATA`.
    pub fn add_plugin(&mut self, plugin: &Plugin, hooks: &Value) -> Vec<String> {
        let origin = Origin::Plugin(plugin.id.as_str().into());
        let env = [
            ("CLAUDE_PLUGIN_ROOT", &plugin.root),
            ("CLAUDE_PLUGIN_DATA", &plugin.data),
        ]
        .map(|(name, path)| (name.to_owned(), path.display().to_string()));
        let env = env
            .into_iter()
            .chain(plugin.options.iter().map(|(key, value)| {
                let key = key
                    .to_uppercase()
                    .replace(|c: char| !c.is_ascii_alphanumeric(), "_");
                (format!("CLAUDE_PLUGIN_OPTION_{key}"), value.clone())
            }))
            .collect::<Vec<_>>();
        let mut hooks = hooks.clone();
        fill_options(&mut hooks, &plugin.options);
        let hooks = &hooks;
        let mut warnings = Vec::new();
        match hooks.get("hooks") {
            Some(Value::Object(events)) => {
                for (name, groups) in events {
                    self.add_event(&origin, name, groups, &env, &mut warnings);
                }
            }
            _ => warnings.push("the hooks file of the plugin has no `hooks` object".into()),
        }
        warnings
            .into_iter()
            .map(|warning| format!("plugin {}: {warning}", plugin.id))
            .collect()
    }

    /// Adds the `hooks` of a skill's or an agent's frontmatter, `origin`: the same format as
    /// the settings'. An agent's `Stop` hooks are `SubagentStop` ones, the event that fires when
    /// it finishes.
    pub fn add_frontmatter(&mut self, origin: Origin, hooks: &Value) -> Vec<String> {
        let name = match &origin {
            Origin::Skill(name) => format!("skill {name}"),
            Origin::Agent(name) => format!("agent {name}"),
            _ => String::new(),
        };
        let mut warnings = Vec::new();
        match hooks {
            Value::Object(events) => {
                for (event, groups) in events {
                    let event = match (&origin, event.as_str()) {
                        (Origin::Agent(_), "Stop") => "SubagentStop",
                        (_, event) => event,
                    };
                    self.add_event(&origin, event, groups, &[], &mut warnings);
                }
            }
            _ => warnings.push("`hooks` must be a mapping of events".into()),
        }
        warnings
            .into_iter()
            .map(|warning| format!("{name}: {warning}"))
            .collect()
    }

    /// Adds the `hooks` an SDK host declared in `initialize`: for each event, matchers with the
    /// `hookCallbackIds` the host answers to, called through `caller`.
    pub fn add_host(&mut self, hooks: &Value, caller: &Arc<dyn HostCaller>) -> Vec<String> {
        let mut warnings = Vec::new();
        let Some(events) = hooks.as_object() else {
            return vec!["`hooks` of initialize must be an object".into()];
        };
        for (name, matchers) in events {
            let Some(event) = HookEvent::parse(name) else {
                warnings.push(format!("unknown hook event `{name}`"));
                continue;
            };
            for entry in matchers.as_array().into_iter().flatten() {
                let timeout = entry
                    .get("timeout")
                    .and_then(Value::as_f64)
                    .filter(|seconds| *seconds > 0.0 && seconds.is_finite())
                    .map(Duration::from_secs_f64);
                let hooks = strings(entry.as_object().unwrap_or(&Map::new()), "hookCallbackIds")
                    .into_iter()
                    .map(|id| Hook {
                        handler: Arc::new(CallbackHook::new(id, caller.clone())),
                        condition: None,
                        timeout,
                        block_on_failure: false,
                        mode: Mode::Blocking,
                        origin: Origin::Settings(Source::Cli),
                        once: false,
                        status: None,
                    })
                    .collect::<Vec<_>>();
                if !hooks.is_empty() {
                    let matcher = entry.get("matcher").and_then(Value::as_str);
                    self.groups.push(Group {
                        event,
                        matcher: Matcher::new(matcher, event.matcher_kind()),
                        hooks,
                    });
                }
            }
        }
        warnings
    }

    /// Says that skills or agents of the session declare hooks: the session then keeps a place
    /// for them, even with no hook of its own.
    pub fn expect_scoped(&mut self) {
        self.scoped = true;
    }

    pub(crate) fn scoped(&self) -> bool {
        self.scoped
    }

    /// The groups, taken.
    pub(crate) fn into_groups(self) -> Vec<Group> {
        self.groups
    }

    fn add_event(
        &mut self,
        origin: &Origin,
        name: &str,
        groups: &Value,
        env: &[(String, String)],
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
                .filter_map(|hook| match parse_hook(hook, origin.clone(), event, env) {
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

    pub(crate) fn http_urls(&self) -> Option<&[String]> {
        self.http_urls.as_deref()
    }

    pub(crate) fn http_env(&self) -> Option<&[String]> {
        self.http_env.as_deref()
    }

    pub(crate) fn groups(&self) -> &[Group] {
        &self.groups
    }
}

fn parse_hook(
    hook: &Value,
    origin: Origin,
    event: HookEvent,
    env: &[(String, String)],
) -> Result<Hook, String> {
    let hook = hook.as_object().ok_or("a hook handler must be an object")?;
    let kind = hook
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("command");
    if matches!(kind, "prompt" | "agent" | "jev") && !crate::model::supports(event, kind == "agent")
    {
        return Err(format!(
            "{kind} hooks do not run on {}. Use a command-type hook instead",
            event.name()
        ));
    }
    let handler = handler(kind, hook, env)?;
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
    // Only skills honor `once`, as in Claude Code.
    let once = flag("once") && matches!(origin, Origin::Skill(_));
    Ok(Hook {
        handler,
        condition: hook.get("if").and_then(Value::as_str).map(str::to_owned),
        timeout,
        block_on_failure,
        mode,
        origin,
        once,
        status: hook
            .get("statusMessage")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
    })
}

/// Replaces `${user_config.KEY}` in every string of `value` with the plugin's option.
fn fill_options(value: &mut Value, options: &[(String, String)]) {
    match value {
        Value::String(text) => {
            for (key, option) in options {
                *text = text.replace(&format!("${{user_config.{key}}}"), option);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| fill_options(item, options)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|item| fill_options(item, options)),
        _ => {}
    }
}

/// The handler of a hook of type `kind`: the one place that knows every type.
fn handler(
    kind: &str,
    hook: &Map<String, Value>,
    env: &[(String, String)],
) -> Result<Arc<dyn Handler>, String> {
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
            Ok(Arc::new(
                CommandHook::new(command.to_owned(), args).with_env(env.to_vec()),
            ))
        }
        "http" => {
            let url = hook
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
                .ok_or("an http hook needs an http or https `url`")?;
            let headers = hook
                .get("headers")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                .collect();
            Ok(Arc::new(HttpHook::new(
                url.to_owned(),
                headers,
                strings(hook, "allowedEnvVars"),
            )))
        }
        "prompt" | "agent" | "jev" => {
            let prompt = hook
                .get("prompt")
                .and_then(Value::as_str)
                .filter(|prompt| !prompt.is_empty())
                .ok_or(format!("a {kind} hook needs `prompt`"))?;
            let model = hook.get("model").and_then(Value::as_str).map(str::to_owned);
            let continue_on_block = ["continueOnBlock", "continue_on_block"]
                .iter()
                .any(|key| hook.get(*key).and_then(Value::as_bool) == Some(true));
            Ok(Arc::new(
                ModelHook::new(prompt.to_owned(), model, kind == "agent")
                    .through_jev(kind == "jev")
                    .continuing_on_block(continue_on_block),
            ))
        }
        "mcp_tool" => {
            let name = |key: &str| {
                hook.get(key)
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .ok_or(format!("an mcp_tool hook needs `{key}`"))
            };
            let input = match hook.get("input") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(input)) => input.clone(),
                Some(_) => return Err("`input` of an mcp_tool hook must be an object".into()),
            };
            Ok(Arc::new(McpToolHook::new(
                name("server")?,
                name("tool")?,
                input,
            )))
        }
        other => Err(format!("unknown hook type `{other}`")),
    }
}

/// The strings of the list `key` of `object`; none when it is absent or not a list.
fn strings(object: &Map<String, Value>, key: &str) -> Vec<String> {
    object
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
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

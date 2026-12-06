use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::jsonc;
use crate::overrides::Overrides;

pub(crate) const FILE: &str = "tmrw.jsonc";
const LOCAL_FILE: &str = "tmrw.local.jsonc";
/// The directory of the project where tmrw keeps what it owns (ADR 0019).
pub(crate) const PROJECT_DIR: &str = ".tmrw";

/// Why a `tmrw.jsonc` could not be used.
#[derive(Debug)]
pub enum ConfigError {
    Unreadable {
        file: PathBuf,
        source: io::Error,
    },
    Invalid {
        file: PathBuf,
        source: serde_json::Error,
    },
    /// `account` is not the name of an account.
    Account {
        file: PathBuf,
    },
    /// `endpoints` is not an object of named endpoints.
    Endpoints {
        file: PathBuf,
    },
    /// `executors` is not an object of named executors, each an object.
    Executors {
        file: PathBuf,
    },
    /// The endpoint `name` is not an object.
    Endpoint {
        file: PathBuf,
        name: String,
    },
    /// `context.tool_output` does not have the shape of the budget of tool results.
    ToolOutput {
        file: PathBuf,
    },
    /// The setting `field` (`context.margin`) holds a value it cannot take.
    Context {
        file: PathBuf,
        field: String,
        expected: &'static str,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { file, source } => {
                write!(f, "cannot read {}: {source}", file.display())
            }
            Self::Invalid { file, source } => {
                write!(f, "{} is not valid JSONC: {source}", file.display())
            }
            Self::Account { file } => write!(
                f,
                "{}: `account` must be the name of an account",
                file.display()
            ),
            Self::Endpoints { file } => write!(
                f,
                "{}: `endpoints` must be an object of named endpoints",
                file.display()
            ),
            Self::Executors { file } => write!(
                f,
                "{}: `executors` must be an object of named executors, each an object with \
                 `command`, `args` and `env`",
                file.display()
            ),
            Self::Endpoint { file, name } => {
                write!(f, "{}: endpoint `{name}` must be an object", file.display())
            }
            Self::ToolOutput { file } => write!(
                f,
                "{}: `context.tool_output` must be an object with `budget_tokens` and \
                 `preview_chars` (numbers or null) and `per_tool` (tool names and numbers)",
                file.display()
            ),
            Self::Context {
                file,
                field,
                expected,
            } => write!(f, "{}: `{field}` must be {expected}", file.display()),
        }
    }
}

impl std::error::Error for ConfigError {}

/// An endpoint of one file: its name and its fields.
type Endpoint = (String, Map<String, Value>);

/// `context.tool_output`: how much of a tool result the model is shown before it gets a preview
/// and a reference to the full output (ADR 0018). A field left out keeps its default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolOutputSettings {
    /// The budget of every tool, in tokens.
    pub budget_tokens: Option<u64>,
    /// The characters of a preview, head and tail together.
    pub preview_chars: Option<usize>,
    /// The budget, in tokens, of the tools named.
    pub per_tool: BTreeMap<String, u64>,
    /// Whether the small model summarizes a result that was cut; off by default.
    pub summarize: Option<bool>,
}

impl ToolOutputSettings {
    fn from_value(file: &Path, value: &Value) -> Result<Self, ConfigError> {
        let invalid = || ConfigError::ToolOutput { file: file.into() };
        let number = |value: &Value| match value {
            Value::Null => Ok(None),
            Value::Number(number) => number.as_u64().map(Some).ok_or_else(invalid),
            _ => Err(invalid()),
        };
        let section = match &value["context"]["tool_output"] {
            Value::Null => return Ok(Self::default()),
            Value::Object(section) => section,
            _ => return Err(invalid()),
        };
        let mut per_tool = BTreeMap::new();
        match section.get("per_tool") {
            None | Some(Value::Null) => {}
            Some(Value::Object(tools)) => {
                for (name, tokens) in tools {
                    per_tool.insert(name.clone(), number(tokens)?.ok_or_else(invalid)?);
                }
            }
            Some(_) => return Err(invalid()),
        }
        Ok(Self {
            budget_tokens: number(section.get("budget_tokens").unwrap_or(&Value::Null))?,
            preview_chars: number(section.get("preview_chars").unwrap_or(&Value::Null))?
                .map(|chars| usize::try_from(chars).unwrap_or(usize::MAX)),
            per_tool,
            summarize: match section.get("summarize") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(on)) => Some(*on),
                Some(_) => return Err(invalid()),
            },
        })
    }
}

/// `context.autocompact`: whether the cost model rewrites the context by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutocompactSetting {
    On,
    Off,
    /// On, with the quality zone starting at this many tokens.
    Quality(u64),
}

/// `context.prices`: the prices the cost model weighs the options with, over the ones it knows
/// for the model. The reads and writes are shares of the base input price, the output a multiple
/// of it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PriceSettings {
    pub read: Option<f64>,
    pub write: Option<f64>,
    pub output: Option<f64>,
    /// How long, in seconds, the prompt cache keeps an entry that is not read again.
    pub ttl_secs: Option<u64>,
}

/// `context.relay`: the relay summary prepared while the person is away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RelaySettings {
    pub enabled: Option<bool>,
    /// How long before the expiry of the cache the summary is prepared, in seconds.
    pub margin_secs: Option<u64>,
    /// How many summaries are prepared at most during one absence.
    pub max_prepare: Option<u64>,
}

/// `context.keepalive`: the pings that keep the entry of the cache warm while the person is away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeepaliveSettings {
    pub enabled: Option<bool>,
    /// How many pings in a row at most during one absence.
    pub max_pings: Option<u64>,
}

/// `context.stagnation`: when a session is told it is stuck and must replan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StagnationSettings {
    /// Identical calls, with the same result, that make a loop.
    pub repeats: Option<u64>,
    /// Steps in a row without a useful change.
    pub idle_steps: Option<u64>,
}

/// `web` of the user file: the web server of the daemon. A field left out keeps its default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSettings {
    pub port: Option<u16>,
    /// Host names admitted besides `localhost` and `127.0.0.1` (`allowedHosts`).
    pub allowed_hosts: Vec<String>,
}

impl WebSettings {
    fn from_value(file: &Path, value: &Value) -> Result<Self, ConfigError> {
        let invalid = |field: &str, expected| ConfigError::Context {
            file: file.into(),
            field: field.to_owned(),
            expected,
        };
        let section = match &value["web"] {
            Value::Null => return Ok(Self::default()),
            Value::Object(section) => section,
            _ => return Err(invalid("web", "an object")),
        };
        let port = match section.get("port") {
            None | Some(Value::Null) => None,
            Some(port) => Some(
                port.as_u64()
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port > 0)
                    .ok_or_else(|| invalid("web.port", "a port from 1 to 65535"))?,
            ),
        };
        let allowed_hosts = match section.get("allowedHosts") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(hosts)) => hosts
                .iter()
                .map(|host| match host {
                    Value::String(host) if !host.trim().is_empty() => Ok(host.trim().to_owned()),
                    _ => Err(invalid("web.allowedHosts", "a list of host names")),
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(invalid("web.allowedHosts", "a list of host names")),
        };
        Ok(Self {
            port,
            allowed_hosts,
        })
    }
}

/// How a decision or a notice reaches the channels (spec web 6.4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NotifyMode {
    /// At once.
    #[default]
    Immediate,
    /// In one digest every 15 minutes.
    Grouped,
    /// Never.
    Never,
}

/// A webhook out of the daemon: where the payloads are posted, and which events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookSettings {
    /// As written: `${ENV}` is expanded when the daemon posts.
    pub url: String,
    /// `decision_request` and `notice`; empty is all.
    pub events: Vec<String>,
}

/// `channels` of the user file: the channel servers the daemon hosts, its webhooks and when
/// they are told.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChannelSettings {
    /// Name to MCP server declaration, as in `.mcp.json`.
    pub servers: Map<String, Value>,
    pub webhooks: Vec<WebhookSettings>,
    pub notify: NotifyMode,
    /// The quiet hours, minutes since midnight: from, to. `None` is no quiet hours.
    pub quiet: Option<(u16, u16)>,
}

impl ChannelSettings {
    fn from_value(file: &Path, value: &Value) -> Result<Self, ConfigError> {
        let invalid = |field: &str, expected| ConfigError::Context {
            file: file.into(),
            field: field.to_owned(),
            expected,
        };
        let section = match &value["channels"] {
            Value::Null => return Ok(Self::default()),
            Value::Object(section) => section,
            _ => return Err(invalid("channels", "an object")),
        };
        let servers = match section.get("servers") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(servers)) => servers.clone(),
            Some(_) => return Err(invalid("channels.servers", "an object of MCP servers")),
        };
        let webhooks = match section.get("webhooks") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(hooks)) => hooks
                .iter()
                .map(|hook| {
                    let url = hook["url"].as_str().filter(|url| !url.is_empty());
                    let events = match &hook["events"] {
                        Value::Null => Some(Vec::new()),
                        Value::Array(events) => events
                            .iter()
                            .map(|event| event.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>(),
                        _ => None,
                    };
                    url.zip(events)
                        .map(|(url, events)| WebhookSettings {
                            url: url.to_owned(),
                            events,
                        })
                        .ok_or_else(|| invalid("channels.webhooks", "a list of {url, events}"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(invalid("channels.webhooks", "a list of {url, events}")),
        };
        let notify = match section.get("notify").and_then(Value::as_str) {
            None | Some("immediate") => NotifyMode::Immediate,
            Some("grouped") => NotifyMode::Grouped,
            Some("never") => NotifyMode::Never,
            Some(_) => return Err(invalid("channels.notify", "immediate, grouped or never")),
        };
        let quiet = match section.get("quietHours") {
            None => Some((22 * 60, 8 * 60)),
            Some(Value::Null | Value::Bool(false)) => None,
            Some(hours) => {
                let minutes = |key: &str| {
                    let (hour, minute) = hours[key].as_str()?.split_once(':')?;
                    let (hour, minute) = (hour.parse::<u16>().ok()?, minute.parse::<u16>().ok()?);
                    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
                };
                Some(
                    minutes("from")
                        .zip(minutes("to"))
                        .ok_or_else(|| invalid("channels.quietHours", "{from, to} as HH:MM"))?,
                )
            }
        };
        Ok(Self {
            servers,
            webhooks,
            notify,
            quiet,
        })
    }
}

/// `notifications.push` of the user file: which events go out as Web Push. All do by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushSettings {
    pub question: bool,
    pub permission: bool,
    pub progress: bool,
    pub failure: bool,
    pub batch: bool,
}

impl Default for PushSettings {
    fn default() -> Self {
        Self {
            question: true,
            permission: true,
            progress: true,
            failure: true,
            batch: true,
        }
    }
}

impl PushSettings {
    /// Whether the event `kind` goes out; an event these settings do not name always does.
    pub fn allows(&self, kind: &str) -> bool {
        match kind {
            "question" => self.question,
            "permission" => self.permission,
            "progress" => self.progress,
            "failure" => self.failure,
            "batch" => self.batch,
            _ => true,
        }
    }

    fn from_value(file: &Path, value: &Value) -> Result<Self, ConfigError> {
        let push = &value["notifications"]["push"];
        let mut settings = Self::default();
        for (key, field) in [
            ("question", &mut settings.question),
            ("permission", &mut settings.permission),
            ("progress", &mut settings.progress),
            ("failure", &mut settings.failure),
            ("batch", &mut settings.batch),
        ] {
            match &push[key] {
                Value::Null => {}
                Value::Bool(on) => *field = *on,
                _ => {
                    return Err(ConfigError::Context {
                        file: file.into(),
                        field: format!("notifications.push.{key}"),
                        expected: "true or false",
                    });
                }
            }
        }
        Ok(settings)
    }
}

/// The `context` settings besides `tool_output` (ADR 0018). A field left out keeps its default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextSettings {
    pub autocompact: Option<AutocompactSetting>,
    /// `P_q`, in tokens.
    pub quality_tokens: Option<u64>,
    /// The hard ceiling, in percent of the window.
    pub hard_percent: Option<u64>,
    /// `σ`: how much more than its cost a rewrite must save.
    pub margin: Option<f64>,
    /// `κ`: the weight of the quality term.
    pub quality_weight: Option<f64>,
    /// `λ`: how much better a cold compaction must be to make a person wait for it.
    pub latency_weight: Option<f64>,
    /// `N̂` in turns; `auto` (or nothing) estimates it.
    pub horizon_turns: Option<u64>,
    pub cold_cleanup: Option<bool>,
    /// `compact_prompt`: the request that asks for the summary, in place of the default one.
    pub compact_prompt: Option<String>,
    pub prices: PriceSettings,
    pub relay: RelaySettings,
    pub keepalive: KeepaliveSettings,
    /// `context.fork.stagger_ms`: how long at most the subagents of a fan-out wait for the
    /// request that warms their shared prefix, in milliseconds.
    pub stagger_ms: Option<u64>,
    pub stagnation: StagnationSettings,
}

impl ContextSettings {
    fn from_value(file: &Path, value: &Value) -> Result<Self, ConfigError> {
        let section = match &value["context"] {
            Value::Null => return Ok(Self::default()),
            Value::Object(section) => section,
            _ => {
                return Err(ConfigError::Context {
                    file: file.into(),
                    field: "context".to_owned(),
                    expected: "an object",
                });
            }
        };
        let fields = Fields {
            file,
            path: "context",
            map: section,
        };
        let autocompact = match fields.get("autocompact") {
            None => None,
            Some(Value::Bool(true)) => Some(AutocompactSetting::On),
            Some(Value::Bool(false)) => Some(AutocompactSetting::Off),
            Some(value) => Some(AutocompactSetting::Quality(
                value.as_u64().filter(|tokens| *tokens > 0).ok_or_else(|| {
                    fields.invalid(
                        "autocompact",
                        "true, false, or the tokens where the quality zone starts",
                    )
                })?,
            )),
        };
        let horizon_turns = match fields.get("horizon_turns") {
            Some(Value::String(text)) if text == crate::schema::AUTO => None,
            _ => fields.count(
                "horizon_turns",
                1,
                u64::MAX,
                "auto or a whole number above 0",
            )?,
        };
        let cold_cleanup = match fields.get("cold_cleanup") {
            None => None,
            Some(Value::Bool(on)) => Some(*on),
            Some(_) => return Err(fields.invalid("cold_cleanup", "true or false")),
        };
        let compact_prompt = match fields.get("compact_prompt") {
            None => None,
            Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
            Some(_) => return Err(fields.invalid("compact_prompt", "a non-empty text")),
        };
        let prices = match fields.get("prices") {
            None => PriceSettings::default(),
            Some(Value::Object(prices)) => {
                let prices = Fields {
                    file,
                    path: "context.prices",
                    map: prices,
                };
                PriceSettings {
                    read: prices.real("read", 0.0, "a number, 0 or more")?,
                    write: prices.real("write", 0.0, "a number, 0 or more")?,
                    output: prices.real("output", 0.0, "a number, 0 or more")?,
                    ttl_secs: prices.count("ttl_secs", 1, u64::MAX, "a whole number above 0")?,
                }
            }
            Some(_) => return Err(fields.invalid("prices", "an object")),
        };
        let relay = match fields.object("relay", "context.relay")? {
            None => RelaySettings::default(),
            Some(relay) => RelaySettings {
                enabled: relay.flag("enabled")?,
                margin_secs: relay.count(
                    "margin_seconds",
                    1,
                    u64::MAX,
                    "a whole number above 0",
                )?,
                max_prepare: relay.count("max_prepare", 0, 16, "a whole number up to 16")?,
            },
        };
        let keepalive = match fields.object("keepalive", "context.keepalive")? {
            None => KeepaliveSettings::default(),
            Some(keepalive) => KeepaliveSettings {
                enabled: keepalive.flag("enabled")?,
                max_pings: keepalive.count("max_pings", 0, 16, "a whole number up to 16")?,
            },
        };
        let stagger_ms = match fields.object("fork", "context.fork")? {
            None => None,
            Some(fork) => fork.count("stagger_ms", 0, 60_000, "a whole number up to 60000")?,
        };
        let stagnation = match fields.object("stagnation", "context.stagnation")? {
            None => StagnationSettings::default(),
            Some(stagnation) => StagnationSettings {
                repeats: stagnation.count("repeats", 2, 1_000, "a whole number from 2 to 1000")?,
                idle_steps: stagnation.count(
                    "idle_steps",
                    1,
                    10_000,
                    "a whole number from 1 to 10000",
                )?,
            },
        };
        Ok(Self {
            autocompact,
            quality_tokens: fields.count(
                "quality_tokens",
                1,
                u64::MAX,
                "a whole number above 0",
            )?,
            hard_percent: fields.count("hard_percent", 1, 100, "a whole number from 1 to 100")?,
            margin: fields.real("margin", f64::MIN_POSITIVE, "a number above 0")?,
            quality_weight: fields.real("quality_weight", 0.0, "a number, 0 or more")?,
            latency_weight: fields.real("latency_weight", 0.0, "a number, 0 or more")?,
            horizon_turns,
            cold_cleanup,
            compact_prompt,
            prices,
            relay,
            keepalive,
            stagger_ms,
            stagnation,
        })
    }
}

/// The fields of one object of a file, read with the error that names the key of each.
struct Fields<'a> {
    file: &'a Path,
    /// The key of the object in the file, for the errors.
    path: &'static str,
    map: &'a Map<String, Value>,
}

impl Fields<'_> {
    /// The value of `name`; a `null` says nothing, as a missing key does.
    fn get(&self, name: &str) -> Option<&Value> {
        self.map.get(name).filter(|value| !value.is_null())
    }

    /// The object `name`, whose own fields are named from `path` in the errors.
    fn object(&self, name: &str, path: &'static str) -> Result<Option<Fields<'_>>, ConfigError> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::Object(map)) => Ok(Some(Fields {
                file: self.file,
                path,
                map,
            })),
            Some(_) => Err(self.invalid(name, "an object")),
        }
    }

    fn flag(&self, name: &str) -> Result<Option<bool>, ConfigError> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::Bool(on)) => Ok(Some(*on)),
            Some(_) => Err(self.invalid(name, "true or false")),
        }
    }

    fn invalid(&self, name: &str, expected: &'static str) -> ConfigError {
        ConfigError::Context {
            file: self.file.into(),
            field: format!("{}.{name}", self.path),
            expected,
        }
    }

    fn count(
        &self,
        name: &str,
        min: u64,
        max: u64,
        expected: &'static str,
    ) -> Result<Option<u64>, ConfigError> {
        self.get(name)
            .map(|value| {
                value
                    .as_u64()
                    .filter(|count| (min..=max).contains(count))
                    .ok_or_else(|| self.invalid(name, expected))
            })
            .transpose()
    }

    fn real(
        &self,
        name: &str,
        min: f64,
        expected: &'static str,
    ) -> Result<Option<f64>, ConfigError> {
        self.get(name)
            .map(|value| {
                value
                    .as_f64()
                    .filter(|real| real.is_finite() && *real >= min)
                    .ok_or_else(|| self.invalid(name, expected))
            })
            .transpose()
    }
}

/// What one file says. A field of the wrong type is kept as its error and reported only to the
/// reader of that field: the file that `account` stops at is not blamed for its `endpoints`.
struct Settings {
    account: Result<Option<String>, ConfigError>,
    endpoints: Result<Vec<Endpoint>, ConfigError>,
    executors: Result<Vec<Endpoint>, ConfigError>,
    tool_output: Result<ToolOutputSettings, ConfigError>,
    context: Result<ContextSettings, ConfigError>,
    web: Result<WebSettings, ConfigError>,
    channels: Result<ChannelSettings, ConfigError>,
    push: Result<PushSettings, ConfigError>,
    router_mode: Result<Option<String>, ConfigError>,
    max_concurrent: Result<Option<usize>, ConfigError>,
    progress_interval: Result<Option<u64>, ConfigError>,
    executor_model: Result<Option<String>, ConfigError>,
    strong_model: Result<Option<String>, ConfigError>,
    guard_profile: Result<Option<String>, ConfigError>,
    ssh_command: Result<Option<String>, ConfigError>,
    autonomy: Result<Option<String>, ConfigError>,
    tickets_source: Result<Option<String>, ConfigError>,
    autopilot_default: Result<Option<bool>, ConfigError>,
}

impl Settings {
    fn model_from(file: &Path, value: &Value, field: &str) -> Result<Option<String>, ConfigError> {
        match value {
            Value::Null => Ok(None),
            Value::String(name) if !name.trim().is_empty() => Ok(Some(name.clone())),
            _ => Err(ConfigError::Context {
                file: file.into(),
                field: field.into(),
                expected: "a non-empty model name",
            }),
        }
    }

    /// A top level that is not an object says nothing.
    fn from_value(file: &Path, value: &Value) -> Self {
        Self {
            account: match &value["account"] {
                Value::Null => Ok(None),
                Value::String(name) if !name.is_empty() => Ok(Some(name.clone())),
                _ => Err(ConfigError::Account { file: file.into() }),
            },
            endpoints: Self::endpoints_from(file, &value["endpoints"]),
            executors: Self::executors_from(file, &value["executors"]),
            tool_output: ToolOutputSettings::from_value(file, value),
            context: ContextSettings::from_value(file, value),
            web: WebSettings::from_value(file, value),
            channels: ChannelSettings::from_value(file, value),
            progress_interval: match &value["progress"]["interval"] {
                Value::Null => Ok(None),
                other => other
                    .as_u64()
                    .filter(|minutes| (1..=1440).contains(minutes))
                    .map(Some)
                    .ok_or_else(|| ConfigError::Context {
                        file: file.into(),
                        field: "progress.interval".into(),
                        expected: "a whole number of minutes from 1 to 1440",
                    }),
            },
            push: PushSettings::from_value(file, value),
            max_concurrent: match &value["maxConcurrent"] {
                Value::Null => Ok(None),
                other => other
                    .as_u64()
                    .filter(|count| (1..=64).contains(count))
                    .map(|count| Some(count as usize))
                    .ok_or_else(|| ConfigError::Context {
                        file: file.into(),
                        field: "maxConcurrent".into(),
                        expected: "a whole number from 1 to 64",
                    }),
            },
            executor_model: Self::model_from(file, &value["executorModel"], "executorModel"),
            strong_model: Self::model_from(file, &value["strongModel"], "strongModel"),
            guard_profile: match &value["guardProfile"] {
                Value::Null => Ok(None),
                Value::String(profile) if matches!(profile.as_str(), "fast" | "safe") => {
                    Ok(Some(profile.clone()))
                }
                _ => Err(ConfigError::Context {
                    file: file.into(),
                    field: "guardProfile".into(),
                    expected: "\"fast\" or \"safe\"",
                }),
            },
            ssh_command: match &value["remote"]["ssh_command"] {
                Value::Null => Ok(None),
                Value::String(command) if !command.trim().is_empty() => Ok(Some(command.clone())),
                _ => Err(ConfigError::Context {
                    file: file.into(),
                    field: "remote.ssh_command".into(),
                    expected: "a non-empty command line",
                }),
            },
            autonomy: match &value["autonomy"] {
                Value::Null => Ok(None),
                Value::String(level)
                    if matches!(level.as_str(), "cautious" | "balanced" | "autonomous") =>
                {
                    Ok(Some(level.clone()))
                }
                _ => Err(ConfigError::Context {
                    file: file.into(),
                    field: "autonomy".into(),
                    expected: "cautious, balanced or autonomous",
                }),
            },
            tickets_source: match &value["tickets"]["source"] {
                Value::Null => Ok(None),
                Value::String(source) if !source.trim().is_empty() => Ok(Some(source.clone())),
                _ => Err(ConfigError::Context {
                    file: file.into(),
                    field: "tickets.source".into(),
                    expected: "a backlog path or github:<owner>/<repo>",
                }),
            },
            autopilot_default: match &value["autopilot"]["default"] {
                Value::Null => Ok(None),
                Value::String(mode) if matches!(mode.as_str(), "on" | "off") => {
                    Ok(Some(mode == "on"))
                }
                _ => Err(ConfigError::Context {
                    file: file.into(),
                    field: "autopilot.default".into(),
                    expected: "on or off",
                }),
            },
            router_mode: match &value["router"]["mode"] {
                Value::Null => Ok(None),
                Value::String(mode) if matches!(mode.as_str(), "off" | "shadow" | "on") => {
                    Ok(Some(mode.clone()))
                }
                _ => Err(ConfigError::Context {
                    file: file.into(),
                    field: "router.mode".into(),
                    expected: "off, shadow or on",
                }),
            },
        }
    }

    fn executors_from(file: &Path, value: &Value) -> Result<Vec<Endpoint>, ConfigError> {
        let error = || ConfigError::Executors { file: file.into() };
        let found = match value {
            Value::Null => return Ok(Vec::new()),
            Value::Object(found) => found,
            _ => return Err(error()),
        };
        found
            .iter()
            .map(|(name, spec)| match spec {
                Value::Object(fields) => Ok((name.clone(), fields.clone())),
                _ => Err(error()),
            })
            .collect()
    }

    fn endpoints_from(file: &Path, value: &Value) -> Result<Vec<Endpoint>, ConfigError> {
        let found = match value {
            Value::Null => return Ok(Vec::new()),
            Value::Object(found) => found,
            _ => return Err(ConfigError::Endpoints { file: file.into() }),
        };
        found
            .iter()
            .map(|(name, endpoint)| match endpoint {
                Value::Object(fields) => Ok((name.clone(), fields.clone())),
                _ => Err(ConfigError::Endpoint {
                    file: file.into(),
                    name: name.clone(),
                }),
            })
            .collect()
    }
}

/// A file that exists: its settings, or why it cannot give any.
enum Layer {
    Unusable(ConfigError),
    Settings(Box<Settings>),
}

impl Layer {
    /// `None` for a missing file, which chooses nothing; an unreadable or malformed one is an
    /// error, not a silent fallback to another file.
    fn read(file: &Path) -> Option<Self> {
        let text = match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(source) => {
                return Some(Self::Unusable(ConfigError::Unreadable {
                    file: file.into(),
                    source,
                }));
            }
        };
        Some(match serde_json::from_str(&jsonc::to_json(&text)) {
            Ok(value) => Self::Settings(Box::new(Settings::from_value(file, &value))),
            Err(source) => Self::Unusable(ConfigError::Invalid {
                file: file.into(),
                source,
            }),
        })
    }

    fn settings(&self) -> Result<&Settings, &ConfigError> {
        match self {
            Self::Unusable(error) => Err(error),
            Self::Settings(settings) => Ok(settings),
        }
    }
}

/// The files of a project, by priority (ADR 0019): the personal one, the shared one, and the
/// `tmrw.jsonc` at the root that tmrw still reads.
pub(crate) struct ProjectFiles {
    pub(crate) local: PathBuf,
    pub(crate) shared: PathBuf,
    pub(crate) legacy: PathBuf,
}

impl ProjectFiles {
    pub(crate) fn of(dir: &Path) -> Self {
        let own = dir.join(PROJECT_DIR);
        Self {
            local: own.join(LOCAL_FILE),
            shared: own.join(FILE),
            legacy: dir.join(FILE),
        }
    }

    fn exists(&self) -> bool {
        self.local.is_file() || self.shared.is_file() || self.legacy.is_file()
    }
}

/// The root of the project of `cwd`: the root of the git repository that holds it (a `.git`
/// directory or file), else `cwd` itself. The search never goes up to `home` or beyond, so that a
/// repository of dotfiles does not make the whole home directory a project. The settings of the
/// project (tmrw, Claude Code) are the files of this directory, for the config and the policy alike.
pub fn project_root(cwd: &Path, home: Option<&Path>) -> PathBuf {
    let real_home = home.and_then(|home| home.canonicalize().ok());
    let is_home = |dir: &Path| {
        home == Some(dir)
            || real_home
                .as_deref()
                .is_some_and(|real| dir.canonicalize().is_ok_and(|dir| dir == real))
    };
    cwd.ancestors()
        .take_while(|dir| !is_home(dir))
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd)
        .to_path_buf()
}

/// The `HOME` of the process, which bounds the search for the project root.
pub(crate) fn home_from_env() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// The project's shared `tmrw.jsonc` that the settings read and write: `.tmrw/tmrw.jsonc` of the
/// project root, or the older `tmrw.jsonc` at its root when that is all there is.
/// The directory of the managed `tmrw.jsonc`, set by the machine's administrator: its fields win
/// over every other file and over `--config`.
pub fn managed_dir() -> &'static Path {
    Path::new(if cfg!(target_os = "macos") {
        "/Library/Application Support/Tmrw"
    } else {
        "/etc/tmrw"
    })
}

pub(crate) fn project_file(cwd: &Path) -> PathBuf {
    let project = ProjectFiles::of(&project_root(cwd, home_from_env().as_deref()));
    if project.legacy.is_file() && !project.shared.is_file() {
        project.legacy
    } else {
        project.shared
    }
}

/// The `tmrw.jsonc` files, read once: those of the project root (`.tmrw/tmrw.local.jsonc`, then
/// `.tmrw/tmrw.jsonc`, then `tmrw.jsonc` at the root), and the user file. Nothing is judged at
/// load: each reader meets the errors of the files it reaches, as it did when it read them itself.
pub struct Config {
    /// By priority: the project files first.
    layers: Vec<Layer>,
    /// The last layer is the user file.
    user: bool,
    warnings: Vec<String>,
}

impl Config {
    pub fn load(cwd: &Path, user_dir: &Path) -> Self {
        let project = Some(ProjectFiles::of(&project_root(
            cwd,
            home_from_env().as_deref(),
        )))
        .filter(ProjectFiles::exists);
        let mut warnings = Vec::new();
        let mut files = Vec::new();
        if let Some(project) = project {
            if project.legacy.is_file() {
                warnings.push(format!(
                    "{} is read, but project settings belong in {}: move it there",
                    project.legacy.display(),
                    project.shared.display()
                ));
            }
            files.extend([project.local, project.shared, project.legacy]);
        }
        let mut layers: Vec<Layer> = files.iter().filter_map(|file| Layer::read(file)).collect();
        let ignore_user = Overrides::active().is_some_and(Overrides::ignores_user);
        let user = Layer::read(&user_dir.join(FILE)).filter(|_| !ignore_user);
        let has_user = user.is_some();
        layers.extend(user);
        if let Some(overrides) = Overrides::active().filter(|o| !o.values().is_empty()) {
            let value = Value::Object(overrides.values().clone());
            layers.insert(
                0,
                Layer::Settings(Box::new(Settings::from_value(
                    Path::new("--config"),
                    &value,
                ))),
            );
        }
        if let Some(managed) = Layer::read(&managed_dir().join(FILE)) {
            layers.insert(0, managed);
        }
        Self {
            layers,
            user: has_user,
            warnings,
        }
    }

    /// The same files, with those of the folder of the project's group (`.tmrw/tmrw.local.jsonc`,
    /// `.tmrw/tmrw.jsonc`) between the project's and the user's: the group shares its autonomy,
    /// its `maxConcurrent` and the rest with all its projects.
    #[must_use]
    pub fn in_group(mut self, folder: &Path) -> Self {
        let group = ProjectFiles::of(folder);
        let at = self.layers.len() - usize::from(self.user);
        let read: Vec<Layer> = [group.local, group.shared]
            .iter()
            .filter_map(|file| Layer::read(file))
            .collect();
        self.layers.splice(at..at, read);
        self
    }

    /// The web server of the daemon, from the user file only: a repository never opens it.
    pub fn web(&self) -> Result<WebSettings, &ConfigError> {
        match self.layers.last().filter(|_| self.user) {
            None => Ok(WebSettings::default()),
            Some(layer) => layer.settings()?.web.as_ref().cloned(),
        }
    }

    /// `remote.ssh_command` of the user file only (a repository never picks what runs): the
    /// command line that stands for `ssh`, `None` for the `ssh` of the PATH.
    pub fn ssh_command(&self) -> Result<Option<&str>, &ConfigError> {
        match self.layers.last().filter(|_| self.user) {
            None => Ok(None),
            Some(layer) => Ok(layer.settings()?.ssh_command.as_ref()?.as_deref()),
        }
    }

    /// The channels of the daemon, from the user file only.
    pub fn channels(&self) -> Result<ChannelSettings, &ConfigError> {
        match self.layers.last().filter(|_| self.user) {
            None => Ok(ChannelSettings::default()),
            Some(layer) => layer.settings()?.channels.as_ref().cloned(),
        }
    }

    /// `notifications.push` of the user file only: which events go out as Web Push.
    pub fn push(&self) -> Result<PushSettings, &ConfigError> {
        match self.layers.last().filter(|_| self.user) {
            None => Ok(PushSettings::default()),
            Some(layer) => layer.settings()?.push.as_ref().copied(),
        }
    }

    /// What the person should know about the files read: a `tmrw.jsonc` that sits where it no
    /// longer belongs.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The `account` of the nearest project file, else the one of the user file. `--account`
    /// overrides both; with none, the provider's default account applies.
    pub fn account(&self) -> Result<Option<&str>, &ConfigError> {
        for layer in &self.layers {
            if let Some(name) = layer.settings()?.account.as_ref()? {
                return Ok(Some(name.as_str()));
            }
        }
        Ok(None)
    }

    /// `router.mode` of the nearest file that sets it: `off`, `shadow` or `on`; `None` says
    /// nothing.
    pub fn router_mode(&self) -> Result<Option<&str>, &ConfigError> {
        for layer in &self.layers {
            if let Some(mode) = layer.settings()?.router_mode.as_ref()? {
                return Ok(Some(mode.as_str()));
            }
        }
        Ok(None)
    }

    /// `autopilot.default` of the nearest file that sets it: whether the pilot of an objective
    /// the person never set runs (`on`, the default) or waits for them (`off`).
    pub fn autopilot_default(&self) -> Result<bool, &ConfigError> {
        for layer in &self.layers {
            if let Some(on) = layer.settings()?.autopilot_default.as_ref()? {
                return Ok(*on);
            }
        }
        Ok(true)
    }

    /// `tickets.source` of the nearest file that sets it: the path of the backlog file (relative
    /// to the project root) or `github:<owner>/<repo>`; `None` is `docs/backlog.md`.
    pub fn tickets_source(&self) -> Result<Option<&str>, &ConfigError> {
        for layer in &self.layers {
            if let Some(source) = layer.settings()?.tickets_source.as_ref()? {
                return Ok(Some(source.as_str()));
            }
        }
        Ok(None)
    }

    /// `progress.interval` of the nearest file that sets it, in minutes: how often autonomous
    /// work pushes its state; `None` is every 30 minutes.
    pub fn progress_interval(&self) -> Result<Option<u64>, &ConfigError> {
        for layer in &self.layers {
            if let Some(minutes) = layer.settings()?.progress_interval.as_ref()? {
                return Ok(Some(*minutes));
            }
        }
        Ok(None)
    }

    /// `maxConcurrent` of the nearest file that sets it: the ceiling of nodes the engine runs at
    /// once; `None` leaves it to the machine.
    pub fn max_concurrent(&self) -> Result<Option<usize>, &ConfigError> {
        for layer in &self.layers {
            if let Some(count) = layer.settings()?.max_concurrent.as_ref()? {
                return Ok(Some(*count));
            }
        }
        Ok(None)
    }

    /// `executorModel` of the nearest file that sets it: the model of the sessions that run a
    /// graph node; `None` leaves it to the engine.
    pub fn executor_model(&self) -> Result<Option<&str>, &ConfigError> {
        for layer in &self.layers {
            if let Some(name) = layer.settings()?.executor_model.as_ref()? {
                return Ok(Some(name.as_str()));
            }
        }
        Ok(None)
    }

    /// `strongModel` of the nearest file that sets it: the model of the planner, the reviewer,
    /// the closings and the executor after two failures; `None` leaves it to the engine.
    pub fn strong_model(&self) -> Result<Option<&str>, &ConfigError> {
        for layer in &self.layers {
            if let Some(name) = layer.settings()?.strong_model.as_ref()? {
                return Ok(Some(name.as_str()));
            }
        }
        Ok(None)
    }

    /// `autonomy` of the nearest file that sets it: `cautious` (the default), `balanced` or
    /// `autonomous`.
    pub fn autonomy(&self) -> Result<&str, &ConfigError> {
        for layer in &self.layers {
            if let Some(level) = layer.settings()?.autonomy.as_ref()? {
                return Ok(level);
            }
        }
        Ok("cautious")
    }

    /// `guardProfile` of the nearest file that sets it: `fast` (the default) merges a node once
    /// its proofs are green, `safe` also asks the cold reviewer.
    pub fn guard_profile(&self) -> Result<&str, &ConfigError> {
        for layer in &self.layers {
            if let Some(profile) = layer.settings()?.guard_profile.as_ref()? {
                return Ok(profile);
            }
        }
        Ok("fast")
    }

    /// The named endpoints (`"endpoints": { "name": { "base_url": ... } }`): those of the user
    /// file, each overridden field by field by the nearest project file's. The fields are those
    /// of `tmrw-provider`'s `Endpoint`, which validates them.
    pub fn endpoints(&self) -> Result<Map<String, Value>, &ConfigError> {
        let mut merged = Map::new();
        // The user file first, so that the project file overrides it.
        for layer in self.layers.iter().rev() {
            for (name, fields) in layer.settings()?.endpoints.as_ref()? {
                let entry = merged
                    .entry(name.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(into) = entry {
                    into.extend(fields.clone());
                }
            }
        }
        Ok(merged)
    }

    /// The external executors (`"executors": { "codex": { "command": ..., "args": [...], "env":
    /// {...} } }`): those of the user file, each overridden field by field by the project's.
    pub fn executors(&self) -> Result<Map<String, Value>, &ConfigError> {
        let mut merged = Map::new();
        for layer in self.layers.iter().rev() {
            for (name, fields) in layer.settings()?.executors.as_ref()? {
                let entry = merged
                    .entry(name.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(into) = entry {
                    into.extend(fields.clone());
                }
            }
        }
        Ok(merged)
    }

    /// The budget of the tool results: each field from the nearest file that sets it, the tools
    /// of `per_tool` merged with the project file's first.
    pub fn tool_output(&self) -> Result<ToolOutputSettings, &ConfigError> {
        let mut merged = ToolOutputSettings::default();
        for layer in &self.layers {
            let found = layer.settings()?.tool_output.as_ref()?;
            merged.budget_tokens = merged.budget_tokens.or(found.budget_tokens);
            merged.preview_chars = merged.preview_chars.or(found.preview_chars);
            for (tool, tokens) in &found.per_tool {
                merged.per_tool.entry(tool.clone()).or_insert(*tokens);
            }
        }
        Ok(merged)
    }

    /// The settings of the context engine besides the tool results: each field from the nearest
    /// file that sets it.
    pub fn context(&self) -> Result<ContextSettings, &ConfigError> {
        let mut merged = ContextSettings::default();
        for layer in &self.layers {
            let found = layer.settings()?.context.as_ref()?;
            merged.autocompact = merged.autocompact.or(found.autocompact);
            merged.quality_tokens = merged.quality_tokens.or(found.quality_tokens);
            merged.hard_percent = merged.hard_percent.or(found.hard_percent);
            merged.margin = merged.margin.or(found.margin);
            merged.quality_weight = merged.quality_weight.or(found.quality_weight);
            merged.latency_weight = merged.latency_weight.or(found.latency_weight);
            merged.horizon_turns = merged.horizon_turns.or(found.horizon_turns);
            merged.cold_cleanup = merged.cold_cleanup.or(found.cold_cleanup);
            merged.compact_prompt = merged
                .compact_prompt
                .or_else(|| found.compact_prompt.clone());
            merged.prices = PriceSettings {
                read: merged.prices.read.or(found.prices.read),
                write: merged.prices.write.or(found.prices.write),
                output: merged.prices.output.or(found.prices.output),
                ttl_secs: merged.prices.ttl_secs.or(found.prices.ttl_secs),
            };
            merged.relay = RelaySettings {
                enabled: merged.relay.enabled.or(found.relay.enabled),
                margin_secs: merged.relay.margin_secs.or(found.relay.margin_secs),
                max_prepare: merged.relay.max_prepare.or(found.relay.max_prepare),
            };
            merged.keepalive = KeepaliveSettings {
                enabled: merged.keepalive.enabled.or(found.keepalive.enabled),
                max_pings: merged.keepalive.max_pings.or(found.keepalive.max_pings),
            };
            merged.stagger_ms = merged.stagger_ms.or(found.stagger_ms);
            merged.stagnation = StagnationSettings {
                repeats: merged.stagnation.repeats.or(found.stagnation.repeats),
                idle_steps: merged.stagnation.idle_steps.or(found.stagnation.idle_steps),
            };
        }
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, text: &str) {
        std::fs::write(dir.join(FILE), text).unwrap();
    }

    #[test]
    fn web_push_is_filtered_by_event_in_the_user_file_only() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join(".git")).unwrap();
        let push = || Config::load(project.path(), user.path()).push().unwrap();
        assert_eq!(push(), PushSettings::default());
        write(
            user.path(),
            r#"{ "notifications": { "push": { "progress": false, "batch": false } } }"#,
        );
        write_in_tmrw(
            project.path(),
            FILE,
            r#"{ "notifications": { "push": { "question": false } } }"#,
        );
        let settings = push();
        assert!(settings.allows("question") && settings.allows("permission"));
        assert!(settings.allows("failure") && settings.allows("test"));
        assert!(!settings.allows("progress") && !settings.allows("batch"));
        write(
            user.path(),
            r#"{ "notifications": { "push": { "failure": "no" } } }"#,
        );
        assert!(Config::load(project.path(), user.path()).push().is_err());
    }

    #[test]
    fn the_project_account_wins_over_the_user_account() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let nested = project.path().join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(project.path().join(".git")).unwrap();
        let account = || {
            Config::load(&nested, user.path())
                .account()
                .map(|name| name.map(str::to_owned))
                .map_err(ToString::to_string)
        };

        assert_eq!(account(), Ok(None));
        write(user.path(), r#"{ "account": "max" } // user"#);
        assert_eq!(account(), Ok(Some("max".into())));
        write(project.path(), r#"{ "account": "ultra", }"#);
        assert_eq!(account(), Ok(Some("ultra".into())));
        // A project file without `account` leaves the choice to the user file.
        write(project.path(), r#"{ "other": 1 }"#);
        assert_eq!(account(), Ok(Some("max".into())));
    }

    #[test]
    fn the_project_root_is_the_git_root_else_the_working_directory_and_never_reaches_home() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("code/app");
        let nested = project.join("src/deep");
        std::fs::create_dir_all(&nested).unwrap();

        // No repository: the working directory.
        assert_eq!(project_root(&nested, Some(home.path())), nested);
        // A repository (a `.git` file, as in a worktree, counts too).
        std::fs::write(project.join(".git"), "gitdir: x").unwrap();
        assert_eq!(project_root(&nested, Some(home.path())), project);
        assert_eq!(project_root(&project, Some(home.path())), project);
        // A repository of dotfiles at home does not make home the project.
        std::fs::remove_file(project.join(".git")).unwrap();
        std::fs::create_dir(home.path().join(".git")).unwrap();
        assert_eq!(project_root(&nested, Some(home.path())), nested);
        assert_eq!(project_root(home.path(), Some(home.path())), home.path());
    }

    #[test]
    fn the_project_files_are_the_ones_of_the_root_not_of_a_directory_in_between() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let nested = project.path().join("pkg");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(project.path().join(".git")).unwrap();
        write_in_tmrw(project.path(), FILE, r#"{ "account": "root" }"#);
        write_in_tmrw(&nested, FILE, r#"{ "account": "pkg" }"#);

        let config = Config::load(&nested, user.path());

        assert_eq!(
            config
                .account()
                .map(|name| name.map(str::to_owned))
                .map_err(ToString::to_string),
            Ok(Some("root".into()))
        );
    }

    #[test]
    fn the_project_file_of_the_tmrw_directory_is_read_before_the_one_at_the_root() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write(project.path(), r#"{ "account": "root" }"#);
        let account = || {
            Config::load(project.path(), user.path())
                .account()
                .map(|name| name.map(str::to_owned))
                .map_err(ToString::to_string)
        };
        assert_eq!(account(), Ok(Some("root".into())));

        let owned = project.path().join(PROJECT_DIR);
        std::fs::create_dir_all(&owned).unwrap();
        write(&owned, r#"{ "account": "owned" }"#);
        assert_eq!(account(), Ok(Some("owned".into())));
    }

    #[test]
    fn a_broken_file_is_an_error_not_a_fallback() {
        let user = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(cwd.path(), "{ nope");
        assert!(
            Config::load(cwd.path(), user.path())
                .account()
                .unwrap_err()
                .to_string()
                .contains("not valid JSONC")
        );
        write(cwd.path(), r#"{ "account": 3 }"#);
        assert!(
            Config::load(cwd.path(), user.path())
                .account()
                .unwrap_err()
                .to_string()
                .contains("must be the name")
        );
    }

    #[test]
    fn a_reader_is_only_blamed_for_the_files_and_fields_it_reaches() {
        let user = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(user.path(), "{ nope");
        write(cwd.path(), r#"{ "account": "ultra", "endpoints": [] }"#);
        let config = Config::load(cwd.path(), user.path());
        // The project file settles `account`: the broken user file is not read as a fallback.
        assert_eq!(config.account().unwrap(), Some("ultra"));
        // `endpoints` reaches both files.
        assert!(
            config
                .endpoints()
                .unwrap_err()
                .to_string()
                .contains("not valid JSONC")
        );
    }

    #[test]
    fn the_project_endpoints_override_the_user_ones_field_by_field() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        assert!(
            Config::load(project.path(), user.path())
                .endpoints()
                .unwrap()
                .is_empty()
        );
        write(
            user.path(),
            r#"{ "endpoints": { "vllm": { "base_url": "http://a/v1", "api_key_env": "A" }, "x": {} } }"#,
        );
        write(
            project.path(),
            r#"{ "endpoints": { "vllm": { "base_url": "http://b/v1" }, "y": { "local": true }, }, }"#,
        );
        let merged = Config::load(project.path(), user.path())
            .endpoints()
            .unwrap();
        assert_eq!(
            Value::Object(merged),
            serde_json::json!({
                "vllm": { "base_url": "http://b/v1", "api_key_env": "A" },
                "x": {},
                "y": { "local": true },
            })
        );
    }

    #[test]
    fn the_group_folder_comes_between_the_user_and_the_project() {
        let user = tempfile::tempdir().unwrap();
        let group = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let load = || Config::load(project.path(), user.path()).in_group(group.path());
        write(
            user.path(),
            r#"{ "autonomy": "balanced", "maxConcurrent": 8 }"#,
        );
        write_in_tmrw(
            group.path(),
            FILE,
            r#"{ "autonomy": "autonomous", "maxConcurrent": 2 }"#,
        );
        assert_eq!(load().autonomy().ok(), Some("autonomous"));
        assert_eq!(load().max_concurrent().ok().flatten(), Some(2));
        write_in_tmrw(project.path(), FILE, r#"{ "maxConcurrent": 3 }"#);
        assert_eq!(load().max_concurrent().ok().flatten(), Some(3));
        assert_eq!(load().autonomy().ok(), Some("autonomous"));
    }

    fn write_in_tmrw(dir: &Path, file: &str, text: &str) {
        std::fs::create_dir_all(dir.join(PROJECT_DIR)).unwrap();
        std::fs::write(dir.join(PROJECT_DIR).join(file), text).unwrap();
    }

    #[test]
    fn the_local_file_wins_over_the_shared_one_which_wins_over_the_root_one() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let nested = project.path().join("src");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(project.path().join(".git")).unwrap();
        let account = || {
            Config::load(&nested, user.path())
                .account()
                .map(|name| name.map(str::to_owned))
                .map_err(ToString::to_string)
        };

        write(user.path(), r#"{ "account": "user" }"#);
        assert_eq!(account(), Ok(Some("user".into())));
        write(project.path(), r#"{ "account": "root" }"#);
        assert_eq!(account(), Ok(Some("root".into())));
        write_in_tmrw(project.path(), FILE, r#"{ "account": "shared" }"#);
        assert_eq!(account(), Ok(Some("shared".into())));
        write_in_tmrw(project.path(), LOCAL_FILE, r#"{ "account": "local", }"#);
        assert_eq!(account(), Ok(Some("local".into())));
        // A local file that says nothing about `account` leaves it to the next file.
        write_in_tmrw(project.path(), LOCAL_FILE, "{}");
        assert_eq!(account(), Ok(Some("shared".into())));
    }

    #[test]
    fn endpoints_merge_field_by_field_across_the_project_files() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_in_tmrw(
            project.path(),
            FILE,
            r#"{ "endpoints": { "vllm": { "base_url": "http://shared/v1", "api_key_env": "K" } } }"#,
        );
        write_in_tmrw(
            project.path(),
            LOCAL_FILE,
            r#"{ "endpoints": { "vllm": { "base_url": "http://mine/v1" } } }"#,
        );
        let merged = Config::load(project.path(), user.path())
            .endpoints()
            .unwrap();
        assert_eq!(
            Value::Object(merged),
            serde_json::json!({ "vllm": { "base_url": "http://mine/v1", "api_key_env": "K" } })
        );
    }

    #[test]
    fn a_file_at_the_root_is_read_with_a_warning_that_points_to_the_tmrw_directory() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        write_in_tmrw(project.path(), FILE, r#"{ "account": "shared" }"#);
        assert!(
            Config::load(project.path(), user.path())
                .warnings()
                .is_empty()
        );

        write(project.path(), r#"{ "other": 1 }"#);
        let config = Config::load(project.path(), user.path());
        let [warning] = config.warnings() else {
            panic!("one warning");
        };
        assert!(warning.contains("move it"), "{warning}");
        assert!(warning.contains(".tmrw"), "{warning}");
        assert_eq!(config.account().unwrap(), Some("shared"));
    }

    #[test]
    fn the_tool_output_budget_comes_from_the_nearest_file_that_sets_each_field() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        assert_eq!(
            Config::load(project.path(), user.path())
                .tool_output()
                .unwrap(),
            ToolOutputSettings::default()
        );
        write(
            user.path(),
            r#"{ "context": { "tool_output": { "budget_tokens": 10000, "preview_chars": 500,
                "per_tool": { "Bash": 3000, "Read": 4000 } } } }"#,
        );
        write(
            project.path(),
            r#"{ "context": { "tool_output": { "budget_tokens": null, "preview_chars": 800,
                "per_tool": { "Read": 6000 } } } }"#,
        );
        let settings = Config::load(project.path(), user.path())
            .tool_output()
            .unwrap();
        assert_eq!(settings.budget_tokens, Some(10_000));
        assert_eq!(settings.preview_chars, Some(800));
        assert_eq!(
            settings.per_tool,
            BTreeMap::from([("Bash".to_owned(), 3_000), ("Read".to_owned(), 6_000)])
        );
        write(
            project.path(),
            r#"{ "context": { "tool_output": { "per_tool": [] } } }"#,
        );
        assert!(
            Config::load(project.path(), user.path())
                .tool_output()
                .unwrap_err()
                .to_string()
                .contains("context.tool_output")
        );
    }

    #[test]
    fn the_context_settings_come_from_the_nearest_file_that_sets_each_field() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let context = || {
            Config::load(project.path(), user.path())
                .context()
                .map_err(ToString::to_string)
        };
        assert_eq!(context().unwrap(), ContextSettings::default());

        write(
            user.path(),
            r#"{ "context": { "autocompact": false, "margin": 2.5, "hard_percent": 90,
                "horizon_turns": 12, "prices": { "read": 0.2, "ttl_secs": 3600 },
                "tool_output": { "budget_tokens": 10000 } } }"#,
        );
        write(
            project.path(),
            r#"{ "context": { "autocompact": 150000, "horizon_turns": "auto",
                "cold_cleanup": false, "quality_weight": 0, "margin": null,
                "prices": { "read": 0.1, "write": 1 } } }"#,
        );
        let settings = context().unwrap();
        assert_eq!(
            settings.autocompact,
            Some(AutocompactSetting::Quality(150_000))
        );
        assert_eq!(settings.margin, Some(2.5), "a null says nothing");
        assert_eq!(settings.hard_percent, Some(90));
        assert_eq!(settings.horizon_turns, Some(12), "auto leaves the user's");
        assert_eq!(settings.cold_cleanup, Some(false));
        assert_eq!(settings.quality_weight, Some(0.0));
        assert_eq!(
            settings.prices,
            PriceSettings {
                read: Some(0.1),
                write: Some(1.0),
                output: None,
                ttl_secs: Some(3_600),
            }
        );
        write(project.path(), r#"{ "context": { "autocompact": true } }"#);
        assert_eq!(context().unwrap().autocompact, Some(AutocompactSetting::On));
    }

    #[test]
    fn the_relay_settings_are_read_field_by_field() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let relay = || {
            Config::load(project.path(), user.path())
                .context()
                .map(|settings| settings.relay)
                .map_err(ToString::to_string)
        };
        assert_eq!(relay().unwrap(), RelaySettings::default());
        write(
            user.path(),
            r#"{ "context": { "relay": { "enabled": false, "margin_seconds": 60 } } }"#,
        );
        write(
            project.path(),
            r#"{ "context": { "relay": { "enabled": true, "max_prepare": 1 } } }"#,
        );
        assert_eq!(
            relay().unwrap(),
            RelaySettings {
                enabled: Some(true),
                margin_secs: Some(60),
                max_prepare: Some(1),
            }
        );
        write(
            project.path(),
            r#"{ "context": { "relay": { "margin_seconds": 0 } } }"#,
        );
        assert!(
            relay()
                .unwrap_err()
                .contains("context.relay.margin_seconds")
        );
    }

    #[test]
    fn the_keepalive_and_the_stagger_of_a_fan_out_are_read() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let context = || {
            Config::load(project.path(), user.path())
                .context()
                .map_err(ToString::to_string)
        };
        write(
            user.path(),
            r#"{ "context": { "keepalive": { "max_pings": 1 }, "fork": { "stagger_ms": 500 } } }"#,
        );
        write(
            project.path(),
            r#"{ "context": { "keepalive": { "enabled": false } } }"#,
        );
        let settings = context().unwrap();
        assert_eq!(
            settings.keepalive,
            KeepaliveSettings {
                enabled: Some(false),
                max_pings: Some(1),
            }
        );
        assert_eq!(settings.stagger_ms, Some(500));
        write(
            project.path(),
            r#"{ "context": { "fork": { "stagger_ms": "soon" } } }"#,
        );
        assert!(context().unwrap_err().contains("context.fork.stagger_ms"));
    }

    #[test]
    fn a_context_setting_that_cannot_hold_its_value_names_its_key() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        for (text, key) in [
            (
                r#"{ "context": { "autocompact": "yes" } }"#,
                "context.autocompact",
            ),
            (
                r#"{ "context": { "autocompact": 0 } }"#,
                "context.autocompact",
            ),
            (
                r#"{ "context": { "hard_percent": 150 } }"#,
                "context.hard_percent",
            ),
            (r#"{ "context": { "margin": 0 } }"#, "context.margin"),
            (r#"{ "context": { "margin": "big" } }"#, "context.margin"),
            (
                r#"{ "context": { "horizon_turns": "soon" } }"#,
                "context.horizon_turns",
            ),
            (
                r#"{ "context": { "cold_cleanup": 1 } }"#,
                "context.cold_cleanup",
            ),
            (
                r#"{ "context": { "prices": { "read": -1 } } }"#,
                "context.prices.read",
            ),
            (r#"{ "context": { "prices": [] } }"#, "context.prices"),
            (r#"{ "context": 3 }"#, "`context`"),
        ] {
            write(project.path(), text);
            let config = Config::load(project.path(), user.path());
            let error = config.context().unwrap_err().to_string();
            assert!(error.contains(key), "{text}: {error}");
            // The other readers of the file are not blamed for it.
            assert!(config.tool_output().is_ok(), "{text}");
        }
    }

    #[test]
    fn malformed_endpoints_are_an_error() {
        let user = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(cwd.path(), r#"{ "endpoints": [] }"#);
        assert!(
            Config::load(cwd.path(), user.path())
                .endpoints()
                .unwrap_err()
                .to_string()
                .contains("`endpoints` must be an object")
        );
        write(cwd.path(), r#"{ "endpoints": { "a": 1 } }"#);
        assert!(
            Config::load(cwd.path(), user.path())
                .endpoints()
                .unwrap_err()
                .to_string()
                .contains("endpoint `a` must be an object")
        );
    }
}

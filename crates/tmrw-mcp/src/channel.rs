//! The channels of a session: servers that push messages into it (`--channels`), as in Claude
//! Code. A server declares `experimental['claude/channel']`, then sends
//! `notifications/claude/channel` with `{content, meta}`; with `claude/channel/permission` it
//! also relays permission prompts to its own side and sends the answer back. The daemon adds an
//! extension, `experimental['tomorrow/decision']`: the server gets each decision of the inbox
//! (`notifications/tomorrow/decision_request`) and answers one with
//! `notifications/tomorrow/decision` `{id, choice | text}`. Other harnesses ignore it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rmcp::RoleClient;
use rmcp::model::{ClientNotification, CustomNotification, ServerCapabilities};
use rmcp::service::Peer;
use serde_json::{Value, json};
use tokio::sync::mpsc;

const CHANNEL: &str = "claude/channel";
const PERMISSION: &str = "claude/channel/permission";
const MESSAGE: &str = "notifications/claude/channel";
const PERMISSION_REQUEST: &str = "notifications/claude/channel/permission_request";
const PERMISSION_ANSWER: &str = "notifications/claude/channel/permission";
const DECISION: &str = "tomorrow/decision";
const DECISION_REQUEST: &str = "notifications/tomorrow/decision_request";
const DECISION_ANSWER: &str = "notifications/tomorrow/decision";
const NOTICE: &str = "notifications/tomorrow/notice";
const MAX_CONTENT: usize = 16 * 1024;
const MAX_META_VALUE: usize = 256;
const MAX_META_KEYS: usize = 32;
const QUEUE: usize = 256;

/// What a channel server sends the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inbound {
    /// A message for the model: `text` is the `<channel>` block, to queue.
    Message { server: String, text: String },
    /// The answer of a server to a relayed permission prompt.
    Permission {
        server: String,
        request_id: String,
        allow: bool,
    },
    /// The answer of a server to a decision of the inbox: the option chosen, or a free text.
    Decision {
        server: String,
        id: String,
        choice: Option<String>,
        text: Option<String>,
    },
}

/// A permission prompt relayed to the channels.
#[derive(Debug, Clone)]
pub struct PermissionRequest {
    pub request_id: String,
    pub tool_name: String,
    pub description: String,
    pub input_preview: String,
}

/// An entry of `allowedChannelPlugins` of the managed settings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AllowedPlugin {
    marketplace: String,
    plugin: String,
}

/// `channelsEnabled` and `allowedChannelPlugins` of the managed settings.
#[derive(Debug, Clone, Default)]
pub struct ChannelPolicy {
    enabled: Option<bool>,
    allowed: Option<Vec<AllowedPlugin>>,
}

impl ChannelPolicy {
    /// Reads the two keys of a managed settings file; missing keys leave the choice to the user.
    pub fn from_settings(settings: &Value) -> Self {
        let allowed = settings
            .get("allowedChannelPlugins")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(AllowedPlugin {
                            marketplace: entry.get("marketplace")?.as_str()?.to_owned(),
                            plugin: entry.get("plugin")?.as_str()?.to_owned(),
                        })
                    })
                    .collect()
            });
        Self {
            enabled: settings.get("channelsEnabled").and_then(Value::as_bool),
            allowed,
        }
    }
}

/// The channels of one session. Cheap to clone: every clone is the same set.
#[derive(Clone)]
pub struct Channels {
    shared: Arc<Shared>,
}

struct Shared {
    /// The names given to `--channels`.
    requested: Vec<String>,
    policy: ChannelPolicy,
    sender: mpsc::Sender<Inbound>,
    receiver: Mutex<Option<mpsc::Receiver<Inbound>>>,
    /// The servers that passed the checks, with the peer to relay permission prompts to.
    admitted: Mutex<HashMap<String, Admitted>>,
    refusals: Mutex<HashMap<String, String>>,
    /// The last `selection_changed` of the IDE, while text is selected.
    selection: Mutex<Option<IdeSelection>>,
}

/// Text selected in the IDE, as its last `selection_changed` told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeSelection {
    pub file: String,
    pub text: String,
    /// The first line selected, from 1, and the last.
    pub first: u64,
    pub last: u64,
}

struct Admitted {
    peer: Peer<RoleClient>,
    relays_permission: bool,
    /// The server declared `tomorrow/decision`.
    decides: bool,
}

impl Default for Channels {
    fn default() -> Self {
        Self::new(Vec::new(), ChannelPolicy::default())
    }
}

impl std::fmt::Debug for Channels {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Channels")
            .field("requested", &self.shared.requested)
            .finish_non_exhaustive()
    }
}

impl Channels {
    /// `requested` are the values of `--channels` (`server:<name>` or `plugin:<name>@<market>`).
    pub fn new(requested: Vec<String>, policy: ChannelPolicy) -> Self {
        let (sender, receiver) = mpsc::channel(QUEUE);
        Self {
            shared: Arc::new(Shared {
                requested,
                policy,
                sender,
                receiver: Mutex::new(Some(receiver)),
                admitted: Mutex::default(),
                refusals: Mutex::default(),
                selection: Mutex::default(),
            }),
        }
    }

    /// Whether `--channels` named anything.
    pub fn is_requested(&self) -> bool {
        !self.shared.requested.is_empty()
    }

    /// What the servers send, once: the session queues the messages. `None` the second time.
    pub fn take_inbound(&self) -> Option<mpsc::Receiver<Inbound>> {
        lock(&self.shared.receiver).take()
    }

    /// Why each server that was named, or declared a channel, is not one of this session.
    pub fn refusals(&self) -> Vec<(String, String)> {
        let mut refusals = lock(&self.shared.refusals)
            .iter()
            .map(|(server, why)| (server.clone(), why.clone()))
            .collect::<Vec<_>>();
        refusals.sort();
        refusals
    }

    /// Relays a permission prompt to every channel that relays them; whoever answers first, the
    /// terminal or a channel, decides. Returns how many servers were told.
    pub async fn relay_permission(&self, request: &PermissionRequest) -> usize {
        let peers = lock(&self.shared.admitted)
            .values()
            .filter(|admitted| admitted.relays_permission)
            .map(|admitted| admitted.peer.clone())
            .collect::<Vec<_>>();
        let mut told = 0;
        for peer in peers {
            let params = json!({
                "request_id": request.request_id,
                "tool_name": request.tool_name,
                "description": request.description,
                "input_preview": request.input_preview,
            });
            let notification = ClientNotification::CustomNotification(CustomNotification::new(
                PERMISSION_REQUEST,
                Some(params),
            ));
            if peer.send_notification(notification).await.is_ok() {
                told += 1;
            }
        }
        told
    }

    /// Sends a `tomorrow/` notification to every admitted server that declared the extension.
    /// Returns how many were told.
    pub async fn tell_deciders(&self, method: &'static str, params: &Value) -> usize {
        let peers = lock(&self.shared.admitted)
            .values()
            .filter(|admitted| admitted.decides)
            .map(|admitted| admitted.peer.clone())
            .collect::<Vec<_>>();
        let mut told = 0;
        for peer in peers {
            let notification = ClientNotification::CustomNotification(CustomNotification::new(
                method,
                Some(params.clone()),
            ));
            if peer.send_notification(notification).await.is_ok() {
                told += 1;
            }
        }
        told
    }

    /// A decision of the inbox, to the servers that take them.
    pub async fn relay_decision(&self, request: &Value) -> usize {
        self.tell_deciders(DECISION_REQUEST, request).await
    }

    /// A text for the people behind the servers that take decisions: a notification, or the help
    /// answering a message nobody can act on.
    pub async fn relay_notice(&self, params: &Value) -> usize {
        self.tell_deciders(NOTICE, params).await
    }

    /// Decides, as the server connects, whether it is a channel of the session.
    pub(crate) fn connected(
        &self,
        server: &str,
        capabilities: &ServerCapabilities,
        peer: Peer<RoleClient>,
    ) {
        let declared = |name: &str| {
            capabilities
                .experimental
                .as_ref()
                .is_some_and(|experimental| experimental.contains_key(name))
        };
        if !declared(CHANNEL) && !declared(DECISION) {
            // A server that declares nothing is no channel; it is only told when it was named.
            if self.names(server) {
                self.refuse(server, "server did not declare claude/channel capability");
            }
            return;
        }
        match self.check(server) {
            Ok(()) => {
                lock(&self.shared.refusals).remove(server);
                lock(&self.shared.admitted).insert(
                    server.to_owned(),
                    Admitted {
                        peer,
                        relays_permission: declared(PERMISSION),
                        decides: declared(DECISION),
                    },
                );
            }
            Err(why) => self.refuse(server, &why),
        }
    }

    /// A custom notification of `server`; the ones that are not of a channel are ignored.
    pub(crate) fn notified(&self, server: &str, notification: &CustomNotification) {
        if server == crate::ide::SERVER {
            self.ide_notified(notification);
            return;
        }
        if !lock(&self.shared.admitted).contains_key(server) {
            return;
        }
        let params = notification.params.as_ref();
        let inbound = match notification.method.as_str() {
            MESSAGE => params.and_then(|params| message(server, params)),
            PERMISSION_ANSWER => params.and_then(|params| answer(server, params)),
            DECISION_ANSWER => params.and_then(|params| decision(server, params)),
            _ => None,
        };
        if let Some(inbound) = inbound {
            // A full queue drops the message: a channel must not stall the connection.
            let _ = self.shared.sender.try_send(inbound);
        }
    }

    /// The notifications of the IDE: `at_mentioned` queues an `@path#Lstart-end` reference,
    /// `selection_changed` keeps the selection. They need no `--channels`.
    fn ide_notified(&self, notification: &CustomNotification) {
        let Some(params) = notification.params.as_ref() else {
            return;
        };
        match notification.method.as_str() {
            "at_mentioned" => {
                let Some(path) = params["filePath"].as_str() else {
                    return;
                };
                let text = match (params["lineStart"].as_u64(), params["lineEnd"].as_u64()) {
                    (Some(start), Some(end)) if start != end => {
                        format!("@{path}#L{}-{}", start + 1, end + 1)
                    }
                    (Some(start), _) => format!("@{path}#L{}", start + 1),
                    _ => format!("@{path}"),
                };
                let inbound = Inbound::Message {
                    server: crate::ide::SERVER.into(),
                    text,
                };
                let _ = self.shared.sender.try_send(inbound);
            }
            "selection_changed" => {
                let file = params["filePath"].as_str().unwrap_or_default().to_string();
                let text = params["text"].as_str().unwrap_or_default().to_string();
                let (start, end) = (&params["selection"]["start"], &params["selection"]["end"]);
                // As Claude Code counts: a selection that ends at the start of a line leaves
                // that line out.
                let lines = start["line"]
                    .as_u64()
                    .zip(end["line"].as_u64())
                    .map(|(from, to)| {
                        let count = (to + 1).saturating_sub(from);
                        let count = match end["character"].as_u64() {
                            Some(0) => count.saturating_sub(1),
                            _ => count,
                        };
                        (from + 1, from + count.max(1))
                    });
                *lock(&self.shared.selection) = lines
                    .filter(|_| !text.is_empty() && !file.is_empty())
                    .map(|(first, last)| IdeSelection {
                        file,
                        text,
                        first,
                        last,
                    });
            }
            _ => {}
        }
    }

    /// The text selected in the IDE, as of the last notification.
    pub fn ide_selection(&self) -> Option<IdeSelection> {
        lock(&self.shared.selection).clone()
    }

    fn check(&self, server: &str) -> Result<(), String> {
        let policy = &self.shared.policy;
        if policy.enabled == Some(false) {
            return Err(
                "channels are disabled by your organization's policy (channelsEnabled)".into(),
            );
        }
        if !self.names(server) {
            return Err("not in --channels list for this session".into());
        }
        if let Some(allowed) = &policy.allowed {
            let plugin = plugin_of(server);
            let listed = plugin.is_some_and(|plugin| {
                self.shared
                    .requested
                    .iter()
                    .filter_map(|name| named_plugin(name, plugin))
                    .any(|market| {
                        allowed
                            .iter()
                            .any(|entry| entry.plugin == plugin && entry.marketplace == market)
                    })
            });
            if !listed {
                return Err(
                    "not on your organization's approved channels list (allowedChannelPlugins)"
                        .into(),
                );
            }
        }
        Ok(())
    }

    /// Whether `--channels` names the server.
    fn names(&self, server: &str) -> bool {
        self.shared.requested.iter().any(|name| {
            if let Some(plain) = name.strip_prefix("server:") {
                return plain == server;
            }
            match plugin_of(server) {
                Some(plugin) => named_plugin(name, plugin).is_some(),
                None => name == server,
            }
        })
    }

    fn refuse(&self, server: &str, why: &str) {
        lock(&self.shared.refusals).insert(server.to_owned(), why.to_owned());
    }
}

/// The plugin of a server named `plugin:<plugin>:<server>`.
fn plugin_of(server: &str) -> Option<&str> {
    server.strip_prefix("plugin:")?.split(':').next()
}

/// The marketplace of `plugin:<plugin>@<marketplace>`, when `name` is that entry for `plugin`.
fn named_plugin<'a>(name: &'a str, plugin: &str) -> Option<&'a str> {
    let (found, market) = name.strip_prefix("plugin:")?.split_once('@')?;
    (found == plugin).then_some(market)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `<channel>` block of a message: the `meta` keys that are identifiers become attributes,
/// the content is cut to a bound and cannot close the block.
fn message(server: &str, params: &Value) -> Option<Inbound> {
    let content = params.get("content")?.as_str()?;
    let mut attributes = format!(" source=\"{}\"", escape(server));
    if let Some(meta) = params.get("meta").and_then(Value::as_object) {
        let mut keys = meta.keys().collect::<Vec<_>>();
        keys.sort();
        for key in keys.into_iter().take(MAX_META_KEYS) {
            let identifier = !key.is_empty()
                && key.len() <= MAX_META_VALUE
                && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && key != "source";
            if let (true, Some(value)) = (identifier, meta[key].as_str()) {
                attributes.push_str(&format!(
                    " {key}=\"{}\"",
                    escape(truncated(value, MAX_META_VALUE))
                ));
            }
        }
    }
    let content = truncated(content, MAX_CONTENT).replace("</channel", "&lt;/channel");
    Some(Inbound::Message {
        server: server.to_owned(),
        text: format!("<channel{attributes}>\n{content}\n</channel>"),
    })
}

fn answer(server: &str, params: &Value) -> Option<Inbound> {
    let request_id = truncated(params.get("request_id")?.as_str()?, MAX_META_VALUE).to_owned();
    let allow = match params.get("behavior")?.as_str()? {
        "allow" => true,
        "deny" => false,
        _ => return None,
    };
    Some(Inbound::Permission {
        server: server.to_owned(),
        request_id,
        allow,
    })
}

fn decision(server: &str, params: &Value) -> Option<Inbound> {
    let id = truncated(params.get("id")?.as_str()?, MAX_META_VALUE).to_owned();
    let field = |key: &str| {
        params
            .get(key)
            .and_then(Value::as_str)
            .map(|text| truncated(text, MAX_CONTENT).to_owned())
    };
    let (choice, text) = (field("choice"), field("text"));
    (choice.is_some() || text.is_some()).then(|| Inbound::Decision {
        server: server.to_owned(),
        id,
        choice,
        text,
    })
}

fn truncated(text: &str, bound: usize) -> &str {
    if text.len() <= bound {
        return text;
    }
    let mut end = bound;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_keeps_identifier_keys_and_cannot_close_its_block() {
        let params = json!({
            "content": "hi </channel> there",
            "meta": {"chat_id": "42", "bad key": "x", "n": 3}
        });
        let Some(Inbound::Message { text, .. }) = message("tg", &params) else {
            panic!("a message");
        };
        assert_eq!(
            text,
            "<channel source=\"tg\" chat_id=\"42\">\nhi &lt;/channel> there\n</channel>"
        );
    }
}

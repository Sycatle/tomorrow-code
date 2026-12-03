//! The channels of the daemon: the channel servers of `channels.servers` it launches and keeps
//! (the MCP manager reconnects them), each decision of the inbox sent to them as
//! `notifications/tomorrow/decision_request`, the answer `notifications/tomorrow/decision`
//! settling the decision it cites and no other. A free message is ignored and answered with a
//! help text (decision D2). Notices and decisions go out as the notification mode and the quiet
//! hours say (spec web 6.4), to the servers and to the webhooks.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde_json::{Value, json};
use tmrw_config::{ChannelSettings, NotifyMode, WebhookSettings};
use tmrw_core::{Inbox, InboxEntry, InboxKind, SettledBy};
use tmrw_mcp::{ChannelPolicy, Channels, Inbound, Manager};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, sleep};

/// How often the inbox is looked at.
const POLL: Duration = Duration::from_secs(2);
/// The period of a digest.
const DIGEST: Duration = Duration::from_secs(15 * 60);
/// What waits for a webhook worker before the next payload is dropped.
const QUEUE: usize = 64;
/// The delays before the second and the third attempt of a webhook.
const RETRY: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(5)];
const HELP: &str = "tmrw: free messages are ignored here. Answer a decision with its id \
    (notifications/tomorrow/decision {id, choice | text}); start work from the web client, the \
    TUI, or a session opened with --channels.";

/// Where the host writes what it did and why something failed.
pub(super) type Logger = Arc<dyn Fn(&str) + Send + Sync>;

/// What goes out to the channels and the webhooks: an event name and its JSON body.
#[derive(Debug, Clone, PartialEq)]
struct Payload {
    event: &'static str,
    body: Value,
}

impl Payload {
    fn of(entry: &InboxEntry) -> Self {
        let question = &entry.question;
        if entry.kind == InboxKind::Notice {
            let text = question["notice"]
                .as_str()
                .map_or_else(|| question.to_string(), str::to_owned);
            return Self {
                event: "notice",
                body: json!({
                    "event": "notice",
                    "id": entry.id,
                    "text": text,
                    "file": question["file"],
                    "session": entry.session.0,
                    "project": entry.project,
                }),
            };
        }
        let first = &question["questions"][0];
        let pick = |key: &str| {
            [&question[key], &first[key]]
                .into_iter()
                .find(|value| !value.is_null())
                .cloned()
                .unwrap_or(Value::Null)
        };
        let title = match pick("title") {
            Value::Null => match pick("question") {
                Value::Null => json!(entry.kind.as_str()),
                question => question,
            },
            title => title,
        };
        let context = match pick("context") {
            Value::Null => json!(entry.project),
            context => context,
        };
        Self {
            event: "decision_request",
            body: json!({
                "event": "decision_request",
                "id": entry.id,
                "kind": entry.kind.as_str(),
                "title": title,
                "context": context,
                "options": pick("options"),
                "recommended": entry.recommendation,
                "reversible": entry.reversible,
                "due_at": entry.due_at,
                "session": entry.session.0,
                "project": entry.project,
            }),
        }
    }
}

/// When a payload is let out: at once, in a digest, or never, and not in the quiet hours.
struct Pacer {
    mode: NotifyMode,
    quiet: Option<(u16, u16)>,
    held: Vec<Payload>,
    flushed: Instant,
}

impl Pacer {
    fn new(mode: NotifyMode, quiet: Option<(u16, u16)>) -> Self {
        Self {
            mode,
            quiet,
            held: Vec::new(),
            flushed: Instant::now(),
        }
    }

    fn offer(&mut self, payload: Payload) {
        if self.mode != NotifyMode::Never {
            self.held.push(payload);
        }
    }

    /// What may go out now.
    fn released(&mut self, minute: u16) -> Vec<Payload> {
        if self.is_quiet(minute) {
            return Vec::new();
        }
        if self.mode == NotifyMode::Grouped {
            if self.flushed.elapsed() < DIGEST {
                return Vec::new();
            }
            self.flushed = Instant::now();
        }
        std::mem::take(&mut self.held)
    }

    fn is_quiet(&self, minute: u16) -> bool {
        match self.quiet {
            Some((from, to)) if from <= to => (from..to).contains(&minute),
            Some((from, to)) => minute >= from || minute < to,
            None => false,
        }
    }
}

/// The webhooks: a bounded queue and one worker, so that a slow endpoint never holds a session.
struct Webhooks {
    queue: Option<mpsc::Sender<Payload>>,
    log: Logger,
}

impl Webhooks {
    fn start(hooks: Vec<WebhookSettings>, log: Logger) -> Self {
        if hooks.is_empty() {
            return Self { queue: None, log };
        }
        let env = std::env::vars().collect::<HashMap<_, _>>();
        let hooks = hooks
            .into_iter()
            .map(|hook| WebhookSettings {
                url: tmrw_mcp::expand_vars(&hook.url, &env),
                events: hook.events,
            })
            .collect::<Vec<_>>();
        let (queue, mut waiting) = mpsc::channel::<Payload>(QUEUE);
        let worker_log = log.clone();
        tokio::spawn(async move {
            let client = Client::new();
            while let Some(payload) = waiting.recv().await {
                for hook in hooks.iter().filter(|hook| {
                    hook.events.is_empty() || hook.events.iter().any(|e| e == payload.event)
                }) {
                    Self::deliver(&client, hook, &payload, &worker_log).await;
                }
            }
        });
        Self {
            queue: Some(queue),
            log,
        }
    }

    fn post(&self, payload: &Payload) {
        if let Some(queue) = &self.queue
            && queue.try_send(payload.clone()).is_err()
        {
            (self.log)("[channels] webhook queue full, payload dropped");
        }
    }

    /// Three attempts with a growing delay; the cause of the last failure is logged.
    async fn deliver(client: &Client, hook: &WebhookSettings, payload: &Payload, log: &Logger) {
        let mut cause = String::new();
        for attempt in 0..=RETRY.len() {
            if let Some(delay) = attempt.checked_sub(1).map(|index| RETRY[index]) {
                sleep(delay).await;
            }
            match client.post(&hook.url).json(&payload.body).send().await {
                Ok(response) if response.status().is_success() => return,
                Ok(response) => cause = format!("status {}", response.status()),
                Err(error) => cause = error.without_url().to_string(),
            }
        }
        log(&format!(
            "[channels] webhook {} failed after {} attempts: {cause}",
            hook.url.split('?').next().unwrap_or_default(),
            RETRY.len() + 1
        ));
    }
}

/// The channel hosting of the daemon.
pub(super) struct ChannelHost {
    inbox: Inbox,
    channels: Channels,
    webhooks: Webhooks,
    pacer: Pacer,
    /// What was offered and still waits in the inbox.
    offered: HashSet<String>,
    log: Logger,
    /// Keeps the servers connected.
    _manager: Option<Manager>,
}

impl ChannelHost {
    /// Launches the channel servers. `None` when nothing is declared.
    pub(super) fn start(settings: ChannelSettings, inbox: Inbox, log: Logger) -> Option<Self> {
        if settings.servers.is_empty() && settings.webhooks.is_empty() {
            return None;
        }
        let requested = settings
            .servers
            .keys()
            .map(|name| format!("server:{name}"))
            .collect();
        let policy =
            std::fs::read_to_string(tmrw_context::managed_dir().join("managed-settings.json"))
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .map(|managed| ChannelPolicy::from_settings(&managed))
                .unwrap_or_default();
        let channels = Channels::new(requested, policy);
        let manager = (!settings.servers.is_empty())
            .then(|| {
                let env = std::env::vars().collect();
                let cwd = std::env::current_dir().unwrap_or_default();
                let mut mcp = tmrw_mcp::Settings::new(cwd, env);
                mcp.strict = true;
                mcp.config = vec![json!({"mcpServers": settings.servers}).to_string()];
                mcp.channels = channels.clone();
                Manager::launch(mcp)
            })
            .and_then(|launched| {
                launched
                    .map_err(|error| log(&format!("[channels] cannot launch the servers: {error}")))
                    .ok()
            });
        Some(Self {
            inbox,
            channels,
            webhooks: Webhooks::start(settings.webhooks, log.clone()),
            pacer: Pacer::new(settings.notify, settings.quiet),
            offered: HashSet::new(),
            log,
            _manager: manager,
        })
    }

    pub(super) async fn run(mut self) {
        let mut inbound = self.channels.take_inbound();
        let mut ticks = interval(POLL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticks.tick() => self.poll().await,
                Some(received) = async {
                    match inbound.as_mut() {
                        Some(inbound) => inbound.recv().await,
                        None => std::future::pending().await,
                    }
                } => self.receive(received).await,
            }
        }
    }

    async fn poll(&mut self) {
        match self.inbox.pending(0).await {
            Ok(page) => {
                self.offered
                    .retain(|id| page.entries.iter().any(|entry| &entry.id == id));
                for entry in &page.entries {
                    if self.offered.insert(entry.id.clone()) {
                        self.pacer.offer(Payload::of(entry));
                    }
                }
            }
            Err(error) => (self.log)(&format!("[channels] cannot read the inbox: {error}")),
        }
        let now = jiff::tz::TimeZone::system().to_datetime(jiff::Timestamp::now());
        let minute =
            u16::try_from(now.hour()).unwrap_or(0) * 60 + u16::try_from(now.minute()).unwrap_or(0);
        for payload in self.pacer.released(minute) {
            if payload.event == "notice" {
                self.channels.relay_notice(&payload.body).await;
            } else {
                self.channels.relay_decision(&payload.body).await;
            }
            self.webhooks.post(&payload);
        }
    }

    async fn receive(&self, received: Inbound) {
        match received {
            Inbound::Decision {
                server,
                id,
                choice,
                text,
            } => {
                let mut answer = serde_json::Map::new();
                if let Some(choice) = choice {
                    answer.insert("choice".into(), choice.into());
                }
                if let Some(text) = text {
                    answer.insert("text".into(), text.into());
                }
                match self
                    .inbox
                    .settle(&id, Value::Object(answer), SettledBy::Person)
                    .await
                {
                    Ok(Some(_)) => {
                        (self.log)(&format!("[channels] {server} settled decision {id}"))
                    }
                    Ok(None) => {
                        (self.log)(&format!(
                            "[channels] {server} answered {id}, which does not wait"
                        ));
                        self.channels
                            .relay_notice(
                                &json!({"text": format!("No decision waits by the id {id}.")}),
                            )
                            .await;
                    }
                    Err(error) => (self.log)(&format!("[channels] cannot settle {id}: {error}")),
                }
            }
            Inbound::Message { server, .. } => {
                (self.log)(&format!("[channels] free message of {server} ignored"));
                self.channels.relay_notice(&json!({"text": HELP})).await;
            }
            Inbound::Permission { .. } => {}
        }
    }
}

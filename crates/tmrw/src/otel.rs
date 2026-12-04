//! OpenTelemetry export of a session, as Claude Code does it: metrics, events (logs) and traces,
//! switched on by `CLAUDE_CODE_ENABLE_TELEMETRY=1` and shaped by the `OTEL_*` variables. Nothing
//! is built, and no event is looked at, when it is off.

use std::collections::HashMap;
use std::time::Instant;

use opentelemetry::KeyValue;
use opentelemetry::logs::{AnyValue, LogRecord, Logger, LoggerProvider, Severity};
use opentelemetry::metrics::{Counter, MeterProvider};
use opentelemetry::trace::{Span, Tracer, TracerProvider};
use opentelemetry_otlp::{
    LogExporter, MetricExporter, Protocol, SpanExporter, WithExportConfig, WithHttpConfig,
};
use opentelemetry_sdk::logs::{SdkLogger, SdkLoggerProvider};
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::trace::{SdkTracer, SdkTracerProvider};
use tmrw_core::Event;

const PREFIX: &str = "claude_code";

/// Where one signal goes: `OTEL_*_EXPORTER` is a comma list of `otlp` and `console`.
#[derive(Debug, Clone, Copy, Default)]
struct Sinks {
    otlp: bool,
    console: bool,
}

impl Sinks {
    fn of(variable: &str) -> Self {
        let value = std::env::var(variable).unwrap_or_default();
        let has = |name: &str| value.split(',').any(|part| part.trim() == name);
        Self {
            otlp: has("otlp"),
            console: has("console"),
        }
    }
}

fn flag(variable: &str) -> bool {
    matches!(
        std::env::var(variable).as_deref(),
        Ok("1" | "true" | "TRUE" | "True")
    )
}

/// The OTLP transport of a signal: `OTEL_EXPORTER_OTLP_<SIGNAL>_PROTOCOL`, then
/// `OTEL_EXPORTER_OTLP_PROTOCOL`; `None` is gRPC.
fn protocol(signal: &str) -> Option<Protocol> {
    let value = std::env::var(format!("OTEL_EXPORTER_OTLP_{signal}_PROTOCOL"))
        .or_else(|_| std::env::var("OTEL_EXPORTER_OTLP_PROTOCOL"))
        .unwrap_or_else(|_| "http/json".to_string());
    match value.as_str() {
        "grpc" => None,
        "http/protobuf" => Some(Protocol::HttpBinary),
        _ => Some(Protocol::HttpJson),
    }
}

fn millis(variable: &str, default: u64) -> std::time::Duration {
    let ms = std::env::var(variable)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default);
    std::time::Duration::from_millis(ms)
}

/// `OTEL_EXPORTER_OTLP_HEADERS`: `key=value` pairs, comma separated.
fn headers() -> HashMap<String, String> {
    std::env::var("OTEL_EXPORTER_OTLP_HEADERS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect()
}

macro_rules! otlp {
    ($exporter:ident, $signal:literal) => {{
        match protocol($signal) {
            None => $exporter::builder().with_tonic().build(),
            Some(protocol) => $exporter::builder()
                .with_http()
                .with_protocol(protocol)
                .with_headers(headers())
                .build(),
        }
    }};
}

struct Metrics {
    sessions: Counter<u64>,
    tokens: Counter<u64>,
    cost: Counter<f64>,
    active: Counter<f64>,
    commits: Counter<u64>,
    pull_requests: Counter<u64>,
    decisions: Counter<u64>,
    lines: Counter<u64>,
}

/// The observer of one session's events.
pub struct Otel {
    meters: SdkMeterProvider,
    loggers: SdkLoggerProvider,
    tracers: SdkTracerProvider,
    logger: SdkLogger,
    tracer: SdkTracer,
    metrics: Metrics,
    console: bool,
    console_metrics: bool,
    console_traces: bool,
    prompts: bool,
    tool_details: bool,
    attributes: Vec<KeyValue>,
    model: String,
    spent: f64,
    turn: Option<Instant>,
    calls: HashMap<String, (String, Instant, serde_json::Value)>,
}

impl Otel {
    /// `None` unless `CLAUDE_CODE_ENABLE_TELEMETRY=1`.
    pub fn from_env(session_id: &str, model: &str) -> Option<Self> {
        let (session_id, model) = (session_id.to_string(), model.to_string());
        std::thread::spawn(move || Self::build(&session_id, &model))
            .join()
            .ok()
            .flatten()
    }

    fn build(session_id: &str, model: &str) -> Option<Self> {
        if std::env::var("CLAUDE_CODE_ENABLE_TELEMETRY").as_deref() != Ok("1") {
            return None;
        }
        let (metric_sinks, log_sinks, trace_sinks) = (
            Sinks::of("OTEL_METRICS_EXPORTER"),
            Sinks::of("OTEL_LOGS_EXPORTER"),
            Sinks::of("OTEL_TRACES_EXPORTER"),
        );
        let mut meters = SdkMeterProvider::builder();
        if metric_sinks.otlp
            && let Ok(exporter) = otlp!(MetricExporter, "METRICS")
        {
            let reader = opentelemetry_sdk::metrics::PeriodicReader::builder(exporter)
                .with_interval(millis("OTEL_METRIC_EXPORT_INTERVAL", 60_000))
                .build();
            meters = meters.with_reader(reader);
        }
        let mut loggers = SdkLoggerProvider::builder();
        if log_sinks.otlp
            && let Ok(exporter) = otlp!(LogExporter, "LOGS")
        {
            loggers = loggers.with_batch_exporter(exporter);
        }
        let mut tracers = SdkTracerProvider::builder();
        if trace_sinks.otlp
            && let Ok(exporter) = otlp!(SpanExporter, "TRACES")
        {
            tracers = tracers.with_batch_exporter(exporter);
        }
        let (meters, loggers, tracers) = (meters.build(), loggers.build(), tracers.build());
        let meter = meters.meter("com.anthropic.claude_code");
        let counter = |name: &str| meter.u64_counter(format!("{PREFIX}.{name}")).build();
        let float = |name: &str| meter.f64_counter(format!("{PREFIX}.{name}")).build();
        let metrics = Metrics {
            sessions: counter("session.count"),
            tokens: counter("token.usage"),
            cost: float("cost.usage"),
            active: float("active_time.total"),
            commits: counter("commit.count"),
            pull_requests: counter("pull_request.count"),
            decisions: counter("code_edit_tool.decision"),
            lines: counter("lines_of_code.count"),
        };
        let mut attributes = vec![KeyValue::new("session.id", session_id.to_string())];
        if flag("OTEL_METRICS_INCLUDE_VERSION") {
            attributes.push(KeyValue::new("app.version", env!("CARGO_PKG_VERSION")));
        }
        let otel = Self {
            logger: loggers.logger("com.anthropic.claude_code.events"),
            tracer: tracers.tracer("com.anthropic.claude_code.tracing"),
            console: log_sinks.console,
            console_metrics: metric_sinks.console,
            console_traces: trace_sinks.console,
            prompts: flag("OTEL_LOG_USER_PROMPTS"),
            tool_details: flag("OTEL_LOG_TOOL_DETAILS"),
            meters,
            loggers,
            tracers,
            metrics,
            attributes,
            model: model.to_string(),
            spent: 0.0,
            turn: None,
            calls: HashMap::new(),
        };
        otel.metrics.sessions.add(1, &otel.attributes);
        Some(otel)
    }

    /// Counts and logs what `event` says; nothing for the events that carry no telemetry.
    pub fn observe(&mut self, event: &Event) {
        match event {
            Event::TurnStarted { .. } => self.turn = Some(Instant::now()),
            Event::AssistantMessage {
                usage,
                api_ms,
                stop_reason,
                ..
            } => {
                for (kind, count) in [
                    ("input", usage.input_tokens),
                    ("output", usage.output_tokens),
                    ("cacheRead", usage.cache_read_input_tokens),
                    ("cacheCreation", usage.cache_creation_input_tokens),
                ] {
                    let mut attributes = self.attributes.clone();
                    attributes.push(KeyValue::new("type", kind));
                    attributes.push(KeyValue::new("model", self.model.clone()));
                    self.metrics.tokens.add(count, &attributes);
                    self.console_metric("token.usage", count as f64, &attributes);
                }
                self.log(
                    "api_request",
                    vec![
                        ("model", AnyValue::from(self.model.clone())),
                        ("duration_ms", AnyValue::Int(*api_ms as i64)),
                        ("input_tokens", AnyValue::Int(usage.input_tokens as i64)),
                        ("output_tokens", AnyValue::Int(usage.output_tokens as i64)),
                        (
                            "cache_read_tokens",
                            AnyValue::Int(usage.cache_read_input_tokens as i64),
                        ),
                        (
                            "cache_creation_tokens",
                            AnyValue::Int(usage.cache_creation_input_tokens as i64),
                        ),
                        ("stop_reason", AnyValue::from(format!("{stop_reason:?}"))),
                    ],
                );
            }
            Event::Cost { cost, .. } => {
                let delta = cost.spent_usd() - self.spent;
                if delta > 0.0 {
                    let mut attributes = self.attributes.clone();
                    attributes.push(KeyValue::new("model", self.model.clone()));
                    self.metrics.cost.add(delta, &attributes);
                    self.console_metric("cost.usage", delta, &attributes);
                }
                self.spent = cost.spent_usd();
            }
            Event::ToolCall {
                id, name, input, ..
            } => {
                self.calls
                    .insert(id.clone(), (name.clone(), Instant::now(), input.clone()));
            }
            Event::PermissionRequest { .. } => {}
            Event::ToolResult { id, is_error, .. } => {
                if let Some((name, started, input)) = self.calls.remove(id) {
                    self.tool_result(&name, started, &input, *is_error);
                }
            }
            Event::TurnEnd { .. } => {
                if let Some(started) = self.turn.take() {
                    self.metrics
                        .active
                        .add(started.elapsed().as_secs_f64(), &self.attributes);
                }
            }
            _ => {}
        }
    }

    fn tool_result(
        &mut self,
        name: &str,
        started: Instant,
        input: &serde_json::Value,
        failed: bool,
    ) {
        let command = input.get("command").and_then(|value| value.as_str());
        if !failed && let Some(command) = command {
            if command.contains("git commit") {
                self.metrics.commits.add(1, &self.attributes);
            }
            if command.contains("gh pr create") {
                self.metrics.pull_requests.add(1, &self.attributes);
            }
        }
        if !failed && matches!(name, "Edit" | "Write" | "NotebookEdit" | "MultiEdit") {
            let mut attributes = self.attributes.clone();
            attributes.push(KeyValue::new("tool_name", name.to_string()));
            attributes.push(KeyValue::new("decision", "accept"));
            self.metrics.decisions.add(1, &attributes);
            self.console_metric("code_edit_tool.decision", 1.0, &attributes);
            let (added, removed) = Self::line_counts(name, input);
            for (kind, count) in [("added", added), ("removed", removed)] {
                if count > 0 {
                    let mut attributes = self.attributes.clone();
                    attributes.push(KeyValue::new("type", kind));
                    self.metrics.lines.add(count, &attributes);
                    self.console_metric("lines_of_code.count", count as f64, &attributes);
                }
            }
        }
        let duration = started.elapsed();
        let mut span = self.tracer.start(format!("{PREFIX}.tool.{name}"));
        span.set_attribute(KeyValue::new("tool_name", name.to_string()));
        span.end();
        if self.console_traces {
            eprintln!(
                "{}",
                serde_json::json!({
                    "span.name": format!("{PREFIX}.tool.{name}"),
                    "attributes": { "tool_name": name },
                    "duration_ms": started.elapsed().as_millis() as u64,
                })
            );
        }
        let mut fields = vec![
            ("tool_name", AnyValue::from(name.to_string())),
            ("success", AnyValue::Boolean(!failed)),
            ("duration_ms", AnyValue::Int(duration.as_millis() as i64)),
        ];
        if self.tool_details
            && let Some(command) = command
        {
            fields.push(("tool_parameters", AnyValue::from(command.to_string())));
        }
        self.log("tool_result", fields);
    }

    /// The text of a prompt the user typed, logged only with `OTEL_LOG_USER_PROMPTS=1`
    /// (its length otherwise).
    pub fn prompt(&mut self, text: &str) {
        let shown = if self.prompts {
            text.to_string()
        } else {
            "<REDACTED>".to_string()
        };
        self.log(
            "user_prompt",
            vec![
                ("prompt_length", AnyValue::Int(text.chars().count() as i64)),
                ("prompt", AnyValue::from(shown)),
            ],
        );
    }

    /// Lines added and removed by an edit-like tool call, from its input.
    fn line_counts(name: &str, input: &serde_json::Value) -> (u64, u64) {
        let lines = |key: &str| {
            input
                .get(key)
                .and_then(|value| value.as_str())
                .map_or(0, |text| text.lines().count() as u64)
        };
        match name {
            "Write" => (lines("content"), 0),
            "Edit" | "MultiEdit" => (lines("new_string"), lines("old_string")),
            "NotebookEdit" => (lines("new_source"), 0),
            _ => (0, 0),
        }
    }

    /// One metric data point on stderr, for `OTEL_METRICS_EXPORTER=console`.
    fn console_metric(&self, name: &str, value: f64, attributes: &[KeyValue]) {
        if self.console_metrics {
            let object: serde_json::Map<String, serde_json::Value> = attributes
                .iter()
                .map(|kv| {
                    (
                        kv.key.to_string(),
                        serde_json::Value::String(kv.value.to_string()),
                    )
                })
                .collect();
            eprintln!(
                "{}",
                serde_json::json!({ "metric": format!("{PREFIX}.{name}"), "value": value, "attributes": object })
            );
        }
    }

    fn log(&self, name: &'static str, fields: Vec<(&'static str, AnyValue)>) {
        if self.console {
            let object: serde_json::Map<String, serde_json::Value> = fields
                .iter()
                .map(|(key, value)| {
                    (
                        (*key).to_string(),
                        serde_json::Value::String(format!("{value:?}")),
                    )
                })
                .collect();
            eprintln!(
                "{}",
                serde_json::json!({ "event.name": format!("{PREFIX}.{name}"), "attributes": object })
            );
        }
        let mut record = self.logger.create_log_record();
        record.set_event_name(name);
        record.set_severity_number(Severity::Info);
        record.set_body(AnyValue::from(format!("{PREFIX}.{name}")));
        record.add_attribute("event.name", format!("{PREFIX}.{name}"));
        for attribute in &self.attributes {
            record.add_attribute(attribute.key.clone(), attribute.value.to_string());
        }
        for (key, value) in fields {
            record.add_attribute(key, value);
        }
        self.logger.emit(record);
    }
}

impl Otel {
    /// Passes the session's events on, exporting them as they go by; what the exporters hold is
    /// sent when the events end.
    ///
    /// The commands go through as well: each prompt the person sends is logged as a
    /// `user_prompt` event. They pass in a task of their own, so that a full channel on one side
    /// never holds the other.
    pub fn relay(
        mut self,
        mut events: tokio::sync::mpsc::Receiver<Event>,
        commands: tokio::sync::mpsc::Sender<tmrw_core::Command>,
    ) -> (
        tokio::sync::mpsc::Receiver<Event>,
        tokio::sync::mpsc::Sender<tmrw_core::Command>,
    ) {
        let (sender, relayed) = tokio::sync::mpsc::channel(events.max_capacity());
        let (typed, mut heard) = tokio::sync::mpsc::channel(commands.max_capacity());
        let (prompts, mut said) = tokio::sync::mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            while let Some(command) = heard.recv().await {
                if let tmrw_core::Command::Prompt { text, .. } = &command {
                    let _ = prompts.send(text.clone());
                }
                if commands.send(command).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            let mut listening = true;
            loop {
                tokio::select! {
                    event = events.recv() => {
                        let Some(event) = event else { break };
                        self.observe(&event);
                        if sender.send(event).await.is_err() {
                            break;
                        }
                    }
                    text = said.recv(), if listening => match text {
                        Some(text) => self.prompt(&text),
                        None => listening = false,
                    },
                }
            }
        });
        (relayed, typed)
    }
}

impl Drop for Otel {
    /// Sends what the exporters still hold as the session ends, off the async runtime: the
    /// blocking HTTP client may not run on it.
    fn drop(&mut self) {
        std::thread::scope(|scope| {
            let _ = scope
                .spawn(|| {
                    let _ = self.meters.force_flush();
                    let _ = self.meters.shutdown();
                    let _ = self.loggers.shutdown();
                    let _ = self.tracers.shutdown();
                })
                .join();
        });
    }
}

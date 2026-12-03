//! The JSON objects of `--output-format json` and `stream-json`, with Claude Code's names. Fields
//! tmrw cannot fill honestly are left out, or neutral. `total_cost_usd` and `costUSD` are list
//! prices of the models called, subagents included; a model without a known price reports 0.

use serde_json::{Value, json};
use tmrw_core::security::{JudgeDecision, JudgeOpinion};
use tmrw_core::{PromptStop, SecurityEvent};
use tmrw_hooks::HookLine;
use tmrw_provider::{CacheTurn, ContentBlock, ErrorKind, Quota, StopReason, ToolContent, Usage};

use crate::session::SessionInfo;

pub fn init(info: &SessionInfo) -> Value {
    let mut line = json!({
        "type": "system",
        "subtype": "init",
        "cwd": info.cwd,
        "session_id": info.id,
        "tools": info.tool_names,
        "mcp_servers": info.mcp_servers,
        "model": info.model,
        "permissionMode": info.permission_mode.name(),
        "slash_commands": info.slash_commands,
        "apiKeySource": "none",
        "claude_code_version": env!("CARGO_PKG_VERSION"),
        "output_style": info.output_style,
        "additional_directories": info.additional_directories,
        "agents": [],
        "skills": info.skills,
        "plugins": info.plugins,
        "uuid": crate::session::uuid(),
    });
    // Claude Code leaves the key out when every plugin loaded.
    if !info.plugin_errors.is_empty() {
        line["plugin_errors"] = json!(info.plugin_errors);
    }
    if !info.mcp_server_errors.is_empty() {
        line["mcp_server_errors"] = json!(info.mcp_server_errors);
    }
    // Not a Claude Code field, so only a run that uses a named account carries it (ADR 0016).
    if let Some(account) = &info.account {
        line["account"] = json!(account);
    }
    // What of the folder ran without approval (#71): only a folder never trusted, or changed
    // since, has any.
    if !info.untrusted_ran.is_empty() {
        line["tomorrow"] = json!({ "untrusted_ran": info.untrusted_ran });
    }
    line
}

/// What the prompt cache did on one call, before the `assistant` lines of that call. Not a Claude
/// Code line: a `system` line of an unknown subtype is ignored by whoever reads the stream. The
/// bench reads it to tell the miss causes (ADR 0018).
pub fn cache_turn(session_id: &str, turn: &CacheTurn) -> Value {
    json!({
        "type": "system",
        "subtype": "cache_turn",
        "session_id": session_id,
        "cache_read_input_tokens": turn.read,
        "cache_creation_input_tokens": turn.written,
        "input_tokens": turn.input,
        "hit_rate": turn.hit_rate(),
        "miss_cause": turn.miss.map(|cause| cause.to_string()),
        "idle_secs": turn.idle_secs,
        "uuid": crate::session::uuid(),
    })
}

/// A security decision about a call, after its result. Not a Claude Code line, ignored as
/// `cache_turn` is: the bench counts the judge's opinions from it (#73), the other decisions
/// from `system/security` (#74, #75). A deferred call has none: the `result` says it.
pub fn security(session_id: &str, event: &SecurityEvent) -> Option<Value> {
    match event {
        SecurityEvent::Judge(opinion) => Some(judge(session_id, opinion)),
        SecurityEvent::Deferred(_) => None,
        other => {
            let mut line = json!({
                "type": "system",
                "subtype": "security",
                "session_id": session_id,
                "uuid": crate::session::uuid(),
            });
            if let (Some(line), Ok(Value::Object(event))) =
                (line.as_object_mut(), serde_json::to_value(other))
            {
                line.extend(event);
            }
            Some(line)
        }
    }
}

/// `system/judge`: what the judge of the gray zone said of a call, in how long and for how much.
fn judge(session_id: &str, opinion: &JudgeOpinion) -> Value {
    let mut line = json!({
        "type": "system",
        "subtype": "judge",
        "session_id": session_id,
        "tool_use_id": opinion.tool_use_id(),
        "tool": opinion.tool(),
        "mode": opinion.mode().name(),
        "backend": opinion.backend(),
        "decision": opinion.decision().name(),
        "ms": opinion.ms(),
        "cost_usd": opinion.cost_usd(),
        "uuid": crate::session::uuid(),
    });
    match opinion.decision() {
        JudgeDecision::Allow { reason }
        | JudgeDecision::Deny { reason }
        | JudgeDecision::Ask { reason } => line["reason"] = json!(reason),
        JudgeDecision::Failed { error } => line["error"] = json!(error),
    }
    line
}

/// A `system/informational` line, as Claude Code prints the messages of hooks: a warning, and
/// when hooks kept a prompt from the model, why (`prompt_submit_outcome`).
pub fn informational(session_id: &str, content: &str, stop: Option<&PromptStop>) -> Value {
    let mut line = json!({
        "type": "system",
        "subtype": "informational",
        "content": content,
        "level": "warning",
        "uuid": crate::session::uuid(),
        "session_id": session_id,
    });
    if let Some(stop) = stop {
        let (kind, reason) = match stop {
            PromptStop::BlockedByHook { reason } => ("blocked_by_hook", reason),
            PromptStop::StoppedByHook { reason } => ("stopped_by_hook", reason),
        };
        line["prevent_continuation"] = true.into();
        line["prompt_submit_outcome"] = json!({ "kind": kind, "prompt_kept": false });
        if let Some(reason) = reason {
            line["prompt_submit_outcome"]["reason"] = reason.clone().into();
        }
    }
    line
}

/// A `system/hook_started` or `system/hook_response` line, as Claude Code prints the runs of
/// hooks.
pub fn hook(session_id: &str, line: &HookLine) -> Value {
    match line {
        HookLine::Started {
            id, name, event, ..
        } => json!({
            "type": "system",
            "subtype": "hook_started",
            "hook_id": id,
            "hook_name": name,
            "hook_event": event.name(),
            "uuid": crate::session::uuid(),
            "session_id": session_id,
        }),
        HookLine::Progress {
            id,
            name,
            event,
            stdout,
            stderr,
        } => json!({
            "type": "system",
            "subtype": "hook_progress",
            "hook_id": id,
            "hook_name": name,
            "hook_event": event.name(),
            "stdout": stdout,
            "stderr": stderr,
            "output": format!("{stdout}{stderr}"),
            "uuid": crate::session::uuid(),
            "session_id": session_id,
        }),
        HookLine::Response {
            id,
            name,
            event,
            stdout,
            stderr,
            exit_code,
            outcome,
        } => {
            let mut line = json!({
                "type": "system",
                "subtype": "hook_response",
                "hook_id": id,
                "hook_name": name,
                "hook_event": event.name(),
                "output": format!("{stdout}{stderr}"),
                "stdout": stdout,
                "stderr": stderr,
                "outcome": outcome.as_str(),
                "uuid": crate::session::uuid(),
                "session_id": session_id,
            });
            if let Some(code) = exit_code {
                line["exit_code"] = (*code).into();
            }
            line
        }
    }
}

/// Claude Code prints one `assistant` line per content block, all sharing the message id.
pub fn assistant(
    session_id: &str,
    model: &str,
    message_id: &str,
    block: &ContentBlock,
    usage: &Usage,
) -> Value {
    json!({
        "type": "assistant",
        "message": {
            "model": model,
            "id": message_id,
            "type": "message",
            "role": "assistant",
            "content": [block],
            "stop_reason": null,
            "stop_sequence": null,
            "usage": usage_json(usage),
        },
        "parent_tool_use_id": null,
        "session_id": session_id,
        "uuid": crate::session::uuid(),
    })
}

/// A `--include-partial-messages` line: one event of the API's stream, as Claude Code wraps it.
pub fn stream_event(session_id: &str, message_id: &str, event: Value) -> Value {
    json!({
        "type": "stream_event",
        "event": event,
        "session_id": session_id,
        "parent_tool_use_id": null,
        "uuid": crate::session::uuid(),
        "api_message_id": message_id,
    })
}

/// A `--replay-user-messages` line: the `user` message read from stdin, printed back. Its `uuid`
/// is the one the client gave, if any.
pub fn replay(session_id: &str, line: &Value) -> Value {
    let uuid = line["uuid"]
        .as_str()
        .map_or_else(crate::session::uuid, str::to_owned);
    json!({
        "type": "user",
        "message": line["message"],
        "session_id": session_id,
        "parent_tool_use_id": null,
        "uuid": uuid,
        "timestamp": timestamp(),
        "isReplay": true,
    })
}

/// The time of a line as Claude Code writes it: ISO 8601 in UTC, to the millisecond.
pub fn timestamp() -> String {
    format!("{:.3}", jiff::Timestamp::now())
}

/// A `system/status` line: `requesting` as a request to the model goes, `null` with
/// `compact_result` (and `compact_error`) once a compaction is over, or with `permissionMode`
/// once the mode changes.
pub fn status(session_id: &str, status: Option<&str>, fields: Value) -> Value {
    let mut line = json!({
        "type": "system",
        "subtype": "status",
        "status": status,
        "uuid": crate::session::uuid(),
        "session_id": session_id,
    });
    if let (Value::Object(line), Value::Object(fields)) = (&mut line, fields) {
        line.extend(fields);
    }
    line
}

/// A `command_lifecycle` line: where the `user` message the client sent with the uuid
/// `command_uuid` stands (`queued`, `started`, `completed`, `cancelled`).
pub fn command_lifecycle(session_id: &str, command_uuid: &str, state: &str) -> Value {
    json!({
        "type": "command_lifecycle",
        "command_uuid": command_uuid,
        "state": state,
        "uuid": crate::session::uuid(),
        "session_id": session_id,
    })
}

/// The wakeup fields of a `started` line: `schedule_wakeup` (`scheduled_for` in ms, `reason`) while a
/// `ScheduleWakeup` waits, and `loop_wakeup` when the prompt that starts is itself a wakeup.
pub fn wakeup_fields(line: &mut Value, wakeup: Option<(i64, Option<String>)>, prompt: &str) {
    if let Some((scheduled_for, reason)) = wakeup {
        line["schedule_wakeup"] = json!({ "scheduled_for": scheduled_for, "reason": reason });
    }
    if prompt.trim_start().starts_with("<scheduled-wakeup>") {
        line["loop_wakeup"] = true.into();
    }
}

/// A `rate_limit_event` line: what the `anthropic-ratelimit-unified-*` headers of the last
/// response said, with Claude Code's names. Resets are Unix seconds, as the headers give them.
pub fn rate_limit_event(session_id: &str, quota: &Quota) -> Value {
    let window = match quota.claim.as_deref() {
        Some("seven_day") => quota.seven_day.as_ref(),
        _ => quota.five_hour.as_ref(),
    };
    let mut info = json!({ "status": quota.status });
    let reset = quota
        .reset
        .or_else(|| window.and_then(|window| window.reset));
    if let Some(reset) = reset {
        info["resetsAt"] = reset.into();
    }
    if let Some(claim) = &quota.claim {
        info["rateLimitType"] = claim.clone().into();
    }
    if let Some(window) = window {
        info["utilization"] = window.utilization.into();
    }
    if let Some(overage) = &quota.overage_status {
        info["overageStatus"] = overage.clone().into();
    }
    json!({
        "type": "rate_limit_event",
        "rate_limit_info": info,
        "uuid": crate::session::uuid(),
        "session_id": session_id,
    })
}

/// Usage with the API's names, cache writes split by TTL like Claude Code reports them.
pub fn usage_json(usage: &Usage) -> Value {
    let created_1h = usage
        .cache_creation_1h_input_tokens
        .min(usage.cache_creation_input_tokens);
    json!({
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
        "cache_read_input_tokens": usage.cache_read_input_tokens,
        "cache_creation_input_tokens": usage.cache_creation_input_tokens,
        "cache_creation": {
            "ephemeral_1h_input_tokens": created_1h,
            "ephemeral_5m_input_tokens": usage.cache_creation_input_tokens - created_1h,
        },
    })
}

pub fn user(session_id: &str, tool_use_id: &str, content: &ToolContent, is_error: bool) -> Value {
    json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": content,
                "is_error": is_error,
            }],
        },
        "parent_tool_use_id": null,
        "session_id": session_id,
        "uuid": crate::session::uuid(),
        "timestamp": timestamp(),
    })
}

/// How a turn ended, with Claude Code's names: the `subtype` of the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subtype {
    Success,
    ErrorDuringExecution,
    /// `--max-turns` stopped the turn before a model call.
    ErrorMaxTurns,
    /// `--max-budget-usd` was reached.
    ErrorMaxBudgetUsd,
    /// The model gave no output that matches `--json-schema` in as many attempts as allowed.
    ErrorMaxStructuredOutputRetries,
}

impl Subtype {
    pub fn name(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::ErrorDuringExecution => "error_during_execution",
            Self::ErrorMaxTurns => "error_max_turns",
            Self::ErrorMaxBudgetUsd => "error_max_budget_usd",
            Self::ErrorMaxStructuredOutputRetries => "error_max_structured_output_retries",
        }
    }

    pub fn terminal_reason(self) -> &'static str {
        match self {
            Self::Success => "completed",
            Self::ErrorDuringExecution => "error",
            Self::ErrorMaxTurns => "max_turns",
            Self::ErrorMaxBudgetUsd => "budget_exhausted",
            Self::ErrorMaxStructuredOutputRetries => "structured_output_retry_exhausted",
        }
    }

    pub fn is_error(self) -> bool {
        self != Self::Success
    }

    /// A limit of the run stopped it, rather than an error of the API or of tmrw: Claude Code's
    /// result then has no `api_error_status`, and its text mode prints the error on stdout.
    pub fn is_limit(self) -> bool {
        match self {
            Self::ErrorMaxTurns
            | Self::ErrorMaxBudgetUsd
            | Self::ErrorMaxStructuredOutputRetries => true,
            Self::Success | Self::ErrorDuringExecution => false,
        }
    }
}

/// What the calls of a turn cost, model by model: the session's model first, then those of its
/// subagents in the order they were called.
pub struct Spent {
    models: Vec<(String, Usage, f64)>,
}

impl Spent {
    pub fn new(model: &str) -> Self {
        Self {
            models: vec![(model.to_owned(), Usage::default(), 0.0)],
        }
    }

    /// Counts a call to `model` that cost `usage`, at list price, a price tier judged on the call;
    /// a model whose prices are unknown costs 0.
    pub fn add(&mut self, model: &str, usage: Usage) {
        let cost = usage.call_cost_usd(model).unwrap_or(0.0);
        match self.models.iter_mut().find(|(name, ..)| name == model) {
            Some((_, total, spent)) => {
                *total = *total + usage;
                *spent += cost;
            }
            None => self.models.push((model.to_owned(), usage, cost)),
        }
    }

    pub fn usage(&self) -> Usage {
        self.models
            .iter()
            .fold(Usage::default(), |sum, (_, usage, _)| sum + *usage)
    }

    pub fn cost_usd(&self) -> f64 {
        self.models.iter().map(|(.., cost)| cost).sum()
    }

    /// `modelUsage`, with Claude Code's names.
    fn model_usage(&self) -> Value {
        self.models
            .iter()
            .map(|(model, usage, cost)| {
                let line = json!({
                    "inputTokens": usage.input_tokens,
                    "outputTokens": usage.output_tokens,
                    "cacheReadInputTokens": usage.cache_read_input_tokens,
                    "cacheCreationInputTokens": usage.cache_creation_input_tokens,
                    "webSearchRequests": usage.web_search_requests,
                    "costUSD": cost,
                });
                (model.clone(), line)
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }
}

pub struct Outcome {
    pub session_id: String,
    pub subtype: Subtype,
    /// The final assistant text; absent on errors, which carry `errors` instead.
    pub result: Option<String>,
    /// What the model gave through `StructuredOutput` (`--json-schema`).
    pub structured_output: Option<Value>,
    pub errors: Vec<String>,
    pub stop_reason: Option<StopReason>,
    pub api_error_status: Option<u16>,
    pub num_turns: u32,
    pub duration_ms: u128,
    pub duration_api_ms: u128,
    pub spent: Spent,
    pub permission_denials: Vec<Value>,
    /// An interrupt ended the turn.
    pub interrupted: bool,
    /// The call a `PreToolUse` hook deferred, which ended the turn: `{id, name, input}`.
    pub deferred_tool_use: Option<Value>,
    /// The deferred call of a resumed session did not run: its tool is gone.
    pub deferred_unavailable: bool,
    /// The findings of a code review, given in `tomorrow.findings`.
    pub findings: Option<tmrw_core::Findings>,
}

impl Outcome {
    /// The result of a prompt answered without the model, as Claude Code answers a command it
    /// runs itself: a success with no turn.
    pub fn local(session_id: &str, model: &str, text: String, duration_ms: u128) -> Self {
        Self {
            session_id: session_id.to_owned(),
            subtype: Subtype::Success,
            result: Some(text),
            structured_output: None,
            errors: Vec::new(),
            stop_reason: None,
            api_error_status: None,
            num_turns: 0,
            duration_ms,
            duration_api_ms: 0,
            spent: Spent::new(model),
            permission_denials: Vec::new(),
            interrupted: false,
            deferred_tool_use: None,
            deferred_unavailable: false,
            findings: None,
        }
    }
}

/// The events of `codex exec --json` that a finished run stands for.
pub fn codex_events(outcome: &Outcome) -> Vec<Value> {
    let usage = outcome.spent.usage();
    let mut events = vec![
        json!({"type": "thread.started", "thread_id": outcome.session_id}),
        json!({"type": "turn.started"}),
    ];
    if let Some(text) = &outcome.result {
        events.push(json!({
            "type": "item.completed",
            "item": {"id": "item_0", "type": "agent_message", "text": text},
        }));
    }
    if outcome.subtype.is_error() {
        let message = outcome.errors.join("\n");
        events.push(json!({"type": "error", "message": message}));
        events.push(json!({"type": "turn.failed", "error": {"message": message}}));
    } else {
        events.push(json!({
            "type": "turn.completed",
            "usage": {
                "input_tokens": usage.input_tokens + usage.cache_read_input_tokens,
                "cached_input_tokens": usage.cache_read_input_tokens,
                "output_tokens": usage.output_tokens,
            },
        }));
    }
    events
}

pub fn result(outcome: &Outcome) -> Value {
    let usage = outcome.spent.usage();
    let mut value = json!({
        "type": "result",
        "subtype": outcome.subtype.name(),
        "is_error": outcome.subtype.is_error(),
        "duration_ms": outcome.duration_ms as u64,
        "duration_api_ms": outcome.duration_api_ms as u64,
        "num_turns": outcome.num_turns,
        "stop_reason": outcome.stop_reason,
        "session_id": outcome.session_id,
        "total_cost_usd": outcome.spent.cost_usd(),
        "usage": usage_json(&usage),
        "modelUsage": outcome.spent.model_usage(),
        "permission_denials": outcome.permission_denials,
        "terminal_reason": outcome.subtype.terminal_reason(),
        "uuid": crate::session::uuid(),
    });
    value["usage"]["server_tool_use"] = json!({
        "web_search_requests": usage.web_search_requests,
        "web_fetch_requests": 0,
    });
    // The results of Claude Code that a limit stopped have no such field.
    if !outcome.subtype.is_limit() {
        value["api_error_status"] = json!(outcome.api_error_status);
    }
    if let Some(text) = &outcome.result {
        value["result"] = json!(text);
    }
    if let Some(findings) = &outcome.findings {
        value["tomorrow"] = json!({ "findings": findings });
    }
    if let Some(output) = &outcome.structured_output {
        value["structured_output"] = output.clone();
    }
    if !outcome.errors.is_empty() {
        value["errors"] = json!(outcome.errors);
    }
    // Claude Code ends the turn of a deferred call with no text, for the host to run it.
    if let Some(call) = &outcome.deferred_tool_use {
        value["deferred_tool_use"] = call.clone();
        match outcome.deferred_unavailable {
            true => {
                value["is_error"] = json!(true);
                value["stop_reason"] = json!("tool_deferred_unavailable");
                value["terminal_reason"] = json!("tool_deferred_unavailable");
            }
            false => {
                value["stop_reason"] = json!("tool_deferred");
                value["result"] = json!("");
            }
        }
    }
    value
}

/// The HTTP status Claude Code reports in `api_error_status`; `None` when no response came.
pub fn api_error_status(kind: ErrorKind) -> Option<u16> {
    match kind {
        ErrorKind::Auth => Some(401),
        ErrorKind::UnauthorizedClient => Some(403),
        ErrorKind::RateLimited | ErrorKind::QuotaExhausted => Some(429),
        ErrorKind::Overloaded => Some(529),
        ErrorKind::InvalidRequest => Some(400),
        ErrorKind::Server => Some(500),
        ErrorKind::Network => None,
    }
}

#[cfg(test)]
mod tests {
    use tmrw_core::security::JudgeMode;

    use super::*;

    #[test]
    fn a_judge_line_tells_the_decision_its_reason_or_error_its_latency_and_cost() {
        let allowed = JudgeOpinion::new(
            "Bash",
            "toolu_1",
            JudgeMode::On,
            "small-model",
            JudgeDecision::Allow {
                reason: "runs the tests".into(),
            },
            310,
            Some(0.0004),
        );
        let line = security("s1", &SecurityEvent::Judge(allowed)).unwrap();
        assert_eq!(
            (&line["type"], &line["subtype"], &line["tool_use_id"]),
            (&json!("system"), &json!("judge"), &json!("toolu_1"))
        );
        assert_eq!(
            (
                &line["decision"],
                &line["reason"],
                &line["ms"],
                &line["cost_usd"]
            ),
            (
                &json!("allow"),
                &json!("runs the tests"),
                &json!(310),
                &json!(0.0004)
            )
        );
        let failed = JudgeOpinion::new(
            "Bash",
            "toolu_2",
            JudgeMode::On,
            "jev",
            JudgeDecision::Failed {
                error: "Jev returned HTTP 503".into(),
            },
            12,
            None,
        );
        let line = security("s1", &SecurityEvent::Judge(failed)).unwrap();
        assert_eq!(
            (&line["decision"], &line["error"], &line["cost_usd"]),
            (
                &json!("failed"),
                &json!("Jev returned HTTP 503"),
                &Value::Null
            )
        );
        assert!(line.get("reason").is_none());
    }
}

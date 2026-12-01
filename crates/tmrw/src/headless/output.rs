//! The JSON objects of `--output-format json` and `stream-json`, with Claude Code's names. Fields
//! tmrw cannot fill honestly are left out, or neutral. `total_cost_usd` and `costUSD` are list
//! prices of the main model; a model without a known price reports 0.

use serde_json::{Value, json};
use tmrw_provider::{CacheTurn, ContentBlock, ErrorKind, StopReason, ToolContent, Usage};

pub fn init(
    session_id: &str,
    cwd: &str,
    tools: Vec<String>,
    model: &str,
    permission_mode: &str,
    account: Option<&str>,
) -> Value {
    let mut line = json!({
        "type": "system",
        "subtype": "init",
        "cwd": cwd,
        "session_id": session_id,
        "tools": tools,
        "mcp_servers": [],
        "model": model,
        "permissionMode": permission_mode,
        "slash_commands": [],
        "apiKeySource": "none",
        "claude_code_version": env!("CARGO_PKG_VERSION"),
        "output_style": "default",
        "agents": [],
        "skills": [],
        "plugins": [],
        "uuid": crate::session::uuid(),
    });
    // Not a Claude Code field, so only a run that uses a named account carries it (ADR 0016).
    if let Some(account) = account {
        line["account"] = json!(account);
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

/// Usage with the API's names, cache writes split by TTL like Claude Code reports them.
fn usage_json(usage: &Usage) -> Value {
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
    })
}

pub struct Outcome {
    pub session_id: String,
    pub model: String,
    pub is_error: bool,
    pub subtype: &'static str,
    pub terminal_reason: &'static str,
    /// The final assistant text; absent on errors, which carry `errors` instead.
    pub result: Option<String>,
    pub errors: Vec<String>,
    pub stop_reason: Option<StopReason>,
    pub api_error_status: Option<u16>,
    pub num_turns: u32,
    pub duration_ms: u128,
    pub duration_api_ms: u128,
    pub usage: Usage,
    /// List-price cost of the calls, summed call by call; 0 for a model whose prices are unknown.
    pub cost_usd: f64,
    pub permission_denials: Vec<Value>,
}

pub fn result(outcome: &Outcome) -> Value {
    // Unknown models report 0, as before a price list existed.
    let cost = outcome.cost_usd;
    let mut value = json!({
        "type": "result",
        "subtype": outcome.subtype,
        "is_error": outcome.is_error,
        "duration_ms": outcome.duration_ms as u64,
        "duration_api_ms": outcome.duration_api_ms as u64,
        "num_turns": outcome.num_turns,
        "stop_reason": outcome.stop_reason,
        "session_id": outcome.session_id,
        "total_cost_usd": cost,
        "usage": usage_json(&outcome.usage),
        "modelUsage": {
            outcome.model.as_str(): {
                "inputTokens": outcome.usage.input_tokens,
                "outputTokens": outcome.usage.output_tokens,
                "cacheReadInputTokens": outcome.usage.cache_read_input_tokens,
                "cacheCreationInputTokens": outcome.usage.cache_creation_input_tokens,
                "webSearchRequests": outcome.usage.web_search_requests,
                "costUSD": cost,
            },
        },
        "permission_denials": outcome.permission_denials,
        "terminal_reason": outcome.terminal_reason,
        "uuid": crate::session::uuid(),
    });
    value["usage"]["server_tool_use"] = json!({
        "web_search_requests": outcome.usage.web_search_requests,
        "web_fetch_requests": 0,
    });
    // Claude Code's `error_max_turns` result has no such field.
    if outcome.subtype != "error_max_turns" {
        value["api_error_status"] = json!(outcome.api_error_status);
    }
    if let Some(text) = &outcome.result {
        value["result"] = json!(text);
    }
    if !outcome.errors.is_empty() {
        value["errors"] = json!(outcome.errors);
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

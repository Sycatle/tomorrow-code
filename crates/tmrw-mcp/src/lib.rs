//! MCP client (ADR 0005, 0007): servers declared as in Claude Code, joined over stdio, streamable
//! HTTP or legacy SSE, with their tools exposed as deferred `mcp__<server>__<tool>` tools.

mod config;
mod connect;
mod manage;
mod manager;
mod output;
mod server;
mod sse;
mod tool;
mod transport;

pub use config::{Paths, Scope};
pub use manage::{Command, Kind, run};
pub use manager::{Manager, Roster, ServerInfo, Settings, Status};
pub use tool::McpTool;

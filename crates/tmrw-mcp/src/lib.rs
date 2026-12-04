//! MCP client (ADR 0005, 0007): servers declared as in Claude Code, joined over stdio, streamable
//! HTTP or legacy SSE, with their tools exposed as deferred `mcp__<server>__<tool>` tools, their
//! resources read through `ListMcpResourcesTool`, `ReadMcpResourceTool` and
//! `ReadMcpResourceDirTool`, and
//! `WaitForMcpServers` for the servers still connecting.

mod cache;
mod channel;
mod config;
mod connect;
mod debug;
mod elicit;
mod handler;
mod ide;
mod manage;
mod manager;
mod oauth;
mod options;
mod output;
mod panel;
mod prompts;
mod resources;
mod sdk;
mod server;
mod serving;
mod skills;
mod sse;
mod tool;
mod transport;
mod wait;
mod ws;

pub use channel::{ChannelPolicy, Channels, IdeSelection, Inbound, PermissionRequest};
pub use config::{ConfigError, Paths, Scope, declared, import_server, listed, set_off};
pub use elicit::{ElicitationAnswer, ElicitationHooks, ElicitationRequest};
pub use handler::Roots;
pub use ide::{Ide, SERVER as IDE_SERVER};
pub use manage::{Command, Kind, run};
pub use manager::{Control, Managed, Manager, Roster, ServerInfo, Settings, Status};
pub use oauth::{Browser, SystemBrowser};
pub use prompts::PromptCommand;
pub use resources::{ListMcpResources, ReadMcpResource, ReadMcpResourceDir};
pub use sdk::{SdkHost, SdkServers};
pub use serving::{Gate, ResultFormat, ToolServer};
pub use tool::McpTool;
pub use transport::expand_vars;
pub use wait::WaitForMcpServers;

//! CLI, headless, daemon, ACP, channels, remote and teleport, HTTP API and light web, bench,
//! update (ADR 0002, 0011, 0013).

pub mod accounts;
pub mod acp;
pub mod app_server;
pub mod apply;
pub mod audit;
pub mod bench;
pub mod cli;
pub mod daemon;
pub mod debug;
pub mod debug_log;
pub mod doctor;
pub mod headless;
pub mod import;
pub mod interactive;
pub mod jev;
pub mod login;
pub mod mcp_serve;
pub mod model_settings;
mod notifier;
pub mod options;
pub mod otel;
pub mod peers;
pub mod policy_check;
pub mod presence;
pub mod prompt_audit;
pub mod queue;
pub mod remote;
pub mod schedule_cli;
pub mod schedule_host;
pub mod serve;
pub mod session;
pub mod session_cli;
pub mod settings;
pub mod trust;
pub mod update;
pub mod web_pair;

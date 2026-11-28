//! A stdio MCP server for tests. `FAKE_MCP_LOG` is a file that gets a line per start,
//! `FAKE_MCP_ONCE` makes every start after the first one exit at once, `FAKE_MCP_TOOLS` adds
//! filler tools.

mod handler;

use std::io::{BufRead, Write};

fn main() {
    if let Some(log) = std::env::var_os("FAKE_MCP_LOG") {
        let before = std::fs::read_to_string(&log).unwrap_or_default();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .unwrap();
        writeln!(file, "start").unwrap();
        if std::env::var_os("FAKE_MCP_ONCE").is_some() && !before.is_empty() {
            eprintln!("fake-mcp: refusing to start twice");
            std::process::exit(1);
        }
    }
    let extra = std::env::var("FAKE_MCP_TOOLS")
        .ok()
        .and_then(|count| count.parse().ok())
        .unwrap_or(0);
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(request) = serde_json::from_str(&line.unwrap()) else {
            continue;
        };
        let outcome = handler::handle(&request, extra);
        if let Some(response) = outcome.response {
            writeln!(out, "{response}").unwrap();
            out.flush().unwrap();
        }
        if outcome.exit {
            std::process::exit(0);
        }
    }
}

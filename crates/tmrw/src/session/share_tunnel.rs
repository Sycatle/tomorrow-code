//! The public way to a `/share` link: Tailscale Funnel, on its own HTTPS port, opened for the path
//! of one link and closed when the link is revoked. The rest of the web server stays off the
//! Funnel: only `/share/<token>` is published.

use std::process::{Command, Stdio};

/// The HTTPS port of the Funnel: not the one `tailscale serve` gives the web client (443), so
/// that publishing a link never opens the client to the internet.
const FUNNEL_PORT: u16 = 8443;

/// The Funnel of the links, to the web server of the daemon on 127.0.0.1.
pub(super) struct ShareTunnel {
    port: u16,
}

impl ShareTunnel {
    /// The Funnel to the web server, on the port the settings give it.
    pub(super) fn from_config(cwd: &str) -> Self {
        let port = tmrw_config::Dirs::from_env()
            .ok()
            .and_then(|dirs| {
                tmrw_config::Config::load(std::path::Path::new(cwd), dirs.config())
                    .web()
                    .ok()
            })
            .and_then(|web| web.port)
            .unwrap_or(tmrw_web::DEFAULT_PORT);
        Self { port }
    }

    /// Publishes the link of `token`: its public address.
    ///
    /// # Errors
    /// Tailscale is not running, or the Funnel cannot be opened (not allowed for the tailnet).
    pub(super) fn open(&self, token: &str) -> Result<String, String> {
        let host = tailnet_name().ok_or("Tailscale is not running: use tmrw export")?;
        let path = format!("/share/{token}");
        let target = format!("http://127.0.0.1:{}{path}", self.port);
        tailscale(&[
            "funnel",
            "--bg",
            "--yes",
            &format!("--https={FUNNEL_PORT}"),
            "--set-path",
            &path,
            &target,
        ])
        .map_err(|error| format!("cannot open the Tailscale Funnel: {error}"))?;
        Ok(format!("https://{host}:{FUNNEL_PORT}{path}"))
    }

    /// Takes the link of `token` off the Funnel. Best effort: the server no longer opens a
    /// revoked token anyway.
    pub(super) fn close(&self, token: &str) {
        let _ = tailscale(&[
            "funnel",
            "--yes",
            &format!("--https={FUNNEL_PORT}"),
            "--set-path",
            &format!("/share/{token}"),
            "off",
        ]);
    }
}

/// The MagicDNS name of this machine, from the `tailscale` CLI.
fn tailnet_name() -> Option<String> {
    let output = Command::new("tailscale")
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let name = status["Self"]["DNSName"].as_str()?.trim_end_matches('.');
    (!name.is_empty()).then(|| name.to_owned())
}

fn tailscale(args: &[&str]) -> Result<(), String> {
    let output = Command::new("tailscale")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(stderr
        .trim()
        .lines()
        .last()
        .unwrap_or("tailscale failed")
        .to_owned())
}

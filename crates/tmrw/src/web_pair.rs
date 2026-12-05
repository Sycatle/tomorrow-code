//! `tmrw web` and `tmrw web pair`: a one-time pairing link (five minutes) for the browser of this
//! machine, or its QR code and code in the terminal for the phone, on the Tailscale Serve address
//! when there is one. The code goes into the store of devices; the server of the daemon spends it
//! when the browser comes back with it.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use clap::{Args, Subcommand};
use tmrw_web::{CODE_TTL, DEFAULT_PORT, Devices, qr_text};

#[derive(Debug, Args)]
pub struct WebArgs {
    #[command(subcommand)]
    command: Option<WebCommand>,
}

#[derive(Debug, Subcommand)]
enum WebCommand {
    /// Show the QR code and the code that pair a phone, or with `--token` print the token of a
    /// script, once, for `Authorization: Bearer` on `/api/v1` (`TMRW_TOKEN` for the SDK)
    Pair {
        /// Name of the script in the list of devices
        #[arg(long, value_name = "NAME")]
        token: Option<String>,
    },
    /// List the paired devices and scripts
    Devices,
    /// Revoke a device or a script by its name
    Revoke { name: String },
}

/// The port of the daemon's web server: `web.port` of the settings seen from `cwd`, else 7420.
pub(crate) fn port(cwd: &Path) -> u16 {
    tmrw_config::Dirs::from_env()
        .ok()
        .and_then(|dirs| tmrw_config::Config::load(cwd, dirs.config()).web().ok())
        .and_then(|web| web.port)
        .unwrap_or(DEFAULT_PORT)
}

impl WebArgs {
    /// Whether the command hands out a pairing link or code, which only the daemon's server spends.
    pub fn pairs(&self) -> bool {
        matches!(self.command, None | Some(WebCommand::Pair { token: None }))
    }

    /// Returns the exit code.
    pub async fn run(&self, data: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        if let Some(WebCommand::Pair { token: Some(name) }) = &self.command {
            return match Devices::new(data).issue(name) {
                Some(token) => {
                    let _ = writeln!(out, "{token}");
                    0
                }
                None => {
                    let _ = writeln!(err, "tmrw web: cannot write the token");
                    1
                }
            };
        }
        match &self.command {
            Some(WebCommand::Devices) => {
                for (name, kind) in Devices::new(data).names() {
                    let _ = writeln!(out, "{name}\t{kind:?}");
                }
                return 0;
            }
            Some(WebCommand::Revoke { name }) => {
                return match Devices::new(data).revoke_named(name) {
                    Ok(()) => 0,
                    Err(reason) => {
                        let _ = writeln!(err, "tmrw web: {reason}");
                        1
                    }
                };
            }
            _ => {}
        }
        let port = port(Path::new("."));
        let loopback = format!("http://127.0.0.1:{port}");
        // The phone cannot reach the loopback: its QR code takes the HTTPS address of Serve.
        let origin = match self.command {
            Some(_) => tmrw_web::served_url(port).await.unwrap_or(loopback),
            None => loopback,
        };
        let base = format!("{origin}/pair");
        let pairing = match Devices::new(data).mint(&base) {
            Ok(pairing) => pairing,
            Err(error) => {
                let _ = writeln!(err, "tmrw web: cannot write the pairing code: {error}");
                return 1;
            }
        };
        let link = format!("{base}#{}", pairing.code);
        let minutes = CODE_TTL / 60;
        match self.command {
            Some(_) => {
                let _ = writeln!(out, "{}", qr_text(&link));
                let _ = writeln!(out, "Code: {}\nLink: {link}", pairing.code);
            }
            None => {
                let _ = writeln!(out, "Link: {link}");
                let _ = Command::new("xdg-open")
                    .arg(&link)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
        }
        let _ = writeln!(out, "Valid {minutes} minutes, once.");
        0
    }
}

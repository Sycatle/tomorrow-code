//! The systemd user unit of the daemon, the transient daemon started on demand, and the health
//! that `tmrw doctor` reports.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use super::protocol::{self, DaemonStatus, Request, Response};
use super::{Client, DaemonPaths};

const UNIT: &str = "tmrw.service";
/// The web port, held by systemd: the first connection starts the service.
const SOCKET: &str = "tmrw.socket";
/// Marks the linger that the install itself turned on.
const LINGER_MARK: &str = "tmrw-linger";
/// How long an on-demand daemon has to open its socket.
const SPAWN_WAIT: Duration = Duration::from_secs(5);

/// Where the answer to the offer of the service is kept, in the state folder.
const OFFER_FILE: &str = "service-offer";

/// What `daemon stop` of a transient daemon tells the sessions that outlive it.
pub const TRANSIENT_STOP: &str = "Background sessions still running will stop in about a minute. Run 'tmrw agents' to keep them.";

/// The unit file and the systemd calls around it.
#[derive(Debug)]
pub struct Service {
    unit: PathBuf,
    socket: PathBuf,
    mark: PathBuf,
}

impl Service {
    pub fn new(dirs: &tmrw_config::Dirs) -> Self {
        let home = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .unwrap_or_else(|| dirs.config().to_path_buf());
        let units = home.join("systemd").join("user");
        Self {
            unit: units.join(UNIT),
            socket: units.join(SOCKET),
            mark: dirs.state().join(LINGER_MARK),
        }
    }

    pub fn installed(&self) -> bool {
        self.unit.exists()
    }

    /// Writes the units, the daemon logging to `log` (the transient daemon's file by default) and
    /// its web server on the socket of `port`, and starts them.
    pub fn install(&self, log: &Path, port: u16, out: &mut dyn Write) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|error| format!("cannot find tmrw: {error}"))?;
        let text = unit_text(&exe, log);
        if let Some(dir) = self.unit.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        }
        std::fs::write(&self.unit, text)
            .map_err(|error| format!("cannot write {}: {error}", self.unit.display()))?;
        std::fs::write(&self.socket, socket_text(port))
            .map_err(|error| format!("cannot write {}: {error}", self.socket.display()))?;
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", "--now", SOCKET])?;
        systemctl(&["enable", "--now", UNIT])?;
        let _ = writeln!(out, "installed {}", self.unit.display());
        let _ = writeln!(out, "installed {}", self.socket.display());
        self.enable_linger(out);
        let _ = writeln!(out, "Run 'tmrw daemon uninstall' to undo.");
        Ok(())
    }

    pub fn uninstall(&self, out: &mut dyn Write) -> Result<(), String> {
        if !self.installed() {
            let _ = writeln!(out, "no background service installed");
            return Ok(());
        }
        let _ = systemctl(&["disable", "--now", SOCKET]);
        let _ = systemctl(&["disable", "--now", UNIT]);
        std::fs::remove_file(&self.unit)
            .map_err(|error| format!("cannot remove {}: {error}", self.unit.display()))?;
        match std::fs::remove_file(&self.socket) {
            Ok(()) => {
                let _ = writeln!(out, "removed {}", self.socket.display());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot remove {}: {error}", self.socket.display())),
        }
        let _ = systemctl(&["daemon-reload"]);
        if self.mark.exists() {
            if let Some(user) = std::env::var_os("USER") {
                let _ = Command::new("loginctl")
                    .arg("disable-linger")
                    .arg(user)
                    .status();
            }
            let _ = std::fs::remove_file(&self.mark);
        }
        let _ = writeln!(out, "removed {}", self.unit.display());
        Ok(())
    }

    pub fn start(&self) -> Result<(), String> {
        self.require()?;
        systemctl(&["start", UNIT])
    }

    pub fn restart(&self) -> Result<(), String> {
        self.require()?;
        systemctl(&["restart", UNIT])
    }

    fn require(&self) -> Result<(), String> {
        if self.installed() {
            Ok(())
        } else {
            Err("no background service installed. Run 'tmrw daemon install'.".to_owned())
        }
    }

    /// Turns the linger on when it is off, so the daemon runs with no session open. A refusal is
    /// told, not fatal: the service still runs while a session is open.
    fn enable_linger(&self, out: &mut dyn Write) {
        let Some(user) = std::env::var_os("USER") else {
            return;
        };
        let on = Command::new("loginctl")
            .arg("show-user")
            .arg(&user)
            .args(["--property=Linger", "--value"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim() == "yes")
            .unwrap_or(true);
        if on {
            return;
        }
        let enabled = Command::new("loginctl")
            .arg("enable-linger")
            .arg(&user)
            .status()
            .is_ok_and(|status| status.success());
        if enabled {
            if let Some(dir) = self.mark.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&self.mark, "");
            let _ = writeln!(
                out,
                "enabled linger: the daemon keeps running with no session open"
            );
        } else {
            let _ = writeln!(
                out,
                "cannot enable linger: the daemon stops when you log out. Run 'sudo loginctl \
                 enable-linger $USER' to keep it running."
            );
        }
    }
}

/// The offer to install the service while a transient daemon runs without one, which a reboot
/// would kill: made by the TUI, the web and `tmrw doctor`, answered once and remembered.
#[derive(Debug)]
pub struct ServiceOffer {
    file: PathBuf,
    service: Service,
    socket: PathBuf,
    log: PathBuf,
}

impl ServiceOffer {
    pub fn new(dirs: &tmrw_config::Dirs) -> Self {
        Self {
            file: dirs.state().join(OFFER_FILE),
            service: Service::new(dirs),
            socket: dirs.daemon_socket(),
            log: dirs.daemon_log(),
        }
    }

    /// Whether to make the offer: no service, a transient daemon running, no answer yet.
    pub fn pending(&self) -> bool {
        !self.file.exists()
            && !self.service.installed()
            && probe(&self.socket).is_ok_and(|status| status.origin == protocol::Origin::Transient)
    }

    /// Keeps the answer; an accepted offer starts `tmrw daemon install` in the background, which
    /// takes over the running daemon.
    pub fn answer(&self, install: bool) -> Result<(), String> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        }
        let word = if install { "accepted" } else { "declined" };
        std::fs::write(&self.file, word)
            .map_err(|error| format!("cannot write {}: {error}", self.file.display()))?;
        if !install {
            return Ok(());
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .map_err(|error| format!("cannot open {}: {error}", self.log.display()))?;
        let exe = std::env::current_exe().map_err(|error| format!("cannot find tmrw: {error}"))?;
        Command::new(exe)
            .args(["daemon", "install"])
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|error| error.to_string())?)
            .stderr(log)
            .process_group(0)
            .spawn()
            .map(drop)
            .map_err(|error| format!("cannot run tmrw daemon install: {error}"))
    }

    /// Asks on the terminal, Enter meaning yes; for `tmrw doctor`.
    pub fn ask(&self, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<(), String> {
        let _ = write!(
            out,
            "A background daemon runs without the service: a reboot stops it and the web stays \
             offline. Install the service (once, remembered)? [Y/n] "
        );
        let _ = out.flush();
        let mut line = String::new();
        input
            .read_line(&mut line)
            .map_err(|error| error.to_string())?;
        let install = !matches!(line.trim(), "n" | "N" | "no" | "non");
        self.answer(install)?;
        let _ = writeln!(
            out,
            "{}",
            if install {
                "installing the service: 'tmrw daemon status' tells when it runs"
            } else {
                "not installed; 'tmrw daemon install' does it later"
            }
        );
        Ok(())
    }
}

impl tmrw_tui::ServiceOffer for ServiceOffer {
    fn answer(&self, install: bool) -> Result<(), String> {
        ServiceOffer::answer(self, install)
    }
}

/// The text of `tmrw.service`: the daemon of `exe`, its log in `log`.
fn unit_text(exe: &Path, log: &Path) -> String {
    format!(
        "[Unit]\nDescription=Tomorrow Code background sessions\n\n[Service]\n\
         ExecStart={} daemon --log-file {} run --origin service\n\
         Restart=on-failure\nKillMode=process\n\n[Install]\nWantedBy=default.target\n",
        exe.display(),
        log.display()
    )
}

/// The text of `tmrw.socket`: systemd listens on the web port of 127.0.0.1 and starts
/// `tmrw.service` at the first connection, handing it the socket (`LISTEN_FDS`).
fn socket_text(port: u16) -> String {
    format!(
        "[Unit]\nDescription=Tomorrow Code web port\n\n[Socket]\nListenStream=127.0.0.1:{port}\n\n\
         [Install]\nWantedBy=sockets.target\n"
    )
}

/// Before the service starts: a transient daemon stops and leaves its background sessions
/// running, so the service adopts them from their cards (`Jobs::recover`). A foreground daemon is
/// the person's own and stays: the install is refused while it runs.
pub async fn hand_over(
    paths: &DaemonPaths,
    wait: Duration,
    out: &mut dyn Write,
) -> Result<(), String> {
    let mut client = match Client::connect(paths.socket()).await {
        Ok(client) => client,
        Err(super::CallError::NotRunning) => return Ok(()),
        Err(error) => return Err(format!("cannot reach the running daemon: {error}")),
    };
    let status = client.status().await.map_err(|error| error.to_string())?;
    match status.origin {
        protocol::Origin::Service => return Ok(()),
        protocol::Origin::Foreground => {
            return Err(format!(
                "a foreground daemon is running (pid={}): stop it before installing the service",
                status.pid
            ));
        }
        protocol::Origin::Transient => {}
    }
    client
        .stop(true, wait)
        .await
        .map_err(|error| format!("cannot stop the transient daemon: {error}"))?;
    let deadline = tokio::time::Instant::now() + wait;
    while paths.socket().exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = writeln!(
        out,
        "took over the transient daemon (pid={}): its background sessions go on under the service",
        status.pid
    );
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .map_err(|error| format!("cannot run systemctl: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("systemctl --user {} failed", args.join(" ")))
    }
}

/// Connects to the daemon; with none running and `no_daemon` unset, starts a transient one.
pub async fn ensure(paths: &DaemonPaths, no_daemon: bool) -> Result<Client, super::CallError> {
    match Client::connect(paths.socket()).await {
        Err(super::CallError::NotRunning) if !no_daemon => {}
        other => return other,
    }
    let exe = std::env::current_exe()?;
    Command::new(exe)
        .args(["daemon", "--log-file"])
        .arg(paths.log())
        .args(["run", "--origin", "transient"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = tokio::time::Instant::now() + SPAWN_WAIT;
    loop {
        match Client::connect(paths.socket()).await {
            Err(super::CallError::NotRunning) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            other => return other,
        }
    }
}

/// The lines `tmrw doctor` gives for the daemon, and whether one is a problem. Nothing is written.
pub fn health(service: &Service, paths: &DaemonPaths) -> (Vec<String>, Vec<String>) {
    let mut lines = vec![if service.installed() {
        "Service: installed".to_owned()
    } else {
        "Service: not installed".to_owned()
    }];
    let mut problems = Vec::new();
    match probe(paths.socket()) {
        Ok(status) => {
            lines.push(format!(
                "Daemon: running (pid={}, version {}, {})",
                status.pid,
                status.version,
                status.origin.name()
            ));
            if status.version != protocol::VERSION {
                problems.push(format!(
                    "the daemon is version {}, tmrw is {}: run 'tmrw daemon restart'",
                    status.version,
                    protocol::VERSION
                ));
            }
        }
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.kind() == io::ErrorKind::ConnectionRefused =>
        {
            lines.push("Daemon: not running".to_owned());
            if service.installed() {
                problems.push("the service is installed but the daemon is not reachable: run 'tmrw daemon start'".to_owned());
            }
        }
        Err(error) => problems.push(format!("the daemon did not answer: {error}")),
    }
    (lines, problems)
}

/// One synchronous `status` call on the socket.
fn probe(socket: &Path) -> io::Result<DaemonStatus> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut line = serde_json::to_vec(&Request::new(1, protocol::STATUS, Value::Null))
        .map_err(io::Error::other)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer)?;
    let response: Response = serde_json::from_str(&answer).map_err(io::Error::other)?;
    let result = response
        .into_result()
        .map_err(|error| io::Error::other(error.message().to_owned()))?;
    serde_json::from_value(json!(result)).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_keeps_the_log_file() {
        let text = unit_text(
            Path::new("/home/u/.local/bin/tmrw"),
            Path::new("/home/u/.local/state/tmrw/daemon.log"),
        );
        assert!(text.contains(
            "ExecStart=/home/u/.local/bin/tmrw daemon --log-file /home/u/.local/state/tmrw/daemon.log run --origin service\n"
        ));
        assert!(text.contains("Restart=on-failure\n"));
    }

    #[test]
    fn the_socket_listens_on_the_web_port_of_loopback() {
        let text = socket_text(7420);
        assert!(text.contains("[Socket]\nListenStream=127.0.0.1:7420\n"));
        assert!(text.contains("WantedBy=sockets.target\n"));
    }
}

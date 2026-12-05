//! Updates taken by the installed daemon itself (decision of 2026-12-05). It checks the channel
//! every hour, downloads and verifies the release, and once no session is in a turn puts it in
//! place and restarts on it: the workers keep running under their guardians and are adopted again.
//! The previous binary stays beside the new one; a version that cannot start [`ATTEMPTS`] times is
//! rolled back and never taken again. `autoUpdates: false` or `DISABLE_AUTOUPDATER` freezes the
//! version.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::jobs::Jobs;
use super::protocol::VERSION;

/// The exit code of a daemon that restarts on another binary: the service starts it again.
pub const RESTART: i32 = 75;
/// Serving this long confirms a new version.
pub const CONFIRM_AFTER: Duration = Duration::from_secs(120);
const FIRST_CHECK: Duration = Duration::from_secs(5 * 60);
const EVERY: Duration = Duration::from_secs(60 * 60);
const TICK: Duration = Duration::from_secs(30);
/// Starts of a new version allowed before it is rolled back.
const ATTEMPTS: u32 = 3;

/// What the System page shows of the updates, in `data/update.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Status {
    pub checked: Option<String>,
    /// A release downloaded and verified, waiting for the sessions to rest.
    pub available: Option<String>,
    pub error: Option<String>,
    /// Versions rolled back or failing their check: never taken again.
    #[serde(default)]
    pub rejected: Vec<String>,
}

impl Status {
    pub fn read(data: &Path) -> Self {
        std::fs::read(data.join("update.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn write(&self, data: &Path) {
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let _ = store(&data.join("update.json"), &bytes);
        }
    }

    /// The line of the Maintenance section.
    pub fn detail(&self) -> String {
        let state = match (&self.available, &self.error, &self.checked) {
            (Some(version), _, _) => {
                format!("{version} prête, posée dès qu'aucune session n'est en plein tour")
            }
            (None, Some(error), _) => format!("dernier essai en échec : {error}"),
            (None, None, Some(checked)) => format!("à jour, vérifiée le {checked}"),
            (None, None, None) => "vérifiée toutes les heures par le daemon installé".to_owned(),
        };
        format!("Version {VERSION} · {state}")
    }
}

/// The asking for a check now, from the Maintenance section: `data/update-now`.
pub struct Request;

impl Request {
    pub fn make(data: &Path) -> Result<(), String> {
        std::fs::write(data.join("update-now"), b"").map_err(|error| error.to_string())
    }

    fn take(data: &Path) -> bool {
        std::fs::remove_file(data.join("update-now")).is_ok()
    }
}

/// The switch to a new binary: written before the restart, settled by the starts that follow.
#[derive(Debug, Serialize, Deserialize)]
struct Pending {
    version: String,
    exe: PathBuf,
    previous: PathBuf,
    attempts: u32,
}

pub struct Switch {
    data: PathBuf,
}

impl Switch {
    pub fn new(data: &Path) -> Self {
        Self {
            data: data.to_owned(),
        }
    }

    fn path(&self) -> PathBuf {
        self.data.join("update-pending.json")
    }

    fn read(&self) -> Option<Pending> {
        serde_json::from_slice(&std::fs::read(self.path()).ok()?).ok()
    }

    fn write(&self, pending: &Pending) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(pending).map_err(|error| error.to_string())?;
        store(&self.path(), &bytes)
    }

    /// At the start of the service: counts this start of a new version, and puts the previous
    /// binary back when the new one failed too often. `true` when the daemon must restart on it.
    pub fn on_start(&self, log: &mut dyn FnMut(&str)) -> bool {
        let Some(mut pending) = self.read() else {
            return false;
        };
        if pending.version != VERSION {
            let _ = std::fs::remove_file(self.path());
            return false;
        }
        pending.attempts += 1;
        if pending.attempts <= ATTEMPTS {
            if let Err(error) = self.write(&pending) {
                log(&format!("[update] cannot count this start: {error}"));
            }
            return false;
        }
        let _ = std::fs::remove_file(self.path());
        let mut status = Status::read(&self.data);
        status.rejected.push(pending.version.clone());
        status.available = None;
        match std::fs::rename(&pending.previous, &pending.exe) {
            Ok(()) => {
                status.error = Some(format!(
                    "{} ne démarre pas, version précédente remise",
                    pending.version
                ));
                status.write(&self.data);
                log(&format!(
                    "[update] {} did not start {ATTEMPTS} times: rolled back",
                    pending.version
                ));
                true
            }
            Err(error) => {
                status.error = Some(format!("retour arrière impossible : {error}"));
                status.write(&self.data);
                log(&format!(
                    "[update] cannot roll {} back: {error}",
                    pending.version
                ));
                false
            }
        }
    }

    /// The new version served long enough: it stays.
    pub fn confirm(&self) {
        if self
            .read()
            .is_some_and(|pending| pending.version == VERSION)
        {
            let _ = std::fs::remove_file(self.path());
        }
    }
}

/// The loop that takes the releases for the service.
pub struct Updater {
    jobs: Arc<Jobs>,
    dirs: tmrw_config::Dirs,
    /// The binary the service runs, read at start: once replaced, `/proc/self/exe` names a
    /// deleted file.
    exe: PathBuf,
    log: Arc<dyn Fn(&str) + Send + Sync>,
    restart: Box<dyn Fn() + Send + Sync>,
}

impl Updater {
    pub fn new(
        jobs: Arc<Jobs>,
        dirs: tmrw_config::Dirs,
        exe: PathBuf,
        log: Arc<dyn Fn(&str) + Send + Sync>,
        restart: Box<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            jobs,
            dirs,
            exe,
            log,
            restart,
        }
    }

    fn sibling(&self, suffix: &str) -> PathBuf {
        let name = self.exe.file_name().unwrap_or_default().to_string_lossy();
        self.exe.with_file_name(format!("{name}.{suffix}"))
    }

    pub async fn run(self) {
        let mut next = Instant::now() + FIRST_CHECK;
        let mut ready: Option<String> = None;
        loop {
            tokio::time::sleep(TICK).await;
            let asked = Request::take(self.dirs.data());
            if ready.is_none() && (asked || Instant::now() >= next) {
                next = Instant::now() + EVERY;
                if asked || crate::update::automatic(&self.dirs) {
                    ready = self.stage().await;
                }
            }
            if let Some(version) = &ready
                && !self.jobs.busy()
            {
                match self.swap(version) {
                    Ok(()) => {
                        (self.log)(&format!("[update] restarting on {version}"));
                        (self.restart)();
                        return;
                    }
                    Err(error) => {
                        self.fail(&format!("{version} : {error}"));
                        ready = None;
                    }
                }
            }
        }
    }

    /// Downloads and verifies the newer release, writes it beside the binary and checks that it
    /// runs and names its version.
    async fn stage(&self) -> Option<String> {
        let data = self.dirs.data();
        let mut status = Status::read(data);
        status.checked = Some(now());
        status.write(data);
        let downloaded = match crate::update::newer(&self.dirs, &status.rejected).await {
            Ok(Some(downloaded)) => downloaded,
            Ok(None) => {
                status.available = None;
                status.error = None;
                status.write(data);
                return None;
            }
            Err(error) => {
                self.fail(&error);
                return None;
            }
        };
        let version = downloaded.version;
        let staged = self.sibling("new");
        if let Err(error) = crate::update::replace(&staged, &downloaded.bytes) {
            self.fail(&error);
            return None;
        }
        let answer = tokio::time::timeout(
            Duration::from_secs(20),
            tokio::process::Command::new(&staged)
                .arg("--version")
                .output(),
        )
        .await;
        let runs = matches!(&answer, Ok(Ok(output))
            if output.status.success() && String::from_utf8_lossy(&output.stdout).contains(&version));
        if !runs {
            let _ = std::fs::remove_file(&staged);
            let mut status = Status::read(data);
            status.rejected.push(version.clone());
            status.write(data);
            self.fail(&format!("{version} ne répond pas à --version"));
            return None;
        }
        let mut status = Status::read(data);
        status.available = Some(version.clone());
        status.error = None;
        status.write(data);
        (self.log)(&format!(
            "[update] {version} ready, waiting for the sessions to rest"
        ));
        Some(version)
    }

    /// Keeps the running binary as `.previous` and renames the new one over it.
    fn swap(&self, version: &str) -> Result<(), String> {
        let previous = self.sibling("previous");
        let _ = std::fs::remove_file(&previous);
        std::fs::hard_link(&self.exe, &previous)
            .or_else(|_| std::fs::copy(&self.exe, &previous).map(|_| ()))
            .map_err(|error| format!("cannot keep the previous binary: {error}"))?;
        Switch::new(self.dirs.data()).write(&Pending {
            version: version.to_owned(),
            exe: self.exe.clone(),
            previous,
            attempts: 0,
        })?;
        std::fs::rename(self.sibling("new"), &self.exe).map_err(|error| error.to_string())
    }

    fn fail(&self, error: &str) {
        let data = self.dirs.data();
        let mut status = Status::read(data);
        status.error = Some(error.to_owned());
        status.write(data);
        (self.log)(&format!("[update] {error}"));
    }
}

/// `bytes` written beside `path` and renamed over it.
fn store(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let folder = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|error| error.to_string())?;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    file.persist(path)
        .map_err(|error| error.error.to_string())?;
    Ok(())
}

fn now() -> String {
    jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

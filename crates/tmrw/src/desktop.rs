//! `tmrw desktop`: the web client of the daemon in a Chromium app window of its own (profile in
//! `<data>/desktop`, no bar, its own icon), paired by a one-time link. `install` and `uninstall`
//! place and remove the `.desktop` entry and the icon in the XDG folders.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::{Args, Subcommand};
use tmrw_web::Devices;

const BROWSERS: [&str; 6] = [
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "brave-browser",
    "microsoft-edge",
];
const ICON: &str = include_str!("../../../web/app/public/icons/icon.svg");
const ENTRY: &str = "tmrw.desktop";

#[derive(Debug, Args, Default)]
pub struct DesktopArgs {
    #[command(subcommand)]
    command: Option<DesktopCommand>,
    /// Open this session on its page
    #[arg(long, value_name = "ID")]
    session: Option<String>,
}

#[derive(Debug, Subcommand)]
enum DesktopCommand {
    /// Place the .desktop entry and the icon in the XDG folders
    Install,
    /// Remove them
    Uninstall,
}

impl DesktopArgs {
    /// Returns the exit code.
    pub async fn run(
        &self,
        dirs: &tmrw_config::Dirs,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> i32 {
        let data = dirs.data();
        let result = match self.command {
            Some(DesktopCommand::Install) => install(data, out),
            Some(DesktopCommand::Uninstall) => uninstall(data, out),
            None => match ensure_daemon(dirs).await {
                Ok(()) => open(data, self.session.as_deref(), out),
                Err(error) => Err(std::io::Error::other(error.to_string())),
            },
        };
        match result {
            Ok(()) => 0,
            Err(error) => {
                let _ = writeln!(err, "tmrw desktop: {error}");
                1
            }
        }
    }
}

/// The window needs the web server of the daemon: starts a transient daemon when none runs.
async fn ensure_daemon(dirs: &tmrw_config::Dirs) -> Result<(), crate::daemon::CallError> {
    let paths = crate::daemon::DaemonPaths::from_dirs(dirs, None);
    crate::daemon::ensure(&paths, false).await.map(drop)
}

/// Opens the window, or the default browser when no Chromium is installed. The window is unique:
/// the same profile directory makes Chromium hand the address to the window that is already open.
fn open(data: &Path, session: Option<&str>, out: &mut dyn Write) -> std::io::Result<()> {
    let base = format!(
        "http://127.0.0.1:{}/pair",
        crate::web_pair::port(Path::new("."))
    );
    let pairing = Devices::new(data).mint(&base)?;
    let next = session.map_or_else(
        || "&next=/sessions%3Ff%3Dplanned".to_owned(),
        |id| format!("&next=/session%3Fs%3D{id}"),
    );
    let link = format!("{base}?shell=1{next}#{}", pairing.code);
    let spawn = |mut command: Command| {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    };
    let profile = data.join("desktop");
    let launched = browser().is_some_and(|path| {
        let mut command = Command::new(path);
        command
            .arg(format!("--app={link}"))
            .arg(format!("--user-data-dir={}", profile.display()));
        spawn(command)
    });
    if launched {
        return Ok(());
    }
    let _ = writeln!(
        out,
        "No Chromium browser found: opening the default browser. Install the page as an app (PWA) from its menu."
    );
    let mut command = Command::new("xdg-open");
    command.arg(&link);
    if spawn(command) {
        Ok(())
    } else {
        Err(std::io::Error::other("xdg-open is not available"))
    }
}

fn browser() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    BROWSERS.iter().find_map(|name| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

/// `$XDG_DATA_HOME` is the parent of the data directory of tmrw.
fn share(data: &Path) -> PathBuf {
    data.parent().unwrap_or(data).to_path_buf()
}

fn install(data: &Path, out: &mut dyn Write) -> std::io::Result<()> {
    let share = share(data);
    let icons = share.join("icons/hicolor/scalable/apps");
    std::fs::create_dir_all(&icons)?;
    std::fs::write(icons.join("tmrw.svg"), ICON)?;
    let apps = share.join("applications");
    std::fs::create_dir_all(&apps)?;
    let exe = std::env::current_exe()?;
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=tmrw\nComment=Tomorrow Code\nExec={} desktop\nIcon=tmrw\nCategories=Development;\nStartupWMClass=tmrw\nTerminal=false\n",
        exe.display()
    );
    std::fs::write(apps.join(ENTRY), entry)?;
    writeln!(out, "Installed {}", apps.join(ENTRY).display())
}

fn uninstall(data: &Path, out: &mut dyn Write) -> std::io::Result<()> {
    let share = share(data);
    for path in [
        share.join("applications").join(ENTRY),
        share.join("icons/hicolor/scalable/apps/tmrw.svg"),
    ] {
        match std::fs::remove_file(&path) {
            Ok(()) => writeln!(out, "Removed {}", path.display())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

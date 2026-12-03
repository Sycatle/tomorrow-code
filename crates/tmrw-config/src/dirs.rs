use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

/// A directory of tmrw could not be placed: no XDG variable names it and `HOME` is unset or empty.
/// Falling back on the working directory would put the login and the journal in the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoHome;

impl fmt::Display for NoHome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "HOME is not set: set it, or XDG_DATA_HOME, XDG_STATE_HOME and XDG_CONFIG_HOME, \
             so that tmrw knows where to keep its files",
        )
    }
}

impl std::error::Error for NoHome {}

/// Where tmrw keeps its files, found once: the XDG directories, each with a `tmrw` segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dirs {
    data: PathBuf,
    state: PathBuf,
    config: PathBuf,
    runtime: PathBuf,
}

impl Dirs {
    /// From `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CONFIG_HOME` (each when set and not empty),
    /// else from `HOME`: `~/.local/share`, `~/.local/state`, `~/.config`.
    pub fn from_env() -> Result<Self, NoHome> {
        Self::resolve(|var| std::env::var_os(var))
    }

    /// The directories as the variables of a run place them, which are not always the process's.
    pub fn from_vars(vars: &HashMap<String, String>) -> Result<Self, NoHome> {
        Self::resolve(|var| vars.get(var).map(OsString::from))
    }

    fn resolve(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, NoHome> {
        let xdg = |var: &str, fallback: &[&str]| -> Result<PathBuf, NoHome> {
            let base = match lookup(var).filter(|dir| !dir.is_empty()) {
                Some(dir) => PathBuf::from(dir),
                None => {
                    let home = lookup("HOME")
                        .filter(|home| !home.is_empty())
                        .ok_or(NoHome)?;
                    fallback
                        .iter()
                        .fold(PathBuf::from(home), |path, segment| path.join(segment))
                }
            };
            Ok(base.join("tmrw"))
        };
        let state = xdg("XDG_STATE_HOME", &[".local", "state"])?;
        // The daemon's socket lives in `$XDG_RUNTIME_DIR`, which systemd makes per user and 0700;
        // without it, beside the state.
        let runtime = lookup("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| state.clone(), |dir| PathBuf::from(dir).join("tmrw"));
        Ok(Self {
            data: xdg("XDG_DATA_HOME", &[".local", "share"])?,
            state,
            config: xdg("XDG_CONFIG_HOME", &[".config"])?,
            runtime,
        })
    }

    /// Where the login and the journal live.
    pub fn data(&self) -> &Path {
        &self.data
    }

    /// Where the log file lives.
    pub fn state(&self) -> &Path {
        &self.state
    }

    /// Where the user's `tmrw.jsonc` and the account registry live.
    pub fn config(&self) -> &Path {
        &self.config
    }

    pub fn journal(&self) -> PathBuf {
        self.data.join("journal.db")
    }

    /// The registry of named accounts (0600). It holds no token, only where each account's tokens
    /// are.
    pub fn accounts_registry(&self) -> PathBuf {
        self.config.join("accounts.json")
    }

    /// Where `tmrw login --account <name>` keeps the tokens it obtained.
    pub fn accounts_dir(&self) -> PathBuf {
        self.data.join("accounts")
    }

    /// The folder of the daemon's socket: `$XDG_RUNTIME_DIR/tmrw`, else the state folder.
    pub fn runtime(&self) -> &Path {
        &self.runtime
    }

    /// The daemon's control socket (0600, in a 0700 folder).
    pub fn daemon_socket(&self) -> PathBuf {
        self.runtime.join("daemon.sock")
    }

    /// The single-instance lock of the daemon, which holds its pid.
    pub fn daemon_lock(&self) -> PathBuf {
        self.state.join("daemon.lock")
    }

    /// The daemon's log, unless `--log-file` names another.
    pub fn daemon_log(&self) -> PathBuf {
        self.state.join("daemon.log")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(vars: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        let vars = vars.to_vec();
        move |name| {
            vars.iter()
                .find(|(var, _)| *var == name)
                .map(|(_, value)| OsString::from(value))
        }
    }

    #[test]
    fn home_places_the_three_directories() {
        let dirs = Dirs::resolve(lookup(&[("HOME", "/home/a")])).unwrap();
        assert_eq!(dirs.data(), Path::new("/home/a/.local/share/tmrw"));
        assert_eq!(dirs.state(), Path::new("/home/a/.local/state/tmrw"));
        assert_eq!(dirs.config(), Path::new("/home/a/.config/tmrw"));
        assert_eq!(
            dirs.journal(),
            Path::new("/home/a/.local/share/tmrw/journal.db")
        );
        assert_eq!(
            dirs.accounts_registry(),
            Path::new("/home/a/.config/tmrw/accounts.json")
        );
        assert_eq!(
            dirs.accounts_dir(),
            Path::new("/home/a/.local/share/tmrw/accounts")
        );
    }

    #[test]
    fn the_variables_of_a_run_place_the_directories() {
        let vars = HashMap::from([("HOME".to_owned(), "/home/b".to_owned())]);
        assert_eq!(
            Dirs::from_vars(&vars).unwrap().config(),
            Path::new("/home/b/.config/tmrw")
        );
        assert_eq!(Dirs::from_vars(&HashMap::new()), Err(NoHome));
    }

    #[test]
    fn a_non_empty_xdg_variable_wins_and_an_empty_one_is_ignored() {
        let dirs = Dirs::resolve(lookup(&[
            ("HOME", "/home/a"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_STATE_HOME", ""),
            ("XDG_CONFIG_HOME", "/conf"),
        ]))
        .unwrap();
        assert_eq!(dirs.data(), Path::new("/data/tmrw"));
        assert_eq!(dirs.state(), Path::new("/home/a/.local/state/tmrw"));
        assert_eq!(dirs.config(), Path::new("/conf/tmrw"));
    }

    #[test]
    fn the_daemon_socket_is_in_the_runtime_folder_else_beside_the_state() {
        let dirs = Dirs::resolve(lookup(&[
            ("HOME", "/h"),
            ("XDG_RUNTIME_DIR", "/run/user/1"),
        ]))
        .unwrap();
        assert_eq!(
            dirs.daemon_socket(),
            Path::new("/run/user/1/tmrw/daemon.sock")
        );
        assert_eq!(
            dirs.daemon_log(),
            Path::new("/h/.local/state/tmrw/daemon.log")
        );
        let dirs = Dirs::resolve(lookup(&[("HOME", "/h")])).unwrap();
        assert_eq!(
            dirs.daemon_socket(),
            Path::new("/h/.local/state/tmrw/daemon.sock")
        );
    }

    #[test]
    fn without_home_the_directories_are_an_error_unless_xdg_names_them_all() {
        assert_eq!(Dirs::resolve(lookup(&[])), Err(NoHome));
        assert_eq!(Dirs::resolve(lookup(&[("HOME", "")])), Err(NoHome));
        assert_eq!(
            Dirs::resolve(lookup(&[("XDG_DATA_HOME", "/data")])),
            Err(NoHome)
        );
        let all = [
            ("XDG_DATA_HOME", "/d"),
            ("XDG_STATE_HOME", "/s"),
            ("XDG_CONFIG_HOME", "/c"),
        ];
        assert!(Dirs::resolve(lookup(&all)).is_ok());
    }
}

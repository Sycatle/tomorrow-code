//! The debug log of a session, as Claude Code's: `--debug [filter]`, `--debug-file <path>` and
//! `/debug` write the `tracing` events at the debug level to a file of their own, one per session
//! in the `debug` folder of tmrw's state directory, beside `tmrw.log`, unless `--debug-file`
//! names it. `tmrw.log` keeps its own level.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use tracing_subscriber::Registry;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::reload::Handle;

/// The categories of Claude Code's `--debug` filter, and the crates that log them.
const CATEGORIES: [(&str, &str); 12] = [
    ("api", "tmrw_provider"),
    ("hooks", "tmrw_hooks"),
    ("mcp", "tmrw_mcp"),
    ("tools", "tmrw_tools"),
    ("sandbox", "tmrw_sandbox"),
    ("permissions", "tmrw_policy"),
    ("context", "tmrw_context"),
    ("memory", "tmrw_context"),
    ("store", "tmrw_store"),
    ("tui", "tmrw_tui"),
    ("config", "tmrw_config"),
    ("agent", "tmrw_core"),
];

/// Which events the debug log keeps: `hooks,mcp` keeps those categories alone, `!hooks,!mcp`
/// every one but them, nothing (`--debug` alone) every one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DebugFilter {
    kept: Vec<String>,
    left_out: Vec<String>,
}

impl DebugFilter {
    /// Reads the filter of `--debug`, categories separated by commas; a name that is not a
    /// category is taken as a `tracing` target.
    pub fn parse(spec: &str) -> Self {
        let target = |name: &str| {
            CATEGORIES
                .iter()
                .find(|(category, _)| category.eq_ignore_ascii_case(name))
                .map_or(name, |(_, target)| target)
                .to_owned()
        };
        let mut filter = Self::default();
        for name in spec
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            match name.strip_prefix('!') {
                Some(name) => filter.left_out.push(target(name.trim())),
                None => filter.kept.push(target(name)),
            }
        }
        filter
    }

    fn targets(&self) -> Targets {
        let default = match self.kept.is_empty() {
            true => LevelFilter::DEBUG,
            false => LevelFilter::OFF,
        };
        Targets::new()
            .with_default(default)
            .with_targets(
                self.kept
                    .iter()
                    .map(|target| (target.clone(), LevelFilter::DEBUG)),
            )
            .with_targets(
                self.left_out
                    .iter()
                    .map(|target| (target.clone(), LevelFilter::OFF)),
            )
    }
}

/// Where the events of the debug log go, once a file is open.
#[derive(Clone, Default)]
pub struct Sink(Arc<Mutex<Option<File>>>);

impl io::Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            Some(file) => file.write(buf),
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

/// The debug log of the process: off until `--debug`, `--debug-file` or `/debug` turns it on.
pub struct DebugLog {
    handle: Handle<Targets, Registry>,
    sink: Sink,
    /// The folder of the per-session files, in the state directory.
    folder: Option<PathBuf>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The file written, once on.
    path: Option<PathBuf>,
    /// `--debug-file`: the file keeps its name.
    named: bool,
    filter: DebugFilter,
}

static LOG: OnceLock<DebugLog> = OnceLock::new();

impl DebugLog {
    /// The filter the debug layer starts with: nothing passes.
    pub fn off() -> Targets {
        Targets::new().with_default(LevelFilter::OFF)
    }

    /// Installs the debug log of the process, whose layer filters through `handle` and writes to
    /// `sink`; `folder` holds the per-session files.
    pub fn install(handle: Handle<Targets, Registry>, sink: Sink, folder: Option<PathBuf>) {
        let _ = LOG.set(Self {
            handle,
            sink,
            folder,
            state: Mutex::default(),
        });
    }

    /// The debug log of the process, once [`Self::install`] ran.
    pub fn get() -> Option<&'static Self> {
        LOG.get()
    }

    /// Turns the log on with `filter`, to `file` when `--debug-file` names one, else to a file
    /// of the `debug` folder named after the process until [`Self::name_session`].
    ///
    /// # Errors
    /// The file cannot be opened.
    pub fn enable(&self, filter: DebugFilter, file: Option<&Path>) -> Result<PathBuf, String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let path = match (file, &state.path) {
            (Some(file), _) => file.to_path_buf(),
            (None, Some(path)) => path.clone(),
            (None, None) => self
                .folder
                .as_ref()
                .ok_or("there is no state directory for the debug log")?
                .join(format!("{}.txt", std::process::id())),
        };
        if state.path.as_ref() != Some(&path) {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
            }
            let opened = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
            *self.sink.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(opened);
            state.named |= file.is_some();
        }
        self.handle
            .reload(filter.targets())
            .map_err(|error| error.to_string())?;
        state.filter = filter;
        state.path = Some(path.clone());
        Ok(path)
    }

    /// Whether the log is on.
    pub fn is_on(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .path
            .is_some()
    }

    /// The file of the log, once on.
    pub fn path(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .path
            .clone()
    }

    /// Names the file after the session `id` that has just opened, as Claude Code's
    /// `debug/<session>.txt`, with `debug/latest` pointing at it. A file `--debug-file` names
    /// keeps its name.
    pub fn name_session(&self, id: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (Some(path), Some(folder), false) = (&state.path, &self.folder, state.named) else {
            return;
        };
        let named = folder.join(format!("{id}.txt"));
        if *path == named || std::fs::rename(path, &named).is_err() {
            return;
        }
        #[cfg(unix)]
        {
            let latest = folder.join("latest");
            let _ = std::fs::remove_file(&latest);
            let _ = std::os::unix::fs::symlink(&named, &latest);
        }
        state.path = Some(named);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filter_keeps_or_leaves_out_categories() {
        let kept = DebugFilter::parse("hooks, mcp");
        assert_eq!(kept.kept, ["tmrw_hooks", "tmrw_mcp"]);
        let out = DebugFilter::parse("!api,!tmrw_store");
        assert_eq!(out.left_out, ["tmrw_provider", "tmrw_store"]);
        assert!(DebugFilter::parse("") == DebugFilter::default());
    }
}

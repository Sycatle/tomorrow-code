//! `FileChanged`: the files the hooks watch, looked at every half second. Whatever changes a file
//! (a tool, a command, another program) fires the hooks, as Claude Code's watcher does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tmrw_hooks::{Fire, HookEvent, Hooks};

use super::switcher::Switcher;

/// How often the watched files are looked at.
const PERIOD: Duration = Duration::from_millis(500);

/// What a file was when last looked at: absent, or its modification time and length.
type Seen = Option<(SystemTime, u64)>;

/// The watch of a session, which ends with it.
pub(super) struct FileWatch {
    task: tokio::task::AbortHandle,
}

impl FileWatch {
    /// Starts watching when a `FileChanged` hook listens; `switcher` tells which session the
    /// hooks fire in.
    pub(super) fn start(hooks: &Hooks, switcher: Switcher) -> Option<Self> {
        if !hooks.listens(HookEvent::FileChanged) {
            return None;
        }
        let hooks = hooks.clone();
        let task = tokio::spawn(async move {
            let mut seen = HashMap::<PathBuf, Seen>::new();
            let mut ticks = tokio::time::interval(PERIOD);
            loop {
                ticks.tick().await;
                let files = hooks.watched_files();
                seen.retain(|file, _| files.contains(file));
                for file in files {
                    let now = look(&file).await;
                    // A file put on the list now is seen as it is: nothing changed yet.
                    let Some(before) = seen.insert(file.clone(), now) else {
                        continue;
                    };
                    if let Some(event) = change(before, now) {
                        fire(&hooks, &switcher.session_id(), &file, event).await;
                    }
                }
            }
        });
        Some(Self {
            task: task.abort_handle(),
        })
    }
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn look(file: &Path) -> Seen {
    let metadata = tokio::fs::metadata(file).await.ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

/// The `event` of `FileChanged`: `add`, `change` or `unlink`; `None` when nothing changed.
fn change(before: Seen, now: Seen) -> Option<&'static str> {
    match (before, now) {
        (None, Some(_)) => Some("add"),
        (Some(_), None) => Some("unlink"),
        (Some(before), Some(now)) if before != now => Some("change"),
        _ => None,
    }
}

/// `FileChanged` on `file`, its matchers comparing its name. Its `watchPaths` replace the list.
async fn fire(hooks: &Hooks, session: &str, file: &Path, event: &str) {
    let name = file
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let fire = Fire::new(HookEvent::FileChanged, session)
        .target(name)
        .field("file_path", file.display().to_string())
        .field("event", event);
    hooks.fire(fire).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_an_add_a_change_or_an_unlink() {
        let at = |secs| Some((SystemTime::UNIX_EPOCH + Duration::from_secs(secs), 1));
        assert_eq!(change(None, at(1)), Some("add"));
        assert_eq!(change(at(1), None), Some("unlink"));
        assert_eq!(change(at(1), at(2)), Some("change"));
        assert_eq!(change(at(1), at(1)), None);
        assert_eq!(change(None, None), None);
    }
}

//! What a long call shows while it runs: the last lines a command printed. The session that runs
//! the call sets a [`PROGRESS`] sink around it (`tmrw-core` turns what it gets into an event for
//! the screens); without one, nothing is reported.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// Takes the last lines of the output of the call that runs.
pub type ProgressSink = Arc<dyn Fn(Vec<String>) + Send + Sync>;

tokio::task_local! {
    /// Where the call that runs reports its progress.
    pub static PROGRESS: ProgressSink;
}

/// The lines a live tail shows.
pub const TAIL_LINES: usize = 5;
/// How often the output is read again.
const EVERY: Duration = Duration::from_secs(1);
/// What is read of the end of the output.
const TAIL_BYTES: u64 = 8 * 1024;

/// Reads the end of the file `path` every second and reports its last lines when they changed.
/// Never returns: it runs beside the command and is dropped with it.
pub(crate) async fn tail(path: &std::path::Path) {
    let Ok(sink) = PROGRESS.try_with(Arc::clone) else {
        return std::future::pending().await;
    };
    let mut shown = Vec::new();
    loop {
        tokio::time::sleep(EVERY).await;
        let Some(lines) = last_lines(path).await else {
            continue;
        };
        if !lines.is_empty() && lines != shown {
            shown.clone_from(&lines);
            sink(lines);
        }
    }
}

async fn last_lines(path: &std::path::Path) -> Option<Vec<String>> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let len = file.metadata().await.ok()?.len();
    file.seek(std::io::SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .await
        .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await.ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<String> = text
        .lines()
        // A progress bar rewrites its line with `\r`: its last state counts. The `\r` goes before
        // the escapes, which the stripping would take with them.
        .map(|line| {
            let last = line.rsplit('\r').next().unwrap_or(line);
            String::from_utf8_lossy(&strip_ansi_escapes::strip(last.as_bytes()))
                .trim_end()
                .to_owned()
        })
        .filter(|line| !line.trim().is_empty())
        .collect();
    let skip = lines.len().saturating_sub(TAIL_LINES);
    Some(lines.into_iter().skip(skip).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_last_lines_are_read_without_blanks_and_carriage_returns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out");
        std::fs::write(&path, "a\nb\n\nc\r\nd\ne\n10%\r50%\nf\n").unwrap();

        let lines = last_lines(&path).await.unwrap();

        assert_eq!(lines, ["c", "d", "e", "50%", "f"]);
    }
}

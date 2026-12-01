//! The most a command may write to its output file: past it the command is stopped and the file
//! is cut there, so that a runaway command does not fill the disk.
//!
//! The size is looked at every half second, so a command may write past the cap before it is
//! stopped: what it writes in half a second, half a gigabyte at most for a disk that takes
//! 1 GB/s. The file is cut back to the cap afterwards; the disk must hold the overshoot meanwhile.

use std::path::Path;
use std::time::Duration;

/// Claude Code's cap on a tool result written to disk.
const DEFAULT_BYTES: u64 = 1 << 30;
/// How often the size of a running command's output file is looked at.
const CHECK: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutputCap {
    bytes: u64,
}

impl Default for OutputCap {
    fn default() -> Self {
        Self::new(DEFAULT_BYTES)
    }
}

impl OutputCap {
    pub(crate) fn new(bytes: u64) -> Self {
        Self { bytes }
    }

    /// Resolves once the file at `path` weighs more than the cap.
    pub(crate) async fn exceeded(self, path: &Path) {
        loop {
            tokio::time::sleep(CHECK).await;
            if tokio::fs::metadata(path)
                .await
                .is_ok_and(|meta| meta.len() > self.bytes)
            {
                return;
            }
        }
    }

    /// Cuts the file at `path` at the cap, once its command is stopped, and returns the note that
    /// says so.
    pub(crate) async fn cut(self, path: &Path) -> String {
        if let Ok(file) = tokio::fs::OpenOptions::new().write(true).open(path).await {
            let _ = file.set_len(self.bytes).await;
        }
        let size = match self.bytes >= 1 << 20 {
            true => format!("{} MB", self.bytes >> 20),
            false => format!("{} KB", self.bytes >> 10),
        };
        format!(
            "[The output reached the limit of {size}: the command was stopped and its output \
             file cut there. Run it again with less output, or redirect it to a file you search.]"
        )
    }
}

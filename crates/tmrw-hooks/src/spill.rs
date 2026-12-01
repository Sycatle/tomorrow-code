//! The bound on what a hook adds to the context: each `additionalContext`, `systemMessage` and
//! plain stdout is capped at 10,000 characters. Over it, the text goes to a file and a preview
//! of its first 2,000 characters takes its place.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const CAP: usize = 10_000;
const PREVIEW: usize = 2_000;

#[derive(Debug)]
pub(crate) struct Spill {
    dir: PathBuf,
    next: AtomicU64,
}

impl Spill {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            next: AtomicU64::new(1),
        }
    }

    /// `text` as the model may read it: whole up to the cap, else a preview and the file that
    /// holds the rest.
    pub(crate) fn bound(&self, text: String) -> String {
        if text.chars().count() <= CAP {
            return text;
        }
        let preview = text.chars().take(PREVIEW).collect::<String>();
        let size = human(text.len());
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let path = self
            .dir
            .join(format!("hook-output-{}-{n}.txt", std::process::id()));
        let saved = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(&path, &text));
        let head = match saved {
            Ok(()) => format!(
                "Output too large ({size}). Full output saved to: {}",
                path.display()
            ),
            Err(_) => format!("Output too large ({size}), and it could not be saved."),
        };
        format!(
            "<persisted-output>\n{head}\n\nPreview (first 2KB):\n{preview}\n...\n</persisted-output>"
        )
    }
}

fn human(bytes: usize) -> String {
    let kb = bytes as f64 / 1024.0;
    match kb < 1024.0 {
        true => format!("{kb:.1}KB"),
        false => format!("{:.1}MB", kb / 1024.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_within_the_cap_stays_and_a_longer_one_is_saved_with_a_preview() {
        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::new(dir.path().join("hooks"));
        let short = "é".repeat(CAP);
        assert_eq!(spill.bound(short.clone()), short);

        let long = format!("{}{}", "a".repeat(PREVIEW), "b".repeat(CAP));
        let bounded = spill.bound(long.clone());
        assert!(bounded.starts_with("<persisted-output>\nOutput too large (11.7KB)."));
        assert!(bounded.contains(&format!(
            "Preview (first 2KB):\n{}\n...",
            "a".repeat(PREVIEW)
        )));
        assert!(!bounded.contains(&"b".repeat(10)));
        let path = bounded
            .split("saved to: ")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), long);
    }
}

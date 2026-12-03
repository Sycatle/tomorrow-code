//! Plan mode as Claude Code runs it: the plan file of each session, the reminders that tell the
//! model the rules of the mode as the turns go on, and the `EnterPlanMode` and `ExitPlanMode`
//! tools of the terminal client. The rules themselves are the policy's (`Mode::Plan`): a file
//! tool asks before it changes anything but the plan file.

mod reminders;
mod tools;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

pub use reminders::{PlanReminders, SubagentPlanReminders};
pub use tools::{ENTER, EXIT, EnterPlanMode, ExitPlanMode};

use super::permissions::Permissions;

/// The most characters of the prompt a plan file is named after, as Claude Code.
const SLUG_CHARS: usize = 30;

const ADJECTIVES: &[&str] = &[
    "amber", "bold", "brisk", "calm", "clear", "cosmic", "crisp", "distant", "eager", "gentle",
    "golden", "humble", "keen", "lively", "lucid", "mellow", "nimble", "quiet", "robust", "rustic",
    "serene", "silver", "steady", "sunny", "swift", "tidy", "unified", "vivid", "warm", "wise",
];

const NOUNS: &[&str] = &[
    "anchor", "aurora", "brook", "canyon", "cedar", "comet", "delta", "ember", "falcon", "fern",
    "glacier", "harbor", "heron", "island", "lantern", "maple", "meadow", "newell", "orchid",
    "otter", "pebble", "pond", "prairie", "quartz", "river", "sparrow", "summit", "thistle",
    "whisper", "willow",
];

/// The plan files of the sessions of a harness, in one directory (`~/.config/tmrw/plans`, where
/// Claude Code has `~/.claude/plans`). A session's file is named the first time it is asked for,
/// after the prompt that led there, and the policy lets that session's calls read and write it,
/// by its exact path, from then on. Without a directory of the user's (no home), sessions have no
/// plan file: nothing falls back to a directory others could share.
pub struct Plans {
    /// The directory, free of symbolic links once it exists.
    dir: Option<PathBuf>,
    permissions: Permissions,
    files: Mutex<HashMap<String, PathBuf>>,
}

impl Plans {
    pub fn new(dir: Option<PathBuf>, permissions: Permissions) -> Self {
        Self {
            dir,
            permissions,
            files: Mutex::default(),
        }
    }

    /// The plan file of `session`, named after `seed` (the prompt) if it has none yet: the
    /// words of the prompt, two random words, and a number if another file or session has the
    /// name. The directory is made; the file is not. `None` without a directory to make it in.
    pub fn file(&self, session: &str, seed: &str) -> Option<PathBuf> {
        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(file) = files.get(session) {
            return Some(file.clone());
        }
        let dir = self.dir.as_ref()?;
        std::fs::create_dir_all(dir).ok()?;
        // The policy knows the file by its exact path: one without links.
        let dir = dir.canonicalize().ok()?;
        let file = free(&dir, &name(seed), &files);
        self.open(&mut files, session, file.clone());
        Some(file)
    }

    /// Takes `file` back as the plan file of `session`, as a resumed conversation names it, if it
    /// lies in the directory of the plans.
    pub fn resume(&self, session: &str, file: &Path) {
        let inside = self
            .dir
            .as_ref()
            .and_then(|dir| dir.canonicalize().ok())
            .is_some_and(|dir| file.parent() == Some(dir.as_path()));
        if inside {
            let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
            self.open(&mut files, session, file.to_path_buf());
        }
    }

    fn open(&self, files: &mut HashMap<String, PathBuf>, session: &str, file: PathBuf) {
        self.permissions.open_plan_file(session, &file);
        files.insert(session.to_owned(), file);
    }

    /// The plan file of `session`, if one was named.
    pub fn named(&self, session: &str) -> Option<PathBuf> {
        self.files
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .cloned()
    }

    /// The permissions whose mode tells whether a session plans.
    fn permissions(&self) -> &Permissions {
        &self.permissions
    }
}

/// The plan the model wrote to `file`, if it wrote one that holds something.
async fn read_plan(file: &Path) -> Option<String> {
    tokio::fs::read_to_string(file)
        .await
        .ok()
        .filter(|plan| !plan.trim().is_empty())
}

/// `<base>.md` in `dir`, or `<base>-<n>.md` with the first `n` that no file and no session in
/// `taken` holds.
fn free(dir: &Path, base: &str, taken: &HashMap<String, PathBuf>) -> PathBuf {
    (0..)
        .map(|n| match n {
            0 => dir.join(format!("{base}.md")),
            n => dir.join(format!("{base}-{n}.md")),
        })
        .find(|file| {
            std::fs::symlink_metadata(file).is_err() && !taken.values().any(|open| open == file)
        })
        .expect("a free name is found")
}

/// A file name for a plan: the words of `seed`, lower case, cut at [`SLUG_CHARS`], then an
/// adjective and a noun picked at random.
fn name(seed: &str) -> String {
    let mut slug = String::new();
    for word in seed
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let extra = usize::from(!slug.is_empty()) + word.len();
        if slug.len() + extra > SLUG_CHARS {
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word.to_ascii_lowercase());
    }
    let mut bytes = [0u8; 2];
    getrandom::fill(&mut bytes).expect("the system provides randomness");
    let adjective = ADJECTIVES[usize::from(bytes[0]) % ADJECTIVES.len()];
    let noun = NOUNS[usize::from(bytes[1]) % NOUNS.len()];
    match slug.is_empty() {
        true => format!("{adjective}-{noun}"),
        false => format!("{slug}-{adjective}-{noun}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_file_is_named_after_the_words_of_the_prompt() {
        let named = name("Plan something: the auth/session flow!");
        assert!(named.starts_with("plan-something-the-auth-"), "{named}");
        let words = named.split('-').collect::<Vec<_>>();
        assert!(ADJECTIVES.contains(&words[words.len() - 2]), "{named}");
        assert!(NOUNS.contains(&words[words.len() - 1]), "{named}");
        let prefix = &named[..named.len() - words[words.len() - 1].len() - 1];
        let prefix = &prefix[..prefix.len() - words[words.len() - 2].len() - 1];
        assert!(prefix.len() <= SLUG_CHARS, "{named}");

        assert_eq!(name("??").split('-').count(), 2, "random words only");
    }

    #[test]
    fn a_name_another_file_or_session_holds_gets_a_number() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fix-calm-river.md"), "").unwrap();
        let taken = HashMap::from([("a".to_owned(), dir.path().join("fix-calm-river-1.md"))]);

        assert_eq!(
            free(dir.path(), "fix-calm-river", &taken),
            dir.path().join("fix-calm-river-2.md")
        );
        assert_eq!(
            free(dir.path(), "other", &taken),
            dir.path().join("other.md")
        );
    }
}

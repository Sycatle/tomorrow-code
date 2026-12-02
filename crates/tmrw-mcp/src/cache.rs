//! What each stdio server listed when it last connected, kept from one session to the next so that
//! the server can start on first use: its tools and prompts are known before it runs.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use rmcp::model::{Prompt, Tool};
use serde::{Deserialize, Serialize};

/// Serializes the writes of the file within the process. Two processes that write at once lose
/// one entry at worst: the server then connects at start next time.
static WRITES: Mutex<()> = Mutex::new(());

/// `$XDG_CACHE_HOME/tmrw/mcp-listings.json`, or `~/.cache/tmrw/mcp-listings.json`.
#[derive(Debug, Clone)]
pub(crate) struct ListingCache {
    path: PathBuf,
}

/// What a server listed, for the configuration it had then.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Listing {
    /// A hash of the configuration: another command, other arguments or another environment
    /// make the listing stale.
    fingerprint: String,
    pub(crate) tools: Vec<Tool>,
    pub(crate) prompts: Vec<Prompt>,
    /// Whether it declared resources: the resource tools are offered before it starts.
    #[serde(default)]
    pub(crate) resources: bool,
}

impl ListingCache {
    pub(crate) fn from_env(env: &HashMap<String, String>) -> Option<Self> {
        let set = |key: &str| {
            env.get(key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let cache =
            set("XDG_CACHE_HOME").or_else(|| set("HOME").map(|home| home.join(".cache")))?;
        Some(Self {
            path: cache.join("tmrw").join("mcp-listings.json"),
        })
    }

    /// The listing of `name`, when it was made with the configuration whose fingerprint is
    /// `fingerprint`.
    pub(crate) fn get(&self, name: &str, fingerprint: &str) -> Option<Listing> {
        let mut all = self.read();
        let listing = all.remove(name)?;
        (listing.fingerprint == fingerprint).then_some(listing)
    }

    /// Keeps what `name` listed. A failure to write only costs the next session a start.
    fn put(&self, name: &str, listing: Listing) {
        let _write = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
        let mut all = self.read();
        all.insert(name.to_owned(), listing);
        let _ = self.write(&all);
    }

    fn read(&self) -> BTreeMap<String, Listing> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// The configuration of a server holds secrets (its environment): the file is the user's
    /// alone, though it keeps only their hash.
    fn write(&self, all: &BTreeMap<String, Listing>) -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let dir = self.path.parent().unwrap_or(&self.path);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let temp = self
            .path
            .with_extension(format!("json.{}", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(serde_json::to_string(all)?.as_bytes())?;
        std::fs::rename(&temp, &self.path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })
    }
}

/// Where what one server lists goes for the next sessions: the cache, under the fingerprint of
/// its configuration.
pub(crate) struct Remembered {
    cache: ListingCache,
    fingerprint: String,
}

impl Remembered {
    pub(crate) fn new(cache: ListingCache, fingerprint: String) -> Self {
        Self { cache, fingerprint }
    }

    pub(crate) fn keep(&self, name: &str, tools: &[Tool], prompts: &[Prompt], resources: bool) {
        let listing = Listing {
            fingerprint: self.fingerprint.clone(),
            tools: tools.to_vec(),
            prompts: prompts.to_vec(),
            resources,
        };
        self.cache.put(name, listing);
    }
}

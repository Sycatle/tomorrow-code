//! The trust of the folder a session opens (#71). A folder brings what runs without asking: its
//! hooks, its MCP servers, its helpers, its allow rules, its added directories, the plugins it
//! enables. At the terminal, a folder never trusted puts all of them to the person on one screen,
//! as Claude Code's "Accessing workspace:"; once trusted, tmrw notes the fingerprint of what the
//! folder runs and asks again only when it changes, with the changes alone. `-p` runs everything,
//! as `claude -p` does, and lists in its `system/init` line what ran without approval.

mod inventory;
mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use tmrw_policy::SettingsFiles;
use tmrw_tui::{TrustChange, TrustGroup, TrustItem, TrustPrompt};

pub use inventory::{Inventory, Key, Kind, PROJECT_RULES, Runnable};
pub use store::{Record, TrustStore, claude_accepted, project_trusted};

/// What of the folder's runnable content the session lets run.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Grant {
    All,
    /// Only what these keys name: what was trusted before, or nothing.
    Only(BTreeSet<Key>),
}

impl Grant {
    fn keeps(&self, key: &Key) -> bool {
        match self {
            Self::All => true,
            Self::Only(keys) => keys.contains(key),
        }
    }
}

/// The trust a session runs with: what of the folder it lets run, and what runs without the
/// person's approval (for `tomorrow.untrusted_ran` of `-p`).
#[derive(Debug, Clone)]
pub struct FolderTrust {
    grant: Grant,
    inventory: Inventory,
    untrusted: Vec<String>,
}

impl Default for FolderTrust {
    /// Everything runs, and nothing needed an approval: a folder with nothing to run.
    fn default() -> Self {
        Self {
            grant: Grant::All,
            inventory: Inventory::default(),
            untrusted: Vec::new(),
        }
    }
}

impl FolderTrust {
    fn granted(grant: Grant, inventory: Inventory) -> Self {
        Self {
            grant,
            inventory,
            untrusted: Vec::new(),
        }
    }

    /// Nothing of the folder runs: the person did not trust it.
    #[cfg(test)]
    pub fn withheld() -> Self {
        Self::granted(Grant::Only(BTreeSet::new()), Inventory::default())
    }

    /// Whether everything the folder brings runs, the hooks of its skills and agents too.
    pub fn trusts_all(&self) -> bool {
        self.grant == Grant::All
    }

    /// Takes out of the files of the project what the session does not let run; returns the
    /// files something of `kinds` was taken out of, for a warning.
    pub fn sift(&self, files: &mut SettingsFiles, kinds: &[Kind]) -> Vec<PathBuf> {
        let mut sifted = Vec::new();
        if self.trusts_all() {
            return sifted;
        }
        files.sift(|path, settings| {
            let taken = inventory::sift(settings, &|key| self.grant.keeps(key));
            if kinds.iter().any(|kind| taken.contains(kind)) {
                sifted.push(path.to_path_buf());
            }
        });
        sifted
    }

    /// Whether the `statusLine` command a file of the project sets may run.
    /// Takes out of the `hooks` of a skill's or an agent's frontmatter the handlers the grant does
    /// not keep; says whether it took any.
    pub fn sift_hooks(&self, hooks: &mut serde_json::Value) -> bool {
        if self.trusts_all() {
            return false;
        }
        let mut settings = serde_json::json!({ "hooks": hooks.take() });
        let taken = inventory::sift(&mut settings, &|key| self.grant.keeps(key));
        *hooks = settings["hooks"].take();
        !taken.is_empty()
    }

    /// Whether the session lets `key` run.
    pub fn keeps(&self, key: &Key) -> bool {
        self.grant.keeps(key)
    }

    pub fn runs_status_line(&self, command: &str) -> bool {
        self.grant.keeps(&Key::status_line(command))
    }

    /// The `.mcp.json` servers that stay off, by name.
    pub fn withheld_servers(&self) -> BTreeSet<String> {
        match &self.grant {
            Grant::All => BTreeSet::new(),
            Grant::Only(_) => self.inventory.servers_outside(&|key| self.grant.keeps(key)),
        }
    }

    /// The keys of what runs without the person's approval: `-p` in a folder never trusted, or
    /// what it added since.
    pub fn untrusted_ran(&self) -> &[String] {
        &self.untrusted
    }
}

/// The folder a session opens, and where its trust is kept.
#[derive(Debug, Clone)]
pub struct Folder {
    cwd: PathBuf,
    root: PathBuf,
    home: Option<PathBuf>,
    store: Option<TrustStore>,
    claude_json: Option<PathBuf>,
    settings: Option<PathBuf>,
}

/// What opening a folder at the terminal needs: nothing, or the person's answer.
#[derive(Debug)]
pub enum Opening {
    Trusted(FolderTrust),
    Ask(Question),
}

impl Folder {
    /// The folder `cwd` of a run whose variables are `vars`: its trust is kept in tmrw's
    /// directory of settings, and Claude Code's is read from `$CLAUDE_CONFIG_DIR/.claude.json`,
    /// else `~/.claude.json`.
    pub fn new(cwd: &Path, vars: &std::collections::HashMap<String, String>) -> Self {
        let set = |name: &str| {
            vars.get(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = set("HOME");
        let claude_json = set("CLAUDE_CONFIG_DIR")
            .or_else(|| home.clone())
            .map(|dir| dir.join(".claude.json"));
        let dirs = tmrw_config::Dirs::from_vars(vars).ok();
        let store = dirs.as_ref().map(|dirs| TrustStore::in_dir(dirs.config()));
        let settings = dirs.map(|dirs| dirs.config().join("settings.json"));
        Self {
            root: tmrw_config::project_root(cwd, home.as_deref()),
            cwd: cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf()),
            home,
            store,
            claude_json,
            settings,
        }
    }

    fn is_home(&self) -> bool {
        self.home
            .as_ref()
            .is_some_and(|home| home.canonicalize().unwrap_or_else(|_| home.clone()) == self.cwd)
    }

    fn claude_accepted(&self) -> bool {
        self.claude_json
            .as_deref()
            .is_some_and(|file| claude_accepted(file, &self.cwd))
            || self
                .settings
                .as_deref()
                .is_some_and(|file| project_trusted(file, &self.cwd))
    }

    fn record(&self) -> Option<Record> {
        self.store.as_ref()?.record(&self.cwd)
    }

    /// Whether the folder was trusted before, by tmrw or by Claude Code.
    pub fn known(&self) -> bool {
        !self.is_home() && (self.record().is_some() || self.claude_accepted())
    }

    /// At the terminal: a folder trusted with what it runs now opens; one Claude Code trusted
    /// opens too, and tmrw notes what it runs; any other asks. The home folder always asks:
    /// trusting it lasts for the session only, as in Claude Code.
    pub fn open(self) -> Opening {
        let inventory = Inventory::read(&self.root, &self.cwd);
        if self.is_home() {
            return Opening::Ask(Question::first(self, inventory));
        }
        match self.record() {
            Some(record) if record.fingerprint() == inventory.fingerprint() => {
                Opening::Trusted(FolderTrust::granted(Grant::All, inventory))
            }
            Some(record) => Opening::Ask(Question {
                folder: self,
                inventory,
                previous: Some(record.runs().clone()),
            }),
            None if self.claude_accepted() => {
                // Claude Code's trust counts; tmrw notes what the folder runs from now on.
                if let Some(store) = &self.store
                    && let Err(error) = store.trust(&self.cwd, &inventory)
                {
                    tracing::warn!(%error, "cannot note the trust of the folder");
                }
                Opening::Trusted(FolderTrust::granted(Grant::All, inventory))
            }
            None => Opening::Ask(Question::first(self, inventory)),
        }
    }

    /// `-p`: everything runs, as with `claude -p`. What the person never approved is listed.
    pub fn headless(self) -> FolderTrust {
        let inventory = Inventory::read(&self.root, &self.cwd);
        let approved = match self.record() {
            Some(record) => record.runs().clone(),
            None if self.claude_accepted() && !self.is_home() => inventory.keys(),
            None => BTreeSet::new(),
        };
        let untrusted = inventory
            .items()
            .iter()
            .map(Runnable::key)
            .filter(|key| !approved.contains(*key))
            .map(Key::to_string)
            .collect();
        FolderTrust {
            untrusted,
            ..FolderTrust::granted(Grant::All, inventory)
        }
    }
}

/// The trust screen to put to the person: the folder never trusted, or what changed in what it
/// runs since it was.
#[derive(Debug)]
pub struct Question {
    folder: Folder,
    inventory: Inventory,
    /// What the folder ran when it was trusted, when it was.
    previous: Option<BTreeSet<Key>>,
}

impl Question {
    fn first(folder: Folder, inventory: Inventory) -> Self {
        Self {
            folder,
            inventory,
            previous: None,
        }
    }

    /// What the screen shows: every runnable thing, or only those added and taken out.
    pub fn prompt(&self) -> TrustPrompt {
        let mut groups = BTreeMap::<Kind, TrustGroup>::new();
        let mut add = |key: &Key, file: &Path, change: TrustChange| {
            let group = groups.entry(key.kind()).or_insert_with(|| TrustGroup {
                title: key.kind().title().to_owned(),
                files: Vec::new(),
                items: Vec::new(),
            });
            let file = file
                .strip_prefix(&self.folder.cwd)
                .unwrap_or(file)
                .to_path_buf();
            if !group.files.contains(&file) {
                group.files.push(file);
            }
            group.items.push(TrustItem {
                text: key.line(),
                change,
            });
        };
        let current = self.inventory.keys();
        for item in self.inventory.items() {
            let change = match &self.previous {
                None => TrustChange::Kept,
                Some(previous) if previous.contains(item.key()) => continue,
                Some(_) => TrustChange::Added,
            };
            add(item.key(), item.file(), change);
        }
        // What was trusted and is gone: only its key is left.
        for key in self.previous.iter().flatten() {
            if !current.contains(key) {
                add(key, Path::new(""), TrustChange::Removed);
            }
        }
        for group in groups.values_mut() {
            group.files.retain(|file| !file.as_os_str().is_empty());
        }
        TrustPrompt {
            folder: self.folder.cwd.display().to_string(),
            files_root: self.folder.cwd.clone(),
            home: self.folder.is_home(),
            changed: self.previous.is_some(),
            groups: groups.into_values().collect(),
        }
    }

    /// The same screen for the web client: same groups, same items, same fingerprint-driven
    /// content as the TUI's, the files as paths relative to the folder.
    pub fn web_screen(&self) -> tmrw_web_types::TrustScreen {
        use tmrw_web_types::{TrustChange as Web, TrustGroup, TrustItem, TrustScreen};
        let prompt = self.prompt();
        TrustScreen {
            folder: prompt.folder,
            home: prompt.home,
            changed: prompt.changed,
            groups: prompt
                .groups
                .into_iter()
                .map(|group| TrustGroup {
                    title: group.title,
                    files: group
                        .files
                        .iter()
                        .map(|file| file.display().to_string())
                        .collect(),
                    items: group
                        .items
                        .into_iter()
                        .map(|item| TrustItem {
                            text: item.text,
                            change: match item.change {
                                tmrw_tui::TrustChange::Kept => Web::Kept,
                                tmrw_tui::TrustChange::Added => Web::Added,
                                tmrw_tui::TrustChange::Removed => Web::Removed,
                            },
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    /// The person's answer. Yes trusts what the folder runs now, noted unless it is the home
    /// folder; no lets run what was trusted before, or nothing. Returns the warning to show when
    /// the trust cannot be noted.
    pub fn answer(self, yes: bool) -> (FolderTrust, Option<String>) {
        if !yes {
            let kept = self.previous.unwrap_or_default();
            return (
                FolderTrust::granted(Grant::Only(kept), self.inventory),
                None,
            );
        }
        let warning = match (&self.folder.store, self.folder.is_home()) {
            (Some(store), false) => store.trust(&self.folder.cwd, &self.inventory).err(),
            _ => None,
        };
        (FolderTrust::granted(Grant::All, self.inventory), warning)
    }
}

#[cfg(test)]
mod tests;

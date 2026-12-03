//! Where the pages of `Artifact` are kept: the versions in the journal, which tmrw-web reads to
//! serve `/a/<id>`.

use std::path::PathBuf;

use tmrw_store::{ArtifactVersion, Journal};
use tmrw_tools::{ArtifactShelf, Page};

pub struct JournalShelf {
    journal: PathBuf,
    session: String,
}

impl JournalShelf {
    pub fn new(journal: PathBuf, session: String) -> Self {
        Self { journal, session }
    }

    fn open(&self) -> Result<Journal, String> {
        Journal::open(&self.journal).map_err(|error| error.to_string())
    }

    fn page(version: ArtifactVersion) -> Page {
        Page {
            id: version.id,
            version: version.version,
            title: version.title,
            kind: version.kind,
            body: version.body,
            at_ms: version.at_ms,
        }
    }

    /// Eight random bytes in hex: an id nobody guesses.
    fn fresh_id() -> Result<String, String> {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
        Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }
}

impl ArtifactShelf for JournalShelf {
    fn publish(
        &self,
        id: Option<&str>,
        title: &str,
        kind: &str,
        body: &str,
    ) -> Result<(String, u64), String> {
        let id = match id {
            Some(id) => id.to_owned(),
            None => Self::fresh_id()?,
        };
        let version = self
            .open()?
            .publish_artifact(&id, &self.session, title, kind, body)
            .map_err(|error| error.to_string())?;
        Ok((id, version))
    }

    fn page(&self, id: &str, version: Option<u64>) -> Result<Option<Page>, String> {
        let found = self.open()?.artifact(id, version);
        found
            .map(|found| found.map(Self::page))
            .map_err(|error| error.to_string())
    }

    fn pages(&self) -> Result<Vec<Page>, String> {
        let found = self.open()?.artifacts();
        found
            .map(|found| found.into_iter().map(Self::page).collect())
            .map_err(|error| error.to_string())
    }

    fn versions(&self, id: &str) -> Result<Vec<Page>, String> {
        let found = self.open()?.artifact_versions(id);
        found
            .map(|found| found.into_iter().map(Self::page).collect())
            .map_err(|error| error.to_string())
    }

    fn delete(&self, id: &str) -> Result<bool, String> {
        self.open()?
            .delete_artifact(id)
            .map_err(|error| error.to_string())
    }
}

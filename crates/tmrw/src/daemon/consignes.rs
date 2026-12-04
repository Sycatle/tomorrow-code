//! What a person decided for a ticket in the inbox, kept until its next session: after an
//! escalation, the model it runs on and the instruction it reads (`consignes.json` beside the
//! journal).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Consigne {
    pub(super) model: Option<String>,
    pub(super) text: String,
}

pub(super) struct Consignes(PathBuf);

impl Consignes {
    pub(super) fn new(data: &Path) -> Self {
        Self(data.join("consignes.json"))
    }

    fn load(&self) -> BTreeMap<String, Consigne> {
        std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self, all: &BTreeMap<String, Consigne>) -> Result<(), String> {
        let text = serde_json::to_string_pretty(all).map_err(|error| error.to_string())?;
        std::fs::write(&self.0, text).map_err(|error| format!("{}: {error}", self.0.display()))
    }

    /// Puts `consigne` on `ticket`, in place of the one it had.
    pub(super) fn put(&self, ticket: &str, consigne: Consigne) -> Result<(), String> {
        let mut all = self.load();
        all.insert(ticket.to_owned(), consigne);
        self.save(&all)
    }

    /// The consigne of the session that starts for `ticket`, taken off it. The ticket of an
    /// escalation may be the bare reference of the node's ticket (`#12` of `backlog:…#12`).
    pub(super) fn take(&self, ticket: &str) -> Option<Consigne> {
        let mut all = self.load();
        let key = all
            .keys()
            .find(|key| *key == ticket || ticket.ends_with(key.as_str()))
            .cloned()?;
        let consigne = all.remove(&key);
        self.save(&all).ok()?;
        consigne
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_consigne_waits_on_its_ticket_and_is_read_once() {
        let dir = tempfile::tempdir().unwrap();
        let consignes = Consignes::new(dir.path());
        let consigne = Consigne {
            model: Some("opus".to_owned()),
            text: "Lis d'abord le test qui échoue.".to_owned(),
        };
        consignes.put("#12", consigne.clone()).unwrap();
        assert_eq!(consignes.take("backlog:/p/b.md#13"), None);
        assert_eq!(consignes.take("backlog:/p/b.md#12"), Some(consigne));
        assert_eq!(consignes.take("backlog:/p/b.md#12"), None);
    }
}

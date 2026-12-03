//! What the settings files say of the plugins: `enabledPlugins`, in the order the ids first
//! appear, and the marketplaces `extraKnownMarketplaces` declares from a folder or a file.

use std::collections::HashSet;
use std::fmt;

use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::Value;

/// The plugin choices of the settings files the session reads; a later file changes the value of
/// an id, not its place.
#[derive(Debug, Default)]
pub struct PluginChoices {
    /// Each id, whether it is on, and the rank of the last file that set it (the later, the
    /// more specific).
    enabled: Vec<(String, bool, usize)>,
    /// The files added so far.
    files: usize,
    /// The marketplaces declared with a `directory` or `file` source: known without being added.
    local_markets: HashSet<String>,
}

impl PluginChoices {
    /// Adds the choices of the settings file `json`, a more specific one than those added before.
    pub fn add(&mut self, json: &str) {
        self.files += 1;
        let Ok(Settings { enabled, markets }) = serde_json::from_str::<Settings>(json) else {
            return;
        };
        for (id, on) in enabled.map(|ordered| ordered.0).unwrap_or_default() {
            let Some(on) = on.as_bool() else { continue };
            match self.enabled.iter_mut().find(|(known, ..)| *known == id) {
                Some(entry) => (entry.1, entry.2) = (on, self.files),
                None => self.enabled.push((id, on, self.files)),
            }
        }
        for (name, market) in markets.unwrap_or_default() {
            if matches!(
                market["source"]["source"].as_str(),
                Some("directory" | "file")
            ) {
                self.local_markets.insert(name);
            }
        }
    }

    /// The ids turned on, in order; of two plugins of one name from two marketplaces, the first.
    pub(super) fn ids(&self) -> Vec<&str> {
        let mut names = HashSet::new();
        self.enabled
            .iter()
            .filter(|(_, on, _)| *on)
            .map(|(id, ..)| id.as_str())
            .filter(|id| names.insert(id.split('@').next().unwrap_or(id)))
            .collect()
    }

    /// How specific the settings file that enables `id` is: the higher, the closer to the
    /// project.
    pub(super) fn closeness(&self, id: &str) -> usize {
        self.enabled
            .iter()
            .find(|(known, ..)| known == id)
            .map_or(0, |(.., file)| *file)
    }

    /// Whether `extraKnownMarketplaces` declares `market` from a folder or a file.
    pub(super) fn declares_market(&self, market: &str) -> bool {
        self.local_markets.contains(market)
    }
}

/// The part of a settings file that names the plugins, read in its order.
#[derive(Deserialize)]
struct Settings {
    #[serde(rename = "enabledPlugins", default)]
    enabled: Option<Ordered>,
    #[serde(rename = "extraKnownMarketplaces", default)]
    markets: Option<serde_json::Map<String, Value>>,
}

/// A JSON object as its entries, in the order of the text.
struct Ordered(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = Ordered;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, Value>()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }
        deserializer.deserialize_map(Entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugins_come_in_the_order_they_are_enabled_and_one_name_once() {
        let mut list = PluginChoices::default();
        list.add(r#"{"enabledPlugins": {"zeta@a": true, "alpha@a": true, "off@a": false}}"#);
        list.add(r#"{"enabledPlugins": {"zeta@b": true, "alpha@a": false, "mid@a": true}}"#);
        assert_eq!(list.ids(), ["zeta@a", "mid@a"]);
    }

    #[test]
    fn a_marketplace_from_a_folder_or_a_file_is_declared() {
        let mut list = PluginChoices::default();
        list.add(
            r#"{"extraKnownMarketplaces": {
                "here": {"source": {"source": "directory", "path": "/m"}},
                "one": {"source": {"source": "file", "path": "/m.json"}},
                "far": {"source": {"source": "github", "repo": "a/b"}}
            }}"#,
        );
        assert!(list.declares_market("here") && list.declares_market("one"));
        assert!(!list.declares_market("far"));
    }
}

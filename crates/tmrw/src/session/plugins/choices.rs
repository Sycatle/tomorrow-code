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
    enabled: Vec<(String, bool)>,
    /// The marketplaces declared with a `directory` or `file` source: known without being added.
    local_markets: HashSet<String>,
    /// `pluginConfigs[id].options`, a later file overriding an option by key.
    options: Vec<(String, Vec<(String, String)>)>,
}

impl PluginChoices {
    /// Adds the choices of the settings file `json`, a more specific one than those added before.
    pub fn add(&mut self, json: &str) {
        let Ok(Settings {
            enabled,
            markets,
            configs,
        }) = serde_json::from_str::<Settings>(json)
        else {
            return;
        };
        for (id, on) in enabled.map(|ordered| ordered.0).unwrap_or_default() {
            let Some(on) = on.as_bool() else { continue };
            match self.enabled.iter_mut().find(|(known, _)| *known == id) {
                Some(entry) => entry.1 = on,
                None => self.enabled.push((id, on)),
            }
        }
        for (id, config) in configs.unwrap_or_default() {
            let Some(options) = config["options"].as_object() else {
                continue;
            };
            let at = match self.options.iter().position(|(known, _)| *known == id) {
                Some(at) => at,
                None => {
                    self.options.push((id, Vec::new()));
                    self.options.len() - 1
                }
            };
            for (key, value) in options {
                let text = match value {
                    Value::String(text) => text.clone(),
                    Value::Number(_) | Value::Bool(_) => value.to_string(),
                    _ => continue,
                };
                let entries = &mut self.options[at].1;
                match entries.iter_mut().find(|(known, _)| known == key) {
                    Some(entry) => entry.1 = text,
                    None => entries.push((key.clone(), text)),
                }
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
            .filter(|(_, on)| *on)
            .map(|(id, _)| id.as_str())
            .filter(|id| names.insert(id.split('@').next().unwrap_or(id)))
            .collect()
    }

    /// The options the settings give plugin `id`.
    pub(super) fn options(&self, id: &str) -> Vec<(String, String)> {
        self.options
            .iter()
            .find(|(known, _)| known == id)
            .map(|(_, options)| options.clone())
            .unwrap_or_default()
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
    #[serde(rename = "pluginConfigs", default)]
    configs: Option<serde_json::Map<String, Value>>,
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

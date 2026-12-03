//! The commands a plugin brings under `tomorrow.proofs` and `tomorrow.boundary.commands`
//! (spec 3): the proofs that make a change "delivered", and the checks that send a decision
//! to a person. `{base}` stands for the base commit of the change.

use serde_json::Value;

/// The proof and boundary commands of a plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mechanics {
    proofs: Vec<String>,
    boundary: Vec<String>,
    sizes: Vec<String>,
}

impl Mechanics {
    /// Reads `tomorrow.proofs` and `tomorrow.boundary.commands` of a manifest. A `version` the
    /// engine does not know, or a field of the wrong shape, is ignored with a warning.
    pub fn from_manifest(plugin: &str, manifest: &Value, warnings: &mut Vec<String>) -> Self {
        let Some(block) = manifest.get("tomorrow").and_then(Value::as_object) else {
            return Self::default();
        };
        if block.get("version").and_then(Value::as_i64) != Some(1) {
            return Self::default();
        }
        let mut commands = |what: &str, value: Option<&Value>| -> Vec<String> {
            let Some(value) = value else {
                return Vec::new();
            };
            let list: Option<Vec<String>> = value.as_array().and_then(|items| {
                items
                    .iter()
                    .map(|item| item.as_str().map(str::to_owned))
                    .collect()
            });
            list.unwrap_or_else(|| {
                warnings.push(format!(
                    "plugin {plugin}: tomorrow.{what} is not an array of commands, ignored"
                ));
                Vec::new()
            })
        };
        let proofs = commands("proofs", block.get("proofs"));
        let boundary = commands(
            "boundary.commands",
            block
                .get("boundary")
                .and_then(|boundary| boundary.get("commands")),
        );
        let sizes = block
            .get("boundary")
            .and_then(|boundary| boundary.get("sizes"))
            .and_then(Value::as_array)
            .map(|sizes| {
                sizes
                    .iter()
                    .filter_map(|size| size.as_str().map(str::to_uppercase))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            proofs,
            boundary,
            sizes,
        }
    }

    /// The first plugin's mechanics that bring any.
    pub fn first(found: impl IntoIterator<Item = Self>) -> Self {
        found
            .into_iter()
            .find(|mechanics| !mechanics.is_empty())
            .unwrap_or_default()
    }

    fn is_empty(&self) -> bool {
        self.proofs.is_empty() && self.boundary.is_empty() && self.sizes.is_empty()
    }

    /// The proof commands, `{base}` replaced by the quoted `base`; empty when the plugin brings
    /// none (the built-in proofs apply then).
    pub fn proofs(&self, base: &str) -> Vec<String> {
        self.proofs.iter().map(|c| Self::fill(c, base)).collect()
    }

    /// The boundary commands, `{base}` replaced by the quoted `base`.
    pub fn boundary(&self, base: &str) -> Vec<String> {
        self.boundary.iter().map(|c| Self::fill(c, base)).collect()
    }

    /// Whether the humans decide the tickets of `size` (`S`, `M` or `L`): `tomorrow.boundary.sizes`.
    pub fn decides(&self, size: &str) -> bool {
        self.sizes.iter().any(|decided| decided == size)
    }

    fn fill(command: &str, base: &str) -> String {
        command.replace("{base}", &format!("'{}'", base.replace('\'', "'\\''")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_proofs_and_boundary_and_fills_the_base() {
        let manifest = json!({ "tomorrow": { "version": 1, "proofs": ["check"],
            "boundary": { "commands": ["protected {base}"] } } });
        let mechanics = Mechanics::from_manifest("p", &manifest, &mut Vec::new());
        assert_eq!(mechanics.proofs("abc"), ["check"]);
        assert_eq!(mechanics.boundary("a'b"), ["protected 'a'\\''b'"]);
    }
}

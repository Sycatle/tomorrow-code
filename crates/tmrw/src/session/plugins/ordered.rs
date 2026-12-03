//! A JSON file read and written back with its keys in the order of its text: the settings and
//! the records of Claude Code that `tmrw plugin` changes keep the order their owner gave them.

use std::fmt;
use std::path::Path;

use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A JSON value whose objects keep the order of their keys.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Node {
    Scalar(Value),
    Array(Vec<Node>),
    Object(Vec<(String, Node)>),
}

impl Node {
    pub(super) fn object() -> Self {
        Self::Object(Vec::new())
    }

    /// This source object with its `sparsePaths`, when there are any.
    pub(super) fn with_sparse(mut self, paths: &[String]) -> Self {
        if let (Self::Object(fields), false) = (&mut self, paths.is_empty()) {
            let items = paths.iter().map(|path| Self::Scalar(path.as_str().into()));
            fields.push(("sparsePaths".into(), Self::Array(items.collect())));
        }
        self
    }

    /// The value of `key`, for an object.
    pub(super) fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Self::Object(entries) => entries.iter().find(|(name, _)| name == key).map(|e| &e.1),
            _ => None,
        }
    }

    /// The value of `key`, made an empty object when it is missing; `None` when this is not an
    /// object.
    pub(super) fn entry(&mut self, key: &str) -> Option<&mut Node> {
        let Self::Object(entries) = self else {
            return None;
        };
        let at = match entries.iter().position(|(name, _)| name == key) {
            Some(at) => at,
            None => {
                entries.push((key.to_owned(), Self::object()));
                entries.len() - 1
            }
        };
        Some(&mut entries[at].1)
    }

    /// Sets `key` to `value`, in its place when it is there, else at the end.
    pub(super) fn set(&mut self, key: &str, value: Node) {
        if let Some(slot) = self.entry(key) {
            *slot = value;
        }
    }

    /// Takes `key` out; whether it was there.
    pub(super) fn remove(&mut self, key: &str) -> bool {
        let Self::Object(entries) = self else {
            return false;
        };
        let before = entries.len();
        entries.retain(|(name, _)| name != key);
        entries.len() != before
    }

    pub(super) fn keys(&self) -> Vec<&str> {
        match self {
            Self::Object(entries) => entries.iter().map(|(name, _)| name.as_str()).collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn as_str(&self) -> Option<&str> {
        match self {
            Self::Scalar(Value::String(text)) => Some(text),
            _ => None,
        }
    }

    /// The items of an array.
    pub(super) fn items_mut(&mut self) -> Option<&mut Vec<Node>> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub(super) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Scalar(Value::Bool(on)) => Some(*on),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NodeVisitor;
        impl<'de> Visitor<'de> for NodeVisitor {
            type Value = Node;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Node, E> {
                Ok(Node::Scalar(v.into()))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Node, E> {
                Ok(Node::Scalar(v.into()))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Node, E> {
                Ok(Node::Scalar(v.into()))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Node, E> {
                Ok(Node::Scalar(v.into()))
            }

            fn visit_str<E>(self, v: &str) -> Result<Node, E> {
                Ok(Node::Scalar(v.into()))
            }

            fn visit_string<E>(self, v: String) -> Result<Node, E> {
                Ok(Node::Scalar(v.into()))
            }

            fn visit_unit<E>(self) -> Result<Node, E> {
                Ok(Node::Scalar(Value::Null))
            }

            fn visit_none<E>(self) -> Result<Node, E> {
                Ok(Node::Scalar(Value::Null))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Node::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, Node>()? {
                    entries.push(entry);
                }
                Ok(Node::Object(entries))
            }
        }
        deserializer.deserialize_any(NodeVisitor)
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Scalar(value) => value.serialize(serializer),
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

/// The JSON of the file at `path`, an empty object when there is none.
pub(super) fn read(path: &Path) -> Result<Node, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Node::object()),
        Ok(text) => serde_json::from_str(&text)
            .map_err(|error| format!("{} is not valid JSON: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Node::object()),
        Err(error) => Err(format!("{} cannot be read: {error}", path.display())),
    }
}

/// How Claude Code ends a JSON file it writes.
#[derive(Clone, Copy)]
pub(super) enum Ending {
    /// A settings file ends with a newline.
    Newline,
    /// A record of `~/.claude/plugins` ends with its closing brace.
    Brace,
}

/// Writes `node` to `path`, indented by two spaces as Claude Code writes, through a file renamed
/// in place: the file a symbolic link points to, keeping its permissions.
pub(super) fn write(path: &Path, node: &Node, ending: Ending) -> Result<(), String> {
    let fail = |error: &dyn fmt::Display| format!("{} cannot be written: {error}", path.display());
    let mut text = serde_json::to_string_pretty(node).map_err(|error| fail(&error))?;
    if let Ending::Newline = ending {
        text.push('\n');
    }
    let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|error| fail(&error))?;
    }
    let temp = target.with_extension(format!("tmp-{}", std::process::id()));
    let written = std::fs::write(&temp, text).and_then(|()| match std::fs::metadata(&target) {
        Ok(meta) => std::fs::set_permissions(&temp, meta.permissions()),
        Err(_) => Ok(()),
    });
    written
        .and_then(|()| std::fs::rename(&temp, &target))
        .map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            fail(&error)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_written_back_in_the_order_of_its_keys() {
        let text = "{\n  \"zeta\": {\n    \"b\": 1,\n    \"a\": [\n      true,\n      null\n    ]\n  },\n  \"alpha\": \"x\"\n}\n";
        let mut node = serde_json::from_str::<Node>(text).unwrap();
        assert_eq!(serde_json::to_string_pretty(&node).unwrap() + "\n", text);
        node.entry("enabledPlugins")
            .unwrap()
            .set("p@m", Node::Scalar(true.into()));
        assert!(node.remove("alpha"));
        assert_eq!(node.keys(), ["zeta", "enabledPlugins"]);
        assert_eq!(
            node.get("enabledPlugins")
                .unwrap()
                .get("p@m")
                .unwrap()
                .as_bool(),
            Some(true)
        );
    }
}

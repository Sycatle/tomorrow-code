use std::sync::Arc;

/// A map from text to `V` that is never changed: `with` gives another map that shares what it
/// does not change, so each version of a growing table costs a few nodes and not a copy, and a
/// version stays valid for as long as somebody holds it. A hash trie of 32 branches.
pub(crate) struct Persistent<V>(Option<Arc<Node<V>>>);

struct Node<V> {
    /// The branches that exist, one bit each.
    present: u32,
    /// The existing branches, in the order of their bits.
    slots: Box<[Slot<V>]>,
}

enum Slot<V> {
    One(Arc<Entry<V>>),
    Deeper(Arc<Node<V>>),
    /// Entries whose 64-bit hashes are equal, which no level tells apart.
    Colliding(Arc<[Arc<Entry<V>>]>),
}

struct Entry<V> {
    hash: u64,
    key: Box<str>,
    value: V,
}

const BITS: u32 = 5;
const LEVELS: u32 = 64 / BITS;

fn hash(key: &str) -> u64 {
    // FNV-1a: fixed, so the same text is found in every version.
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn branch(hash: u64, level: u32) -> u32 {
    u32::try_from((hash >> (level * BITS)) & 0x1f).expect("five bits")
}

impl<V> Default for Persistent<V> {
    fn default() -> Self {
        Self(None)
    }
}

impl<V> Clone for Persistent<V> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<V> Persistent<V> {
    pub(crate) fn get(&self, key: &str) -> Option<&V> {
        let hash = hash(key);
        let mut node = self.0.as_deref()?;
        for level in 0..=LEVELS {
            let bit = 1 << branch(hash, level);
            if node.present & bit == 0 {
                return None;
            }
            let at = (node.present & (bit - 1)).count_ones() as usize;
            match &node.slots[at] {
                Slot::One(entry) => return (&*entry.key == key).then_some(&entry.value),
                Slot::Deeper(deeper) => node = deeper,
                Slot::Colliding(entries) => {
                    return entries
                        .iter()
                        .find(|entry| &*entry.key == key)
                        .map(|entry| &entry.value);
                }
            }
        }
        None
    }

    /// This map with `key` at `value`, replacing the one it had.
    #[must_use]
    pub(crate) fn with(&self, key: &str, value: V) -> Self {
        let entry = Arc::new(Entry {
            hash: hash(key),
            key: key.into(),
            value,
        });
        Self(Some(Arc::new(insert(self.0.as_deref(), entry, 0))))
    }
}

fn insert<V>(node: Option<&Node<V>>, entry: Arc<Entry<V>>, level: u32) -> Node<V> {
    let bit = 1 << branch(entry.hash, level);
    let Some(node) = node else {
        return Node {
            present: bit,
            slots: Box::new([Slot::One(entry)]),
        };
    };
    let at = (node.present & (bit - 1)).count_ones() as usize;
    let mut slots: Vec<Slot<V>> = node.slots.iter().map(Slot::share).collect();
    if node.present & bit == 0 {
        slots.insert(at, Slot::One(entry));
    } else {
        slots[at] = match &node.slots[at] {
            Slot::One(old) if old.hash == entry.hash => {
                if old.key == entry.key {
                    Slot::One(entry)
                } else {
                    Slot::Colliding(Arc::new([old.clone(), entry]))
                }
            }
            Slot::One(old) => {
                let pair = insert(None, old.clone(), level + 1);
                Slot::Deeper(Arc::new(insert(Some(&pair), entry, level + 1)))
            }
            Slot::Deeper(deeper) => Slot::Deeper(Arc::new(insert(Some(deeper), entry, level + 1))),
            Slot::Colliding(entries) => {
                let mut entries: Vec<_> = entries
                    .iter()
                    .filter(|old| old.key != entry.key)
                    .cloned()
                    .collect();
                entries.push(entry);
                Slot::Colliding(entries.into())
            }
        };
    }
    Node {
        present: node.present | bit,
        slots: slots.into_boxed_slice(),
    }
}

impl<V> Slot<V> {
    fn share(&self) -> Self {
        match self {
            Self::One(entry) => Self::One(entry.clone()),
            Self::Deeper(node) => Self::Deeper(node.clone()),
            Self::Colliding(entries) => Self::Colliding(entries.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_keeps_what_it_held() {
        let empty = Persistent::default();
        let one = empty.with("a", 1);
        let two = one.with("b", 2);
        let again = two.with("a", 3);

        assert_eq!(empty.get("a"), None);
        assert_eq!((one.get("a"), one.get("b")), (Some(&1), None));
        assert_eq!((two.get("a"), two.get("b")), (Some(&1), Some(&2)));
        assert_eq!((again.get("a"), again.get("b")), (Some(&3), Some(&2)));
    }

    #[test]
    fn many_keys_are_found_in_every_version() {
        let mut versions = vec![Persistent::default()];
        for n in 0..2_000 {
            let next = versions[n].with(&format!("toolu_{n}"), n);
            versions.push(next);
        }
        for (count, version) in versions.iter().enumerate().step_by(97) {
            for n in 0..2_000 {
                let found = version.get(&format!("toolu_{n}"));
                assert_eq!(found, (n < count).then_some(&n), "{n} in version {count}");
            }
        }
    }

    #[test]
    fn keys_with_the_same_hash_are_kept_apart() {
        let key = |text: &str| Entry {
            hash: 7,
            key: text.into(),
            value: text.len(),
        };
        let colliding = Slot::Colliding(Arc::new([Arc::new(key("ab")), Arc::new(key("c"))]));
        let node = Node {
            present: 1 << branch(7, 0),
            slots: Box::new([colliding]),
        };
        let replaced = insert(Some(&node), Arc::new(key("ab")), 0);
        let Slot::Colliding(entries) = &replaced.slots[0] else {
            panic!("still colliding");
        };
        assert_eq!(entries.len(), 2);
    }
}

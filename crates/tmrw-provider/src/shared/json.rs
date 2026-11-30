use serde_json::Value;

/// `value` with the keys of every object sorted, so that the same value always serializes to the
/// same bytes. Array order is kept.
pub(crate) fn canonical(mut value: Value) -> Value {
    sort_keys(&mut value);
    value
}

/// In place: a map that is sorted already (always, unless `serde_json` keeps insertion order) is
/// not rebuilt.
fn sort_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            // Only reached with `serde_json/preserve_order`, which is off in the normal graph.
            if !map.keys().is_sorted() {
                let mut entries: Vec<_> = std::mem::take(map).into_iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                *map = entries.into_iter().collect();
            }
            map.values_mut().for_each(sort_keys);
        }
        Value::Array(items) => items.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

/// `items` serialized with sorted keys, comma-separated.
pub(crate) fn joined(items: Vec<Value>) -> String {
    items
        .into_iter()
        .map(|item| canonical(item).to_string())
        .collect::<Vec<_>>()
        .join(",")
}

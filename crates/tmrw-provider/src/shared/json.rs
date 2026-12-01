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

/// The byte ranges of the elements of `array`, a JSON array of objects, as they are written in it:
/// found by walking the text, without parsing a value.
pub(crate) fn element_ranges(array: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = array.as_bytes();
    let mut ranges = Vec::new();
    let (mut depth, mut start) = (0_usize, None);
    let (mut in_string, mut escaped) = (false, false);
    for (at, &byte) in bytes.iter().enumerate() {
        if in_string {
            match (escaped, byte) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth == 2 && byte == b'{' {
                    start = Some(at);
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 1
                    && byte == b'}'
                    && let Some(from) = start.take()
                {
                    ranges.push(from..at + 1);
                }
            }
            _ => {}
        }
    }
    ranges
}

/// `items` serialized with sorted keys, comma-separated.
pub(crate) fn joined(items: Vec<Value>) -> String {
    items
        .into_iter()
        .map(|item| canonical(item).to_string())
        .collect::<Vec<_>>()
        .join(",")
}

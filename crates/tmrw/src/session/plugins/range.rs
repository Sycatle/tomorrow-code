//! Version ranges of plugin manifests (`^1.2`, `~1.2.3`, `>=2.1 <3`, `1.x`, `*`) and the version
//! of Claude Code a plugin's `engines["claude-code"]` is read against.

use serde_json::Value;

/// The Claude Code version tmrw stands for.
pub(super) const CLAUDE_CODE: &str = "2.1.330";

type Version = [u64; 3];

/// A version as three numbers; a missing part is zero, a pre-release or build suffix is ignored.
fn version(text: &str) -> Option<Version> {
    let core = text.trim().trim_start_matches(['v', '=']);
    let core = core.split(['-', '+']).next()?;
    let mut parts = [0; 3];
    for (slot, part) in parts.iter_mut().zip(core.split('.')) {
        *slot = part.parse().ok()?;
    }
    Some(parts)
}

/// Whether `found` lies in `range`, the comparator sets of npm joined by `||`. A range or a
/// version that cannot be read matches nothing.
pub(super) fn satisfies(found: &str, range: &str) -> bool {
    let Some(found) = version(found) else {
        return false;
    };
    range
        .split("||")
        .any(|set| set_matches(found, set).unwrap_or(false))
}

fn set_matches(found: Version, set: &str) -> Option<bool> {
    let set = set.replace(">= ", ">=").replace("<= ", "<=");
    let set = set
        .replace("> ", ">")
        .replace("< ", "<")
        .replace("^ ", "^")
        .replace("~ ", "~");
    for comparator in set.split_whitespace() {
        if !comparator_matches(found, comparator)? {
            return Some(false);
        }
    }
    Some(true)
}

fn comparator_matches(found: Version, text: &str) -> Option<bool> {
    if matches!(text, "*" | "x" | "X" | "") {
        return Some(true);
    }
    let (op, rest) = ["^", "~", ">=", "<=", ">", "<", "="]
        .into_iter()
        .find_map(|op| text.strip_prefix(op).map(|rest| (op, rest)))
        .unwrap_or(("", text));
    let given = rest.split('.').count();
    let wild = rest.split('.').any(|part| matches!(part, "x" | "X" | "*"));
    let bound = version(&rest.replace(['x', 'X', '*'], "0"))?;
    let given = if wild {
        rest.split('.')
            .take_while(|part| !matches!(*part, "x" | "X" | "*"))
            .count()
    } else {
        given
    };
    let above = |upper: Version| found >= bound && found < upper;
    Some(match op {
        ">=" => found >= bound,
        "<=" => match given {
            1 => found[0] <= bound[0],
            2 => found[..2] <= bound[..2],
            _ => found <= bound,
        },
        ">" => match given {
            1 => found[0] > bound[0],
            2 => found[..2] > bound[..2],
            _ => found > bound,
        },
        "<" => found < bound,
        "^" => above(match bound {
            [0, 0, patch] if given >= 3 => [0, 0, patch + 1],
            [0, minor, _] if given >= 2 => [0, minor + 1, 0],
            [major, ..] => [major + 1, 0, 0],
        }),
        "~" => above(match given {
            1 => [bound[0] + 1, 0, 0],
            _ => [bound[0], bound[1] + 1, 0],
        }),
        _ => match given {
            0 | 1 => found[0] == bound[0],
            2 => found[..2] == bound[..2],
            _ => found == bound,
        },
    })
}

/// `entries` ordered by their catalog `version`, the newest first; those without one keep their
/// place after the others.
pub(super) fn newest_first(mut entries: Vec<&Value>) -> Vec<&Value> {
    entries.sort_by_key(|entry| {
        std::cmp::Reverse(entry["version"].as_str().and_then(version))
    });
    entries
}

/// Why a manifest's `engines["claude-code"]` rules out this Claude Code, if it does.
pub(super) fn engine_failure(manifest: &Value) -> Option<String> {
    let range = manifest["engines"]["claude-code"].as_str()?;
    (!satisfies(CLAUDE_CODE, range))
        .then(|| format!("requires Claude Code {range}, this is {CLAUDE_CODE}"))
}

/// The plugins `manifest[key]` lists (`dependencies`, `optionalDependencies`) as `(name, range)`;
/// an entry is a name, `name@marketplace`, or `{ "name", "version" }`.
pub(super) fn dependencies(manifest: &Value, key: &str) -> Vec<(String, Option<String>)> {
    manifest[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| match entry {
            Value::String(name) => Some((name.clone(), None)),
            Value::Object(_) => Some((
                entry["name"].as_str()?.to_owned(),
                entry["version"].as_str().map(str::to_owned),
            )),
            _ => None,
        })
        .collect()
}

//! The nine operations of `LSP`: the request each one sends, and its answer written as Claude
//! Code 2.1.330 writes it for the model.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use super::uri;

const NO_DEFINITION: &str = "No definition found. This may occur if the cursor is not on a symbol, or if the definition is in an external library not indexed by the LSP server.";
const NO_REFERENCES: &str = "No references found. This may occur if the symbol has no usages, or if the LSP server has not fully indexed the workspace.";
const NO_HOVER: &str = "No hover information available. This may occur if the cursor is not on a symbol, or if the LSP server has not fully indexed the file.";
const NO_DOCUMENT_SYMBOLS: &str = "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file.";
const NO_WORKSPACE_SYMBOLS: &str = "No symbols found in workspace. This may occur if the workspace is empty, or if the LSP server has not finished indexing the project.";
pub(super) const NO_CALL_ITEM: &str = "No call hierarchy item found at this position";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Operation {
    GoToDefinition,
    FindReferences,
    Hover,
    DocumentSymbol,
    WorkspaceSymbol,
    GoToImplementation,
    PrepareCallHierarchy,
    IncomingCalls,
    OutgoingCalls,
}

impl Operation {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::GoToDefinition => "goToDefinition",
            Self::FindReferences => "findReferences",
            Self::Hover => "hover",
            Self::DocumentSymbol => "documentSymbol",
            Self::WorkspaceSymbol => "workspaceSymbol",
            Self::GoToImplementation => "goToImplementation",
            Self::PrepareCallHierarchy => "prepareCallHierarchy",
            Self::IncomingCalls => "incomingCalls",
            Self::OutgoingCalls => "outgoingCalls",
        }
    }

    /// The method and parameters of the first request; `line` and `character` are 0-based.
    /// The call operations start with `textDocument/prepareCallHierarchy`.
    pub(super) fn request(
        self,
        uri: &str,
        line: u64,
        character: u64,
        query: Option<&str>,
    ) -> (&'static str, Value) {
        let at = || {
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": line, "character": character },
            })
        };
        match self {
            Self::GoToDefinition => ("textDocument/definition", at()),
            Self::FindReferences => {
                let mut params = at();
                params["context"] = json!({ "includeDeclaration": true });
                ("textDocument/references", params)
            }
            Self::Hover => ("textDocument/hover", at()),
            Self::DocumentSymbol => (
                "textDocument/documentSymbol",
                json!({ "textDocument": { "uri": uri } }),
            ),
            Self::WorkspaceSymbol => (
                "workspace/symbol",
                json!({ "query": query.unwrap_or_default() }),
            ),
            Self::GoToImplementation => ("textDocument/implementation", at()),
            Self::PrepareCallHierarchy | Self::IncomingCalls | Self::OutgoingCalls => {
                ("textDocument/prepareCallHierarchy", at())
            }
        }
    }

    /// The second request of the call operations, on the first item `prepareCallHierarchy`
    /// gave.
    pub(super) fn calls_method(self) -> Option<&'static str> {
        match self {
            Self::IncomingCalls => Some("callHierarchy/incomingCalls"),
            Self::OutgoingCalls => Some("callHierarchy/outgoingCalls"),
            _ => None,
        }
    }

    /// Whether the files of its locations that git ignores are taken out of the answer.
    pub(super) fn drops_ignored(self) -> bool {
        matches!(
            self,
            Self::GoToDefinition
                | Self::FindReferences
                | Self::GoToImplementation
                | Self::WorkspaceSymbol
        )
    }

    /// The answer `result`, paths shown from `cwd`.
    pub(super) fn format(self, result: &Value, cwd: &Path) -> String {
        match self {
            Self::GoToDefinition | Self::GoToImplementation => definitions(result, cwd),
            Self::FindReferences => references(result, cwd),
            Self::Hover => hover(result),
            Self::DocumentSymbol => document_symbols(result, cwd),
            Self::WorkspaceSymbol => workspace_symbols(result, cwd),
            Self::PrepareCallHierarchy => call_items(result, cwd),
            Self::IncomingCalls => calls(result, cwd, &INCOMING),
            Self::OutgoingCalls => calls(result, cwd, &OUTGOING),
        }
    }
}

/// The URI of a location, or of the location of a symbol.
pub(super) fn location_uri(item: &Value) -> Option<&str> {
    item.get("targetUri")
        .or_else(|| item.get("uri"))
        .or_else(|| item.pointer("/location/uri"))
        .and_then(Value::as_str)
}

/// A `Location`, or the target of a `LocationLink`: its URI and its range.
fn location(item: &Value) -> Option<(&str, &Value)> {
    if let Some(uri) = item["targetUri"].as_str() {
        let range = match &item["targetSelectionRange"] {
            Value::Null => &item["targetRange"],
            range => range,
        };
        return Some((uri, range));
    }
    Some((item["uri"].as_str()?, &item["range"]))
}

/// The 1-based line and character of the start of `range`.
fn start(range: &Value) -> (u64, u64) {
    let at = &range["start"];
    (
        at["line"].as_u64().unwrap_or(0) + 1,
        at["character"].as_u64().unwrap_or(0) + 1,
    )
}

fn at(uri: &str, range: &Value, cwd: &Path) -> String {
    let (line, character) = start(range);
    format!("{}:{line}:{character}", uri::display(uri, cwd))
}

fn items(result: &Value) -> &[Value] {
    result.as_array().map_or(&[], Vec::as_slice)
}

/// Items grouped by the file `uri_of` gives, in the order the files first come.
fn by_file<'a>(
    items: impl Iterator<Item = &'a Value>,
    cwd: &Path,
    uri_of: impl Fn(&'a Value) -> Option<&'a str>,
) -> Vec<(String, Vec<&'a Value>)> {
    let mut groups: Vec<(String, Vec<&Value>)> = Vec::new();
    for item in items {
        let file = uri_of(item).map_or_else(
            || "<unknown location>".to_owned(),
            |uri| uri::display(uri, cwd),
        );
        match groups.iter_mut().find(|(known, _)| *known == file) {
            Some((_, group)) => group.push(item),
            None => groups.push((file, vec![item])),
        }
    }
    groups
}

fn plural(count: usize, word: &str) -> String {
    match count {
        1 => word.to_owned(),
        _ => format!("{word}s"),
    }
}

fn definitions(result: &Value, cwd: &Path) -> String {
    if !result.is_array() {
        return match location(result) {
            Some((uri, range)) => format!("Defined in {}", at(uri, range, cwd)),
            None => NO_DEFINITION.to_owned(),
        };
    }
    let found = items(result)
        .iter()
        .filter_map(location)
        .collect::<Vec<_>>();
    match found.as_slice() {
        [] => NO_DEFINITION.to_owned(),
        [(uri, range)] => format!("Defined in {}", at(uri, range, cwd)),
        many => {
            let lines = many
                .iter()
                .map(|(uri, range)| format!("  {}", at(uri, range, cwd)))
                .collect::<Vec<_>>();
            format!("Found {} definitions:\n{}", many.len(), lines.join("\n"))
        }
    }
}

fn references(result: &Value, cwd: &Path) -> String {
    let found = items(result)
        .iter()
        .filter(|item| item["uri"].is_string())
        .collect::<Vec<_>>();
    match found.as_slice() {
        [] => NO_REFERENCES.to_owned(),
        [one] => format!(
            "Found 1 reference:\n  {}",
            at(one["uri"].as_str().unwrap_or_default(), &one["range"], cwd)
        ),
        many => {
            let groups = by_file(many.iter().copied(), cwd, |item| item["uri"].as_str());
            let mut lines = vec![format!(
                "Found {} references across {} files:",
                many.len(),
                groups.len()
            )];
            for (file, group) in groups {
                lines.push(format!("\n{file}:"));
                for item in group {
                    let (line, character) = start(&item["range"]);
                    lines.push(format!("  Line {line}:{character}"));
                }
            }
            lines.join("\n")
        }
    }
}

fn hover(result: &Value) -> String {
    if result.is_null() {
        return NO_HOVER.to_owned();
    }
    let contents = &result["contents"];
    let text = match contents {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part {
                Value::String(text) => text.clone(),
                part => part["value"].as_str().unwrap_or_default().to_owned(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        contents => contents["value"].as_str().unwrap_or_default().to_owned(),
    };
    match &result["range"] {
        Value::Null => text,
        range => {
            let (line, character) = start(range);
            format!("Hover info at {line}:{character}:\n{text}")
        }
    }
}

fn kind(item: &Value) -> &'static str {
    const KINDS: [&str; 26] = [
        "File",
        "Module",
        "Namespace",
        "Package",
        "Class",
        "Method",
        "Property",
        "Field",
        "Constructor",
        "Enum",
        "Interface",
        "Function",
        "Variable",
        "Constant",
        "String",
        "Number",
        "Boolean",
        "Array",
        "Object",
        "Key",
        "Null",
        "EnumMember",
        "Struct",
        "Event",
        "Operator",
        "TypeParameter",
    ];
    item["kind"]
        .as_u64()
        .and_then(|kind| kind.checked_sub(1))
        .and_then(|index| KINDS.get(usize::try_from(index).ok()?))
        .copied()
        .unwrap_or("Unknown")
}

fn name(item: &Value) -> &str {
    item["name"].as_str().unwrap_or_default()
}

fn document_symbols(result: &Value, cwd: &Path) -> String {
    let symbols = items(result);
    let Some(first) = symbols.first() else {
        return NO_DOCUMENT_SYMBOLS.to_owned();
    };
    if first.get("location").is_some() {
        return workspace_symbols(result, cwd);
    }
    let mut lines = vec!["Document symbols:".to_owned()];
    for symbol in symbols {
        symbol_lines(symbol, 0, &mut lines);
    }
    lines.join("\n")
}

fn symbol_lines(symbol: &Value, depth: usize, lines: &mut Vec<String>) {
    let mut line = format!("{}{} ({})", "  ".repeat(depth), name(symbol), kind(symbol));
    if let Some(detail) = symbol["detail"]
        .as_str()
        .filter(|detail| !detail.is_empty())
    {
        line.push(' ');
        line.push_str(detail);
    }
    line.push_str(&format!(" - Line {}", start(&symbol["range"]).0));
    lines.push(line);
    for child in items(&symbol["children"]) {
        symbol_lines(child, depth + 1, lines);
    }
}

fn workspace_symbols(result: &Value, cwd: &Path) -> String {
    let found = items(result)
        .iter()
        .filter(|symbol| {
            symbol
                .pointer("/location/uri")
                .is_some_and(Value::is_string)
        })
        .collect::<Vec<_>>();
    if found.is_empty() {
        return NO_WORKSPACE_SYMBOLS.to_owned();
    }
    let mut lines = vec![format!(
        "Found {} {} in workspace:",
        found.len(),
        plural(found.len(), "symbol")
    )];
    for (file, group) in by_file(found.iter().copied(), cwd, location_uri) {
        lines.push(format!("\n{file}:"));
        for symbol in group {
            let line = start(&symbol["location"]["range"]).0;
            let mut text = format!("  {} ({}) - Line {line}", name(symbol), kind(symbol));
            if let Some(container) = symbol["containerName"]
                .as_str()
                .filter(|container| !container.is_empty())
            {
                text.push_str(&format!(" in {container}"));
            }
            lines.push(text);
        }
    }
    lines.join("\n")
}

fn call_item(item: &Value, cwd: &Path) -> String {
    let Some(uri) = item["uri"].as_str() else {
        return format!("{} ({}) - <unknown location>", name(item), kind(item));
    };
    let mut text = format!(
        "{} ({}) - {}:{}",
        name(item),
        kind(item),
        uri::display(uri, cwd),
        start(&item["range"]).0
    );
    if let Some(detail) = item["detail"].as_str().filter(|detail| !detail.is_empty()) {
        text.push_str(&format!(" [{detail}]"));
    }
    text
}

fn call_items(result: &Value, cwd: &Path) -> String {
    match items(result) {
        [] => NO_CALL_ITEM.to_owned(),
        [one] => format!("Call hierarchy item: {}", call_item(one, cwd)),
        many => {
            let mut lines = vec![format!("Found {} call hierarchy items:", many.len())];
            lines.extend(
                many.iter()
                    .map(|item| format!("  {}", call_item(item, cwd))),
            );
            lines.join("\n")
        }
    }
}

/// The words of one direction of calls.
struct Direction {
    /// The field of a call that holds the other function.
    peer: &'static str,
    none: &'static str,
    word: &'static str,
    ranges: &'static str,
}

const INCOMING: Direction = Direction {
    peer: "from",
    none: "No incoming calls found (nothing calls this function)",
    word: "incoming",
    ranges: "calls at",
};

const OUTGOING: Direction = Direction {
    peer: "to",
    none: "No outgoing calls found (this function calls nothing)",
    word: "outgoing",
    ranges: "called from",
};

fn calls(result: &Value, cwd: &Path, direction: &Direction) -> String {
    let all = items(result);
    if all.is_empty() {
        return direction.none.to_owned();
    }
    let mut lines = vec![format!(
        "Found {} {} {}:",
        all.len(),
        direction.word,
        plural(all.len(), "call")
    )];
    let known = all.iter().filter(|call| call[direction.peer].is_object());
    for (file, group) in by_file(known, cwd, |call| call[direction.peer]["uri"].as_str()) {
        lines.push(format!("\n{file}:"));
        for call in group {
            let peer = &call[direction.peer];
            let mut text = format!(
                "  {} ({}) - Line {}",
                name(peer),
                kind(peer),
                start(&peer["range"]).0
            );
            let ranges = items(&call["fromRanges"])
                .iter()
                .map(|range| {
                    let (line, character) = start(range);
                    format!("{line}:{character}")
                })
                .collect::<Vec<_>>();
            if !ranges.is_empty() {
                text.push_str(&format!(" [{}: {}]", direction.ranges, ranges.join(", ")));
            }
            lines.push(text);
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cwd() -> &'static Path {
        Path::new("/work/app")
    }

    fn range(line: u64, character: u64) -> Value {
        json!({ "start": { "line": line, "character": character }, "end": { "line": line, "character": character } })
    }

    fn loc(path: &str, line: u64, character: u64) -> Value {
        json!({ "uri": format!("file://{path}"), "range": range(line, character) })
    }

    #[test]
    fn definitions_are_written_as_claude_code_writes_them() {
        let one = Operation::GoToDefinition.format(&loc("/work/app/src/a.rs", 4, 2), cwd());
        assert_eq!(one, "Defined in src/a.rs:5:3");
        let link = json!([{ "targetUri": "file:///work/app/b.rs", "targetRange": range(9, 0), "targetSelectionRange": range(9, 4) }]);
        assert_eq!(
            Operation::GoToDefinition.format(&link, cwd()),
            "Defined in b.rs:10:5"
        );
        let two = json!([loc("/work/app/a.rs", 0, 0), loc("/usr/lib/x.rs", 1, 1)]);
        assert_eq!(
            Operation::GoToImplementation.format(&two, cwd()),
            "Found 2 definitions:\n  a.rs:1:1\n  /usr/lib/x.rs:2:2"
        );
        assert_eq!(
            Operation::GoToDefinition.format(&json!([]), cwd()),
            NO_DEFINITION
        );
        assert_eq!(
            Operation::GoToDefinition.format(&Value::Null, cwd()),
            NO_DEFINITION
        );
    }

    #[test]
    fn references_are_grouped_by_file() {
        let found = json!([
            loc("/work/app/a.rs", 0, 4),
            loc("/work/app/b.rs", 2, 0),
            loc("/work/app/a.rs", 7, 1),
        ]);
        assert_eq!(
            Operation::FindReferences.format(&found, cwd()),
            "Found 3 references across 2 files:\n\na.rs:\n  Line 1:5\n  Line 8:2\n\nb.rs:\n  Line 3:1"
        );
        assert_eq!(
            Operation::FindReferences.format(&json!([loc("/work/app/a.rs", 0, 0)]), cwd()),
            "Found 1 reference:\n  a.rs:1:1"
        );
        assert_eq!(
            Operation::FindReferences.format(&Value::Null, cwd()),
            NO_REFERENCES
        );
    }

    #[test]
    fn hover_joins_its_contents_under_its_position() {
        let markup = json!({ "contents": { "kind": "markdown", "value": "fn main()" }, "range": range(2, 3) });
        assert_eq!(
            Operation::Hover.format(&markup, cwd()),
            "Hover info at 3:4:\nfn main()"
        );
        let marked = json!({ "contents": ["a", { "language": "rust", "value": "b" }] });
        assert_eq!(Operation::Hover.format(&marked, cwd()), "a\nb");
        assert_eq!(Operation::Hover.format(&Value::Null, cwd()), NO_HOVER);
    }

    #[test]
    fn symbols_are_listed_with_their_kind_and_line() {
        let document = json!([{ "name": "Foo", "kind": 23, "detail": "struct", "range": range(0, 0), "children": [
            { "name": "bar", "kind": 6, "range": range(3, 4) }
        ] }]);
        assert_eq!(
            Operation::DocumentSymbol.format(&document, cwd()),
            "Document symbols:\nFoo (Struct) struct - Line 1\n  bar (Method) - Line 4"
        );
        let workspace = json!([
            { "name": "Foo", "kind": 5, "location": loc("/work/app/a.rs", 1, 0), "containerName": "m" },
            { "name": "x", "kind": 99, "location": loc("/work/app/a.rs", 5, 0) },
        ]);
        assert_eq!(
            Operation::WorkspaceSymbol.format(&workspace, cwd()),
            "Found 2 symbols in workspace:\n\na.rs:\n  Foo (Class) - Line 2 in m\n  x (Unknown) - Line 6"
        );
        assert_eq!(
            Operation::DocumentSymbol.format(&json!([]), cwd()),
            NO_DOCUMENT_SYMBOLS
        );
        assert_eq!(
            Operation::WorkspaceSymbol.format(&json!([]), cwd()),
            NO_WORKSPACE_SYMBOLS
        );
    }

    #[test]
    fn calls_name_the_other_function_and_where_the_calls_are() {
        let item = json!({ "name": "run", "kind": 12, "uri": "file:///work/app/a.rs", "range": range(9, 0), "detail": "fn()" });
        assert_eq!(
            Operation::PrepareCallHierarchy.format(&json!([item]), cwd()),
            "Call hierarchy item: run (Function) - a.rs:10 [fn()]"
        );
        let incoming = json!([{ "from": item, "fromRanges": [range(11, 4), range(12, 8)] }]);
        assert_eq!(
            Operation::IncomingCalls.format(&incoming, cwd()),
            "Found 1 incoming call:\n\na.rs:\n  run (Function) - Line 10 [calls at: 12:5, 13:9]"
        );
        let outgoing = json!([{ "to": item, "fromRanges": [] }, { "to": item }]);
        assert_eq!(
            Operation::OutgoingCalls.format(&outgoing, cwd()),
            "Found 2 outgoing calls:\n\na.rs:\n  run (Function) - Line 10\n  run (Function) - Line 10"
        );
        assert_eq!(
            Operation::IncomingCalls.format(&json!([]), cwd()),
            "No incoming calls found (nothing calls this function)"
        );
    }
}

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::WorkingDirs;
use crate::files::FileState;
use crate::workdir::BaseDir;
use crate::{Tool, parse_input};

/// The edit tool of the GPT family, in place of Edit and Write: the models are trained on the
/// Codex patch format, so one `apply_patch` call adds, updates, moves and deletes files.
///
/// The whole patch is computed in memory before anything is written: a hunk that does not match
/// leaves every file as it was. There is no Read-first rule: the context lines of a hunk must
/// match the file on disk, which is the same guarantee.
pub struct ApplyPatch {
    files: FileState,
    base: BaseDir,
}

impl ApplyPatch {
    /// Relative paths of a patch are resolved against `cwd`.
    pub fn new(files: FileState, cwd: impl Into<PathBuf>) -> Self {
        Self {
            files,
            base: BaseDir::Fixed(cwd.into()),
        }
    }

    /// Relative paths of a patch are resolved against the root of the calling session in
    /// `dirs`: its worktree when it works in one, else the directory it was launched in.
    pub fn with_dirs(self, dirs: Arc<WorkingDirs>) -> Self {
        Self {
            base: BaseDir::Sessions(dirs),
            ..self
        }
    }
}

#[derive(Deserialize)]
struct Input {
    input: String,
}

impl Tool for ApplyPatch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "apply_patch".into(),
            description: "Edits files with a patch: add, update, move and delete files in one \
                call. Pass the whole patch in `input`.\n\n\
                *** Begin Patch\n\
                [ one or more file sections ]\n\
                *** End Patch\n\n\
                A file section starts with one of:\n\
                *** Add File: <path> - every following line starts with + and is the content.\n\
                *** Delete File: <path>\n\
                *** Update File: <path> - optionally followed by `*** Move to: <new path>`, then \
                one or more hunks.\n\n\
                A hunk starts with `@@`, optionally followed by a line of the file that precedes \
                the change (a class or function header). Each hunk line starts with a space \
                (unchanged line), - (removed line) or + (added line). Show 3 lines of context \
                before and after each change, and add `@@ <header>` when they are not unique in \
                the file. `*** End of File` after a hunk anchors it at the end of the file.\n\n\
                Example:\n\
                *** Begin Patch\n\
                *** Update File: src/app.py\n\
                @@ def greet():\n\
                -    print(\"Hi\")\n\
                +    print(\"Hello, world!\")\n\
                *** End Patch\n\n\
                Paths are relative to the working directory. The context and removed lines must \
                match the file exactly; if the patch does not apply, read the file again."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "input": {
                        "type": "string",
                        "description": "The entire contents of the patch, from *** Begin Patch to *** End Patch"
                    }
                },
                "required": ["input"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("apply_patch", input)?;
            let operations = parse(&input.input)?;
            let cwd = self.base.of_caller();
            let mut tree = Tree::new(&cwd);
            let mut summary = Vec::new();
            for operation in &operations {
                summary.push(tree.apply(operation).await?);
            }
            for (path, content) in &tree.pending {
                match content {
                    Some(content) => {
                        if let Some(parent) = path.parent() {
                            tokio::fs::create_dir_all(parent).await.map_err(|err| {
                                format!("Cannot create {}: {err}", parent.display())
                            })?;
                        }
                        tokio::fs::write(path, content)
                            .await
                            .map_err(|err| format!("Cannot write {}: {err}", path.display()))?;
                        self.files.record(path, content, None).await;
                    }
                    None => tokio::fs::remove_file(path)
                        .await
                        .map_err(|err| format!("Cannot delete {}: {err}", path.display()))?,
                }
            }
            Ok(format!(
                "Success. Updated the following files:\n{}",
                summary.join("\n")
            ))
        })
    }
}

enum Operation {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        chunks: Vec<Chunk>,
    },
}

#[derive(Default)]
struct Chunk {
    /// The line of the file the hunk follows, from `@@ <header>`.
    header: Option<String>,
    old: Vec<String>,
    new: Vec<String>,
    at_end: bool,
}

fn parse(patch: &str) -> Result<Vec<Operation>, String> {
    let lines: Vec<&str> = patch.trim().lines().collect();
    if lines.first().map(|line| line.trim()) != Some("*** Begin Patch") {
        return Err("The patch must start with the line `*** Begin Patch`.".into());
    }
    if lines.last().map(|line| line.trim()) != Some("*** End Patch") || lines.len() < 2 {
        return Err("The patch must end with the line `*** End Patch`.".into());
    }
    let body = &lines[1..lines.len() - 1];
    let mut operations = Vec::new();
    let mut at = 0;
    while at < body.len() {
        let line = body[at].trim();
        at += 1;
        let section_end = |from: usize| {
            body[from..]
                .iter()
                .position(|line| is_header(line))
                .map_or(body.len(), |offset| from + offset)
        };
        if let Some(path) = line.strip_prefix("*** Add File:") {
            let end = section_end(at);
            let content = body[at..end]
                .iter()
                .map(|line| {
                    line.strip_prefix('+')
                        .map(|text| format!("{text}\n"))
                        .ok_or_else(|| {
                            format!("Every line of an added file starts with +, got: {line}")
                        })
                })
                .collect::<Result<String, String>>()?;
            operations.push(Operation::Add {
                path: path.trim().into(),
                content,
            });
            at = end;
        } else if let Some(path) = line.strip_prefix("*** Delete File:") {
            operations.push(Operation::Delete {
                path: path.trim().into(),
            });
        } else if let Some(path) = line.strip_prefix("*** Update File:") {
            let move_to = body
                .get(at)
                .and_then(|line| line.trim().strip_prefix("*** Move to:"))
                .map(|path| path.trim().to_owned());
            at += usize::from(move_to.is_some());
            let end = section_end(at);
            let chunks = parse_chunks(&body[at..end], path.trim())?;
            operations.push(Operation::Update {
                path: path.trim().into(),
                move_to,
                chunks,
            });
            at = end;
        } else if !line.is_empty() {
            return Err(format!(
                "Unexpected line in the patch: `{line}`. A section starts with `*** Add File:`, \
                 `*** Delete File:` or `*** Update File:`."
            ));
        }
    }
    if operations.is_empty() {
        return Err("The patch changes no file.".into());
    }
    Ok(operations)
}

fn is_header(line: &str) -> bool {
    let line = line.trim();
    ["*** Add File:", "*** Delete File:", "*** Update File:"]
        .iter()
        .any(|header| line.starts_with(header))
}

fn parse_chunks(lines: &[&str], path: &str) -> Result<Vec<Chunk>, String> {
    let mut chunks: Vec<Chunk> = Vec::new();
    for line in lines {
        if let Some(header) = line.strip_prefix("@@") {
            let header = header.trim();
            chunks.push(Chunk {
                header: (!header.is_empty()).then(|| header.to_owned()),
                ..Chunk::default()
            });
            continue;
        }
        // The first hunk of a file may omit its `@@`.
        if chunks.is_empty() {
            chunks.push(Chunk::default());
        }
        let chunk = chunks.last_mut().expect("a chunk was just pushed");
        match line.chars().next() {
            _ if line.trim() == "*** End of File" => chunk.at_end = true,
            None => {
                chunk.old.push(String::new());
                chunk.new.push(String::new());
            }
            Some(' ') => {
                chunk.old.push(line[1..].into());
                chunk.new.push(line[1..].into());
            }
            Some('-') => chunk.old.push(line[1..].into()),
            Some('+') => chunk.new.push(line[1..].into()),
            Some(_) => {
                return Err(format!(
                    "Unexpected line in a hunk of {path}: `{line}`. Hunk lines start with a space, \
                     - or +."
                ));
            }
        }
    }
    if chunks.is_empty()
        || chunks
            .iter()
            .any(|chunk| chunk.old.is_empty() && chunk.new.is_empty())
    {
        return Err(format!("The update of {path} has an empty hunk."));
    }
    Ok(chunks)
}

/// The files as the patch leaves them, built up in memory. `None` is a deleted file.
struct Tree<'a> {
    cwd: &'a Path,
    pending: Vec<(PathBuf, Option<String>)>,
}

impl<'a> Tree<'a> {
    fn new(cwd: &'a Path) -> Self {
        Self {
            cwd,
            pending: Vec::new(),
        }
    }

    fn resolve(&self, path: &str) -> PathBuf {
        self.cwd.join(path)
    }

    fn set(&mut self, path: PathBuf, content: Option<String>) {
        match self.pending.iter_mut().find(|(known, _)| *known == path) {
            Some(entry) => entry.1 = content,
            None => self.pending.push((path, content)),
        }
    }

    /// The content of a file as the patch has it so far, `None` when it does not exist.
    async fn read(&self, path: &Path) -> Result<Option<String>, String> {
        if let Some((_, content)) = self.pending.iter().find(|(known, _)| known == path) {
            return Ok(content.clone());
        }
        match tokio::fs::read(path).await {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(format!("Cannot read {}: {err}", path.display())),
        }
    }

    async fn apply(&mut self, operation: &Operation) -> Result<String, String> {
        match operation {
            Operation::Add { path, content } => {
                let target = self.resolve(path);
                if self.read(&target).await?.is_some() {
                    return Err(format!(
                        "{path} already exists. Use `*** Update File:` to change it, or delete it first."
                    ));
                }
                self.set(target, Some(content.clone()));
                Ok(format!("A {path}"))
            }
            Operation::Delete { path } => {
                let target = self.resolve(path);
                if self.read(&target).await?.is_none() {
                    return Err(format!("Cannot delete {path}: it does not exist."));
                }
                self.set(target, None);
                Ok(format!("D {path}"))
            }
            Operation::Update {
                path,
                move_to,
                chunks,
            } => {
                let source = self.resolve(path);
                let content = self
                    .read(&source)
                    .await?
                    .ok_or_else(|| format!("Cannot update {path}: it does not exist."))?;
                let updated = update(&content, chunks, path)?;
                match move_to {
                    Some(to) => {
                        let target = self.resolve(to);
                        if target != source && self.read(&target).await?.is_some() {
                            return Err(format!("Cannot move {path} to {to}: it already exists."));
                        }
                        self.set(source, None);
                        self.set(target, Some(updated));
                        Ok(format!("M {path} -> {to}"))
                    }
                    None => {
                        self.set(source, Some(updated));
                        Ok(format!("M {path}"))
                    }
                }
            }
        }
    }
}

/// The content with every hunk applied. Hunks match in order: each one is looked for after the
/// previous one, as the model writes them top to bottom.
fn update(content: &str, chunks: &[Chunk], path: &str) -> Result<String, String> {
    let crlf = content.contains("\r\n");
    let mut lines: Vec<String> = content.split('\n').map(str::to_owned).collect();
    // The text after the last newline is empty: it is not a line.
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let mut replacements: Vec<(usize, usize, Vec<String>)> = Vec::new();
    let mut from = 0;
    for chunk in chunks {
        if let Some(header) = &chunk.header {
            let at = seek(&lines, std::slice::from_ref(header), from, false).ok_or_else(|| {
                not_found(path, &format!("the line `{header}` that the hunk follows"))
            })?;
            from = at + 1;
        }
        if chunk.old.is_empty() {
            // Pure addition: at the end of the file.
            replacements.push((lines.len(), 0, chunk.new.clone()));
            continue;
        }
        let (mut old, mut new) = (chunk.old.as_slice(), chunk.new.as_slice());
        let mut found = seek(&lines, old, from, chunk.at_end);
        // A hunk that ends with an empty line stands for the final newline, which `lines` lacks.
        if found.is_none() && old.last().is_some_and(String::is_empty) {
            old = &old[..old.len() - 1];
            new = new.strip_suffix(&[String::new()]).unwrap_or(new);
            found = seek(&lines, old, from, chunk.at_end);
        }
        let at =
            found.ok_or_else(|| not_found(path, &format!("these lines:\n{}", old.join("\n"))))?;
        replacements.push((at, old.len(), new.to_vec()));
        from = at + old.len();
    }
    replacements.sort_by_key(|replacement| std::cmp::Reverse(replacement.0));
    for (at, removed, new) in replacements {
        lines.splice(at..at + removed, new);
    }
    if crlf {
        // New lines take the line ending of the file.
        lines
            .iter_mut()
            .for_each(|line| *line = format!("{}\r", line.trim_end_matches('\r')));
    }
    Ok(lines.join("\n") + "\n")
}

fn not_found(path: &str, what: &str) -> String {
    format!(
        "The patch does not apply to {path}: cannot find {what}. The context and removed lines \
         must match the file exactly. Read {path} again to see its current content, then send a \
         new patch."
    )
}

/// The first position at or after `from` where `pattern` matches the lines: exactly, then
/// ignoring trailing whitespace, then ignoring surrounding whitespace. With `at_end`, the end of
/// the file is tried first.
fn seek(lines: &[String], pattern: &[String], from: usize, at_end: bool) -> Option<usize> {
    if pattern.is_empty() {
        return Some(from);
    }
    if pattern.len() > lines.len() {
        return None;
    }
    let last = lines.len() - pattern.len();
    let start = match at_end {
        true => last,
        false => from,
    };
    let same: [fn(&str, &str) -> bool; 3] = [
        |a, b| a == b,
        |a, b| a.trim_end() == b.trim_end(),
        |a, b| a.trim() == b.trim(),
    ];
    same.iter().find_map(|same| {
        (start..=last).find(|at| {
            pattern
                .iter()
                .zip(&lines[*at..])
                .all(|(wanted, line)| same(line, wanted))
        })
    })
}

use std::borrow::Cow;
use std::path::Path;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use similar::TextDiff;
use tmrw_provider::{ToolContent, ToolSpec};
use tokio::io::AsyncReadExt;

use crate::files::{FileState, require_absolute};
use crate::media::{self, HEAD_BYTES, Media, Pages, Poppler};
use crate::outputs::{OutputShelf, SHELF, Stored, stored_ref};
use crate::{Failure, OutputLimit, Tool, parse_input};

const DEFAULT_LIMIT: usize = 2000;
/// Past this size, a Read without offset or limit is refused rather than loaded whole.
const MAX_WHOLE_BYTES: u64 = 256 * 1024;
/// The same with `allow_large`: past it no context holds the file.
const MAX_LARGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 2000;
const MAX_TOKENS: usize = 25_000;
/// Rough estimate of the characters in one token, for source code and prose.
const CHARS_PER_TOKEN: usize = 4;
/// Room left under the cap for the notice that ends a partial view, so that a view with its
/// notice is within the budget of a tool result (`ToolOutputBudget`).
const NOTICE_RESERVE: usize = 400;
/// The bytes of a file looked at for a NUL, which marks a binary file.
const BINARY_PROBE: usize = 8 * 1024;

pub struct Read {
    files: FileState,
    /// Whether the model sees images and PDFs in a tool result.
    media: bool,
    poppler: Poppler,
}

impl Read {
    pub fn new(files: FileState) -> Self {
        Self {
            files,
            media: true,
            poppler: Poppler::default(),
        }
    }

    /// For a model that cannot see images or PDFs in a tool result
    /// (`Capabilities::tool_result_media`): Read says so rather than send them.
    pub fn without_media(self) -> Self {
        Self {
            media: false,
            ..self
        }
    }

    /// Runs the PDF tools in a sandbox of their own, as the session runs Bash in one.
    pub fn confining_pdf_tools(self) -> Self {
        Self {
            poppler: Poppler::new(true),
            ..self
        }
    }
}

#[derive(Deserialize)]
struct Input {
    file_path: String,
    offset: Option<Value>,
    limit: Option<Value>,
    pages: Option<String>,
    allow_large: Option<bool>,
}

impl Input {
    /// Whether the call asked to go past the usual limits.
    fn large(&self) -> bool {
        large(self.allow_large)
    }
}

/// What `allow_large` asks for: going past the limits only when it is `true`.
fn large(allow_large: Option<bool>) -> bool {
    allow_large == Some(true)
}

impl Tool for Read {
    fn concurrent(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Read".into(),
            description: "Reads a file from the local filesystem. file_path must be absolute. \
                Output is numbered like `cat -n`. Reads up to 2000 lines from the start by \
                default; use offset (1-based line number) and limit to read other parts of a \
                large file. Lines longer than 2000 characters are truncated. Output is capped at about \
                25000 tokens: past that, a partial view is returned. Reading a file again \
                returns a notice when it is unchanged, or the diff when it changed. A tool \
                result that was cut names an output:<id>: pass it as file_path to read the full \
                 output, offset and limit counting lines. A summary that continued the \
                 conversation names chapter:<n>, the conversation before it: pass that as \
                 file_path the same way. Images (PNG, JPEG, GIF, WebP) are shown to you as \
                 images. A PDF of up to 10 pages is read whole; for a longer one pass pages \
                 (at most 20 per call). A Jupyter notebook (.ipynb) is read cell by cell, with \
                 its outputs."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "file_path": {
                        "type": "string",
                        "description": "The absolute path to the file to read"
                    },
                    "offset": {
                        "description": "The line number to start reading from. Only provide if the file is too large to read at once",
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 9007199254740991_u64
                    },
                    "limit": {
                        "description": "The number of lines to read. Only provide if the file is too large to read at once.",
                        "type": "integer",
                        "exclusiveMinimum": 0,
                        "maximum": 9007199254740991_u64
                    },
                    "pages": {
                        "type": "string",
                        "description": "Page range for PDF files (e.g., \"1-5\", \"3\", \"10-20\"). Only applicable to PDF files. Maximum 20 pages per request."
                    },
                    "allow_large": {
                        "type": "boolean",
                        "description": "Set to true to read a text file, or a line range of one, that is over the usual size limits, up to what still fits in your context. Only use this when you genuinely need all of it or the user asked for the whole file; otherwise read it in parts with offset and limit, or search it."
                    }
                },
                "required": ["file_path"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    /// A call with `allow_large` is bounded by the room the context has left; any other by the
    /// budget of Read, which pages of cut outputs are cut to and which never shrinks.
    fn output_limit(&self, input: &Value) -> OutputLimit {
        // Read off the input as it is: this runs for every call, and copies nothing.
        match large(input.get("allow_large").and_then(Value::as_bool)) {
            true => OutputLimit::Context,
            false => OutputLimit::Unscaled,
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.call_content(input)
                .await
                .map(|content| content.text())
                .map_err(|failure| failure.into_content().text())
        })
    }

    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move { self.read(input).await.map_err(Failure::error) })
    }
}

impl Read {
    async fn read(&self, input: Value) -> Result<ToolContent, String> {
        let input = parse_input::<Input>("Read", input)?;
        if let Some(stored) = stored_ref(&input.file_path) {
            return read_stored(stored?, input.offset.as_ref(), input.limit.as_ref())
                .await
                .map(ToolContent::Text);
        }
        let path = require_absolute(&input.file_path)?;
        let (offset, limit) = line_window(input.offset.as_ref(), input.limit.as_ref())?;
        let meta = tokio::fs::metadata(path).await.ok();
        if meta.as_ref().is_some_and(|meta| meta.is_dir()) {
            return list_directory(path, &input.file_path)
                .await
                .map(ToolContent::Text);
        }
        let size = meta.map_or(0, |meta| meta.len());
        // A file that can be read whole is read once: its first bytes say what it is, and the
        // text is already there. A larger one is looked at by its head first.
        let mut whole = match size <= MAX_WHOLE_BYTES {
            true => Some(read_bytes(path, &input.file_path).await?),
            false => None,
        };
        let media = match &whole {
            Some(bytes) => Media::of(path, &bytes[..bytes.len().min(HEAD_BYTES)]),
            None => Media::of(path, &head(path).await),
        };
        if !self.media && matches!(media, Some(Media::Image(_) | Media::Pdf)) {
            return Err(format!(
                "{} is an image or a PDF, and this model cannot see them in a tool result. \
                 Describe what you need from it to the user, or extract its text with Bash \
                 (pdftotext for a PDF).",
                input.file_path
            ));
        }
        let pages = input.pages.as_deref().map(Pages::parse).transpose()?;
        if pages.is_some() && media != Some(Media::Pdf) {
            return Err(format!(
                "pages applies to PDF files only, and {} is not one. Use offset and limit.",
                input.file_path
            ));
        }
        let whole_limit = match input.large() {
            true => MAX_LARGE_BYTES,
            false => MAX_WHOLE_BYTES,
        };
        if media == Some(Media::Notebook) && size > whole_limit {
            return Err(format!(
                "{} is a notebook of {} KB, over the {} KB read at once{}. Read its cells with \
                 Bash and jq.",
                input.file_path,
                size / 1024,
                whole_limit / 1024,
                match input.large() {
                    true => " even with allow_large",
                    false => ": set allow_large if you need all of it",
                }
            ));
        }
        if media.is_none() && offset.is_none() && limit.is_none() && size > whole_limit {
            return Err(match input.large() {
                true => format!(
                    "{} is {} MB, over the {} MB that can be read whole even with allow_large. \
                     Pass offset and limit to read part of it, or search it with Grep.",
                    input.file_path,
                    size / (1024 * 1024),
                    MAX_LARGE_BYTES / (1024 * 1024)
                ),
                false => format!(
                    "{} is {} KB, over the {} KB that can be read whole. Pass offset and limit \
                     to read part of it, search it with Grep, or set allow_large if you need \
                     all of it.",
                    input.file_path,
                    size / 1024,
                    MAX_WHOLE_BYTES / 1024
                ),
            });
        }
        match media {
            Some(Media::Image(media_type)) => {
                media::image(media_type, path, size, &input.file_path).await
            }
            Some(Media::Pdf) => self.poppler.read(path, size, pages, &input.file_path).await,
            Some(Media::Notebook) => {
                let bytes = match whole.take() {
                    Some(bytes) => bytes,
                    None => read_bytes(path, &input.file_path).await?,
                };
                let text = String::from_utf8_lossy(&bytes);
                let content = media::notebook(&text, &input.file_path, self.media)?;
                // Images go past the bound of the context: only a notebook of text may be large.
                let large = input.large() && !content.has_media();
                if !large && content.text().len() > MAX_TOKENS * CHARS_PER_TOKEN {
                    return Err(format!(
                        "{} is over the {MAX_TOKENS} tokens Read shows at once. Set allow_large \
                         to read all of it if it has no image output, or read its cells with \
                         Bash and jq.",
                        input.file_path
                    ));
                }
                // NotebookEdit checks the file against what was read: the JSON, not the cells.
                self.files.record(path, &text, None).await;
                Ok(content)
            }
            None => {
                let bytes = match whole.take() {
                    Some(bytes) => bytes,
                    None => read_bytes(path, &input.file_path).await?,
                };
                if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0) {
                    return Err(format!(
                        "{} is a binary file: Read shows text, images, PDFs and notebooks. \
                         Inspect it with Bash (file, xxd, strings).",
                        input.file_path
                    ));
                }
                let window = TextWindow {
                    offset,
                    limit,
                    large: input.large(),
                };
                self.read_text(path, &bytes, window, &input.file_path)
                    .await
                    .map(ToolContent::Text)
            }
        }
    }

    async fn read_text(
        &self,
        path: &Path,
        bytes: &[u8],
        window: TextWindow,
        file_path: &str,
    ) -> Result<String, String> {
        // Valid UTF-8 is the usual case, and checked much faster than the lossy conversion.
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => Cow::Borrowed(text),
            Err(_) => String::from_utf8_lossy(bytes),
        };
        let start = window.offset.unwrap_or(1).max(1) - 1;
        let limit = match window.large {
            true => window.limit.unwrap_or(usize::MAX),
            false => window.limit.unwrap_or(DEFAULT_LIMIT),
        };
        let previous = self.files.replace(path, &text, Some((start, limit))).await;
        if let Some(previous) = previous.filter(|previous| previous.shown) {
            if previous.matches(&text) {
                if previous.window == Some((start, limit)) {
                    return Ok(format!(
                        "{file_path} is unchanged since you last read it with the same offset \
                         and limit. Its content is still in this conversation: use that instead \
                         of reading it again."
                    ));
                }
            } else if let Some(diff) = previous
                .text()
                .and_then(|before| changes(before, &text, file_path))
            {
                return Ok(diff);
            }
        }

        // Same count as `text.lines().count()`, without splitting the whole file.
        let newlines = text.bytes().filter(|&byte| byte == b'\n').count();
        let total = newlines + usize::from(!text.is_empty() && !text.ends_with('\n'));
        if total == 0 {
            return Ok("(the file is empty)".into());
        }
        if start >= total {
            return Err(format!(
                "offset {} is past the end of the file, which has {total} lines",
                start + 1
            ));
        }
        let cap = match window.large {
            true => usize::MAX,
            false => MAX_TOKENS * CHARS_PER_TOKEN,
        };
        let mut out = String::new();
        let mut shown = 0;
        for (index, line) in text.lines().enumerate().skip(start).take(limit) {
            // A line of at most MAX_LINE_CHARS bytes has at most that many characters.
            let line = match line.len() > MAX_LINE_CHARS {
                true => match line.char_indices().nth(MAX_LINE_CHARS) {
                    Some((cut, _)) => &line[..cut],
                    None => line,
                },
                false => line,
            };
            let kept = out.len();
            if shown > 0 {
                out.push('\n');
            }
            push_number(&mut out, index + 1);
            out.push('\t');
            out.push_str(line);
            // Always keep one line, so that a read makes progress.
            if shown > 0 && out.len() + 1 + NOTICE_RESERVE > cap {
                out.truncate(kept);
                break;
            }
            shown += 1;
        }
        let end = start + shown;
        if end < start.saturating_add(limit).min(total) {
            out.push_str(&format!(
                "\n\n(Partial view, lines {}-{end} of {total}: the output is limited to \
                 about {MAX_TOKENS} tokens. Call Read again with offset={} and a smaller \
                 limit to continue, or use Grep to find what you need.)",
                start + 1,
                end + 1
            ));
        } else if end < total {
            out.push_str(&format!(
                "\n\n(Showing lines {}-{end} of {total}. Use offset and limit to read more.)",
                start + 1
            ));
        }
        // A view the session cuts to its budget did not reach the model whole: the same read
        // again must show it, not say it is unchanged.
        let shown_whole = SHELF
            .try_with(|shelf| shelf.keeps_whole(out.len()))
            .unwrap_or(true);
        if !shown_whole {
            self.files.record(path, &text, None).await;
        }
        Ok(out)
    }
}

async fn read_bytes(path: &Path, file_path: &str) -> Result<Vec<u8>, String> {
    tokio::fs::read(path)
        .await
        .map_err(|err| format!("Cannot read {file_path}: {err}"))
}

/// The lines a read of a text file asks for, and whether it may go past the usual limits.
#[derive(Clone, Copy)]
struct TextWindow {
    offset: Option<usize>,
    limit: Option<usize>,
    large: bool,
}

/// The first bytes of the file, which tell an image or a PDF; none when it cannot be opened, and
/// the read that follows says why.
async fn head(path: &Path) -> Vec<u8> {
    let mut head = vec![0; HEAD_BYTES];
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return Vec::new();
    };
    let mut filled = 0;
    while filled < head.len() {
        match file.read(&mut head[filled..]).await {
            Ok(0) | Err(_) => break,
            Ok(read) => filled += read,
        }
    }
    head.truncate(filled);
    head
}

/// A page of the full output or chapter `stored` that the journal kept: the lines from `offset`,
/// as they were written, at most `limit` of them and a page of bytes. The pages of one text put
/// end to end are the text, each followed by the line that says where the next one starts.
async fn read_stored(
    stored: Stored,
    offset: Option<&Value>,
    limit: Option<&Value>,
) -> Result<String, String> {
    let (offset, limit) = line_window(offset, limit)?;
    let text = OutputShelf::text(stored).await?;
    // What the session budgets for a page, and never more than a view of a file weighs.
    let page = SHELF
        .try_with(OutputShelf::page_bytes)
        .unwrap_or_default()
        .min(MAX_TOKENS * CHARS_PER_TOKEN - NOTICE_RESERVE);
    let start = offset.unwrap_or(1).max(1) - 1;
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let newlines = text.bytes().filter(|&byte| byte == b'\n').count();
    let total = newlines + usize::from(!text.ends_with('\n'));
    if start >= total {
        return Err(format!(
            "offset {} is past the end of {stored}, which has {total} lines",
            start + 1
        ));
    }

    let mut begin = 0;
    let mut end = 0;
    let mut shown = 0;
    // The bytes of a line that is longer than a page alone: the first ones are shown.
    let mut cut_line = None;
    let mut position = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        if index < start {
            position += line.len();
            continue;
        }
        if index == start {
            begin = position;
            end = position;
        }
        if shown == limit || (shown > 0 && end - begin + line.len() > page) {
            break;
        }
        if line.len() > page {
            let mut cut = page;
            while !line.is_char_boundary(cut) {
                cut -= 1;
            }
            end += cut;
            cut_line = Some(cut);
            shown = 1;
            break;
        }
        end += line.len();
        shown += 1;
    }
    let mut out = text[begin..end].to_owned();
    if let Some(cut) = cut_line {
        out.push_str(&format!(
            "\n[Line {} of {stored} is longer than a page: its first {cut} bytes are shown. \
             Search it with Grep, or continue with offset={}.]",
            start + 1,
            start + 2
        ));
    } else if end < text.len() {
        out.push_str(&format!(
            "\n[Lines {}-{} of {total} of {stored}. Call Read again with offset={} to \
             continue.]",
            start + 1,
            start + shown,
            start + shown + 1
        ));
    }
    Ok(out)
}

/// Reads `offset` and `limit` leniently: small models send numbers as strings, or a
/// `view_range`-style `[start, end]` pair (as an array or a string) in `offset`. Rejecting
/// those costs a whole provider turn for an unambiguous request.
fn line_window(
    offset: Option<&Value>,
    limit: Option<&Value>,
) -> Result<(Option<usize>, Option<usize>), String> {
    let limit = limit.map(|value| line_number(value, "limit")).transpose()?;
    if limit == Some(0) {
        return Err("Invalid input for Read: limit must be at least 1 line".into());
    }
    let Some(offset) = offset else {
        return Ok((None, limit));
    };
    let range = match offset {
        Value::Array(items) => Some(items.clone()),
        Value::String(text) if text.trim_start().starts_with('[') => {
            serde_json::from_str::<Vec<Value>>(text).ok()
        }
        _ => None,
    };
    let Some(range) = range else {
        return Ok((Some(line_number(offset, "offset")?), limit));
    };
    match range.as_slice() {
        [start, end] => {
            let start = line_number(start, "offset")?;
            let end = line_number(end, "offset")?;
            if end < start {
                return Err(format!(
                    "Invalid input for Read: range [{start}, {end}] ends before it starts"
                ));
            }
            Ok((Some(start), limit.or(Some(end - start + 1))))
        }
        _ => Err(
            "Invalid input for Read: offset is a line number; pass the line count in limit".into(),
        ),
    }
}

fn line_number(value: &Value, field: &str) -> Result<usize, String> {
    let number = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    };
    number.map(|number| number as usize).ok_or_else(|| {
        format!("Invalid input for Read: {field} must be a whole number, got {value}")
    })
}

/// Reading a directory lists it instead of failing, saving the turn the model would spend on `ls`.
async fn list_directory(path: &std::path::Path, file_path: &str) -> Result<String, String> {
    const MAX_ENTRIES: usize = 500;
    let mut dir = tokio::fs::read_dir(path)
        .await
        .map_err(|err| format!("Cannot list {file_path}: {err}"))?;
    let mut names = Vec::new();
    while let Some(entry) = dir
        .next_entry()
        .await
        .map_err(|err| format!("Cannot list {file_path}: {err}"))?
    {
        let suffix = match entry.file_type().await {
            Ok(kind) if kind.is_dir() => "/",
            _ => "",
        };
        names.push(format!("{}{suffix}", entry.file_name().to_string_lossy()));
    }
    names.sort();
    let total = names.len();
    names.truncate(MAX_ENTRIES);
    let more = match total > MAX_ENTRIES {
        true => format!(
            "\n({} more entries not shown: use Glob to search.)",
            total - MAX_ENTRIES
        ),
        false => String::new(),
    };
    Ok(format!(
        "{file_path} is a directory, not a file. Its entries ({total}):\n{}{more}\n\nCall Read \
         with a file path to read a file.",
        names.join("\n")
    ))
}

/// `number` right-aligned on six columns, like `{:>6}`, without going through the formatter.
fn push_number(out: &mut String, mut number: usize) {
    let mut digits = [0u8; 20];
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (number % 10) as u8;
        number /= 10;
        if number == 0 {
            break;
        }
    }
    for _ in (digits.len() - start)..6 {
        out.push(' ');
    }
    out.extend(digits[start..].iter().map(|&digit| digit as char));
}

/// A unified diff of what changed since the last read, unless it would be longer than the file.
fn changes(old: &str, new: &str, file_path: &str) -> Option<String> {
    let diff = TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header("previous read", "current")
        .to_string();
    (diff.len() < new.len()).then(|| {
        format!(
            "{file_path} changed since you last read it. Here is the diff against that read; \
             the rest of the file is unchanged.\n\n{diff}"
        )
    })
}

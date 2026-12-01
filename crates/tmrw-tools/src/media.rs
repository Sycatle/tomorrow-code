//! What `Read` hands to the model as it is rather than as text: images, PDFs whole or page by
//! page, and Jupyter notebooks cell by cell with their outputs.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::Value;
use tmrw_provider::{DocumentSource, ImageSource, ResultBlock, ToolContent};
use tmrw_sandbox::{Config, Sandbox};
use tokio::process::Command;

use crate::scratch_dir;

/// A PDF of more pages than this is read by pages only.
const WHOLE_PDF_PAGES: usize = 10;
/// The most pages one call reads.
const MAX_PAGES: usize = 20;

/// A file `Read` does not read as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Media {
    Image(&'static str),
    Pdf,
    Notebook,
}

impl Media {
    /// What `path` holds, by its first bytes (`head`, up to [`HEAD_BYTES`]): an image
    /// signature, or `%PDF-` in the first kilobyte. A notebook is known by its extension. A file
    /// named `.pdf` without the signature is not a PDF.
    pub(crate) fn of(path: &Path, head: &[u8]) -> Option<Self> {
        if let Some(media_type) = image_type(head) {
            return Some(Self::Image(media_type));
        }
        // The header is looked for from each `%` only: most text has few.
        let pdf = head.contains(&b'%')
            && head
                .iter()
                .enumerate()
                .any(|(at, &byte)| byte == b'%' && head[at..].starts_with(b"%PDF-"));
        if pdf {
            return Some(Self::Pdf);
        }
        let extension = path.extension()?.to_str()?;
        extension
            .eq_ignore_ascii_case("ipynb")
            .then_some(Self::Notebook)
    }
}

/// The first bytes of a file that tell what it holds: a PDF header may sit anywhere in the first
/// kilobyte.
pub(crate) const HEAD_BYTES: usize = 1024;

/// The media type of an image by its signature, among those every adapter takes.
fn image_type(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// The image at `path`, of `size` bytes, as one block; refused before it is read when it is too
/// large to send.
pub(crate) async fn image(
    media_type: &str,
    path: &Path,
    size: u64,
    file_path: &str,
) -> Result<ToolContent, String> {
    if size > ImageSource::MAX_BYTES as u64 {
        return Err(format!(
            "{file_path} is a {:.1} MB image, over the {} MB an image may weigh. Make a smaller \
             copy (for example with `convert -resize 50%`) and read that.",
            size as f64 / (1024.0 * 1024.0),
            ImageSource::MAX_BYTES / (1024 * 1024)
        ));
    }
    let bytes = read(path, file_path).await?;
    Ok(ToolContent::Blocks(vec![ResultBlock::Image {
        source: ImageSource::base64(media_type, &bytes),
    }]))
}

async fn read(path: &Path, file_path: &str) -> Result<Vec<u8>, String> {
    tokio::fs::read(path)
        .await
        .map_err(|err| format!("Cannot read {file_path}: {err}"))
}

/// The pages of a PDF one call asks for: `first` to `last`, from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pages {
    first: usize,
    last: usize,
}

impl Pages {
    /// `"3"` or `"1-5"`, at most [`MAX_PAGES`] pages.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let number = |part: &str| {
            part.trim()
                .parse::<usize>()
                .ok()
                .filter(|&page| page > 0)
                .ok_or_else(|| {
                    format!("Invalid pages \"{text}\": use a page (\"3\") or a range (\"1-5\")")
                })
        };
        let (first, last) = match text.split_once('-') {
            Some((first, last)) => (number(first)?, number(last)?),
            None => {
                let page = number(text)?;
                (page, page)
            }
        };
        if last < first {
            return Err(format!(
                "Invalid pages \"{text}\": the range ends before it starts"
            ));
        }
        if last - first + 1 > MAX_PAGES {
            return Err(format!(
                "pages \"{text}\" asks for {} pages; read {MAX_PAGES} at most per call",
                last - first + 1
            ));
        }
        Ok(Self { first, last })
    }
}

/// Past this size, a PDF whose pages nothing could count is read by pages only.
const UNCOUNTED_WHOLE_BYTES: u64 = 2 * 1024 * 1024;
/// The longest side of a rendered page, in pixels: what the API reads without scaling it down.
const PAGE_PIXELS: &str = "1568";
/// What a poppler tool has to finish.
const COUNT_TIMEOUT: Duration = Duration::from_secs(10);
const RENDER_TIMEOUT: Duration = Duration::from_secs(60);
/// Where the poppler tools are looked for: their environment is emptied.
const TOOLS_PATH: &str = "/usr/local/bin:/usr/bin:/bin";

/// Runs the poppler tools (`pdfinfo`, `pdftoppm`) on a PDF the model chose (ADR 0010): with an
/// empty environment and a timeout, and, when the session has a sandbox, in a sandbox of their
/// own that writes only where they render and reaches no host.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Poppler {
    confined: bool,
}

impl Poppler {
    pub(crate) fn new(confined: bool) -> Self {
        Self { confined }
    }

    /// The PDF at `path`, of `size` bytes: whole as a document when it is short and `pages` is
    /// `None`, else the pages asked for, rendered as images. Its pages are counted by `pdfinfo`
    /// first, in its bytes when that fails.
    pub(crate) async fn read(
        self,
        path: &Path,
        size: u64,
        pages: Option<Pages>,
        file_path: &str,
    ) -> Result<ToolContent, String> {
        let fits = size <= DocumentSource::MAX_BYTES as u64;
        let mut bytes = None;
        let mut count = self.page_count(path).await;
        if count.is_none() && fits {
            let read = read(path, file_path).await?;
            count = Some(count_page_objects(&read)).filter(|&count| count > 0);
            bytes = Some(read);
        }
        let Some(pages) = pages else {
            if let Some(count) = count.filter(|&count| count > WHOLE_PDF_PAGES) {
                return Err(format!(
                    "{file_path} has {count} pages, more than the {WHOLE_PDF_PAGES} read whole. \
                     Pass pages (\"1-5\", {MAX_PAGES} pages at most per call) to read part of it."
                ));
            }
            if !fits || (count.is_none() && size > UNCOUNTED_WHOLE_BYTES) {
                return Err(format!(
                    "{file_path} is {:.1} MB and its pages could not be counted whole: pass \
                     pages (\"1-5\", {MAX_PAGES} pages at most per call) to read it.",
                    size as f64 / (1024.0 * 1024.0)
                ));
            }
            let bytes = match bytes {
                Some(bytes) => bytes,
                None => read(path, file_path).await?,
            };
            return Ok(ToolContent::Blocks(vec![ResultBlock::Document {
                source: DocumentSource::pdf(&bytes),
            }]));
        };
        if let Some(count) = count.filter(|&count| pages.first > count) {
            return Err(format!(
                "{file_path} has {count} pages: page {} is past its end",
                pages.first
            ));
        }
        let last = count.map_or(pages.last, |count| pages.last.min(count));
        self.render(path, pages.first, last, file_path).await
    }

    /// The pages of the PDF as `pdfinfo` counts them; `None` when it cannot.
    async fn page_count(self, path: &Path) -> Option<usize> {
        let dir = Scratch::new().await.ok()?;
        let output = self
            .run(&dir.0, "pdfinfo", &[path.as_os_str()], COUNT_TIMEOUT)
            .await
            .ok()?;
        String::from_utf8_lossy(&output)
            .lines()
            .find_map(|line| line.strip_prefix("Pages:"))
            .and_then(|count| count.trim().parse().ok())
    }

    /// The pages `first` to `last` of the PDF at `path`, as images, each after a line that
    /// numbers it, rendered into a directory removed afterwards.
    async fn render(
        self,
        path: &Path,
        first: usize,
        last: usize,
        file_path: &str,
    ) -> Result<ToolContent, String> {
        let failed = |err: std::io::Error| format!("Cannot render {file_path}: {err}");
        let dir = Scratch::new().await.map_err(failed)?;
        let (first_page, last_page) = (first.to_string(), last.to_string());
        let prefix = dir.0.join("page");
        let args = [
            "-jpeg".as_ref(),
            "-scale-to".as_ref(),
            PAGE_PIXELS.as_ref(),
            "-f".as_ref(),
            first_page.as_ref(),
            "-l".as_ref(),
            last_page.as_ref(),
            path.as_os_str(),
            prefix.as_os_str(),
        ];
        self.run(&dir.0, "pdftoppm", &args, RENDER_TIMEOUT)
            .await
            .map_err(|problem| problem.describe(file_path))?;
        let mut images = Vec::new();
        let mut entries = tokio::fs::read_dir(&dir.0).await.map_err(failed)?;
        while let Some(entry) = entries.next_entry().await.map_err(failed)? {
            images.push(entry.path());
        }
        // `page-03.jpg`: the number is padded to the width of the last page, so names sort as
        // pages.
        images.sort();
        let mut blocks = Vec::with_capacity(images.len() * 2);
        for (page, image) in (first..).zip(images) {
            let bytes = tokio::fs::read(&image).await.map_err(failed)?;
            blocks.push(ResultBlock::Text {
                text: format!("Page {page} of {file_path}:"),
            });
            blocks.push(ResultBlock::Image {
                source: ImageSource::base64("image/jpeg", &bytes),
            });
        }
        if blocks.is_empty() {
            return Err(format!("pdftoppm rendered no page of {file_path}"));
        }
        Ok(ToolContent::Blocks(blocks))
    }

    /// Runs `program` with `args`, writing in `dir` only, within `timeout`; its standard output.
    async fn run(
        self,
        dir: &Path,
        program: &str,
        args: &[&std::ffi::OsStr],
        timeout: Duration,
    ) -> Result<Vec<u8>, Problem> {
        // The sandbox lives as long as the command it runs.
        let mut sandbox = None;
        let mut command = match self.confined {
            true => {
                let config = Config::confined(dir.to_path_buf())
                    .map_err(|err| Problem::Failed(err.to_string()))?;
                let confined =
                    Sandbox::new(config).map_err(|unavailable| Problem::Failed(unavailable.0))?;
                let script = std::iter::once(program.into())
                    .chain(args.iter().map(|arg| quote(arg)))
                    .collect::<Vec<String>>()
                    .join(" ");
                let (command, run) = confined
                    .wrap(&format!("exec {script}"))
                    .await
                    .map_err(|err| Problem::Failed(err.to_string()))?;
                sandbox = Some((confined, run));
                command
            }
            false => {
                let mut command = Command::new(program);
                command.args(args);
                command
            }
        };
        command
            .env_clear()
            .env("PATH", TOOLS_PATH)
            .current_dir(dir)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(timeout, command.output()).await;
        drop(sandbox);
        let output = output
            .map_err(|_| Problem::TimedOut(timeout))?
            .map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => Problem::Missing(program.to_owned()),
                _ => Problem::Failed(err.to_string()),
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // A program the sandbox could not find says so on its standard error.
            if stderr.contains("not found") || output.status.code() == Some(127) {
                return Err(Problem::Missing(program.to_owned()));
            }
            return Err(Problem::Failed(stderr.trim().to_owned()));
        }
        Ok(output.stdout)
    }
}

/// Why a poppler tool did not give what was asked.
enum Problem {
    Missing(String),
    TimedOut(Duration),
    Failed(String),
}

impl Problem {
    fn describe(self, file_path: &str) -> String {
        match self {
            Self::Missing(program) => format!(
                "Reading pages of {file_path} needs {program}, which is not installed (package \
                 poppler-utils). Read it without pages if it has {WHOLE_PDF_PAGES} pages or \
                 fewer."
            ),
            Self::TimedOut(limit) => format!(
                "Rendering {file_path} took more than {} s and was stopped: ask for fewer pages.",
                limit.as_secs()
            ),
            Self::Failed(why) => format!("Cannot render {file_path}: {why}"),
        }
    }
}

/// A directory of the scratch space, private to the user, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    async fn new() -> std::io::Result<Self> {
        let dir = scratch_dir().join(format!("pdf-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        // The pages may hold what the user keeps private.
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .await?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The number of the next directory of rendered pages.
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// `arg` quoted for the shell of the sandbox.
fn quote(arg: &std::ffi::OsStr) -> String {
    format!("'{}'", arg.to_string_lossy().replace('\'', "'\\''"))
}

/// The `/Type /Page` objects of a PDF, not its `/Type /Pages` trees; none when they are
/// compressed in object streams.
fn count_page_objects(bytes: &[u8]) -> usize {
    let mut count = 0;
    let mut at = 0;
    while let Some(found) = find(&bytes[at..], b"/Type") {
        let mut next = at + found + b"/Type".len();
        while bytes.get(next).is_some_and(u8::is_ascii_whitespace) {
            next += 1;
        }
        if bytes[next..].starts_with(b"/Page") && !bytes[next..].starts_with(b"/Pages") {
            count += 1;
        }
        at = next;
    }
    count
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A notebook as the model reads it: each cell in a `<cell>` tag that carries the id
/// `NotebookEdit` takes, its source, then its outputs. Text outputs join the text, images go as
/// image blocks.
///
/// Without `media`, the model cannot see images in a tool result: an image output is named in a
/// line of text instead.
pub(crate) fn notebook(text: &str, file_path: &str, media: bool) -> Result<ToolContent, String> {
    let notebook: Value = serde_json::from_str(text)
        .map_err(|err| format!("{file_path} is not a valid notebook: {err}"))?;
    let Some(cells) = notebook["cells"].as_array() else {
        return Err(format!(
            "{file_path} is not a valid notebook: it has no cells"
        ));
    };
    let mut blocks = Vec::new();
    let mut out = String::new();
    for (index, cell) in cells.iter().enumerate() {
        let id = match cell["id"].as_str() {
            Some(id) => id.to_owned(),
            None => format!("cell-{index}"),
        };
        let kind = cell["cell_type"].as_str().unwrap_or("code");
        out.push_str(&format!("<cell id=\"{id}\">"));
        if kind != "code" {
            out.push_str(&format!("<cell_type>{kind}</cell_type>"));
        }
        out.push_str(&joined(&cell["source"]));
        out.push_str(&format!("</cell id=\"{id}\">\n"));
        for output in cell["outputs"].as_array().into_iter().flatten() {
            outputs(output, &mut out, &mut blocks, media);
        }
    }
    if out.is_empty() && blocks.is_empty() {
        return Ok(ToolContent::Text(format!("{file_path} has no cells")));
    }
    if blocks.is_empty() {
        return Ok(ToolContent::Text(out));
    }
    if !out.is_empty() {
        blocks.push(ResultBlock::Text { text: out });
    }
    Ok(ToolContent::Blocks(blocks))
}

/// One output of a code cell: its text into `out`; an image ends the text so far, which goes
/// before it, so that the blocks keep the order of the notebook.
fn outputs(output: &Value, out: &mut String, blocks: &mut Vec<ResultBlock>, media: bool) {
    match output["output_type"].as_str() {
        Some("stream") => push_output(out, &joined(&output["text"])),
        Some("error") => {
            let traceback = output["traceback"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            let summary = format!(
                "{}: {}",
                output["ename"].as_str().unwrap_or("Error"),
                output["evalue"].as_str().unwrap_or("")
            );
            push_output(
                out,
                if traceback.is_empty() {
                    &summary
                } else {
                    &traceback
                },
            );
        }
        Some("execute_result" | "display_data") => {
            let data = &output["data"];
            let image = ["image/png", "image/jpeg"]
                .into_iter()
                .find_map(|media_type| Some((media_type, data[media_type].as_str()?)));
            if let Some((media_type, base64)) = image {
                let source = ImageSource::Base64 {
                    media_type: media_type.to_owned(),
                    data: base64.split_whitespace().collect(),
                };
                if !media {
                    push_output(
                        out,
                        "[image output not shown: this model cannot see images]",
                    );
                    return;
                }
                // An image the API refuses would fail every request that follows.
                if let Err(problem) = source.check() {
                    push_output(out, &format!("[image output not shown: {problem}]"));
                    return;
                }
                if !out.is_empty() {
                    blocks.push(ResultBlock::Text {
                        text: std::mem::take(out),
                    });
                }
                blocks.push(ResultBlock::Image { source });
            } else if !data["text/plain"].is_null() {
                push_output(out, &joined(&data["text/plain"]));
            }
        }
        _ => {}
    }
}

fn push_output(out: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    out.push_str("<output>\n");
    out.push_str(text.trim_end_matches('\n'));
    out.push_str("\n</output>\n");
}

/// A multiline field of nbformat: a string, or a list of lines to join.
fn joined(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_one_or_a_range_of_twenty_at_most() {
        assert_eq!(Pages::parse("3"), Ok(Pages { first: 3, last: 3 }));
        assert_eq!(Pages::parse(" 2 - 5 "), Ok(Pages { first: 2, last: 5 }));
        assert!(Pages::parse("0").is_err());
        assert!(Pages::parse("5-2").is_err());
        assert!(Pages::parse("1-21").unwrap_err().contains("20 at most"));
        assert!(Pages::parse("a-b").is_err());
    }

    #[test]
    fn page_objects_are_counted_without_the_page_trees() {
        let pdf = b"%PDF-1.4\n1 0 obj << /Type /Pages /Kids [2 0 R 3 0 R] >>\n\
            2 0 obj << /Type /Page >>\n3 0 obj <</Type/Page/Parent 1 0 R>>";
        assert_eq!(count_page_objects(pdf), 2);
    }

    #[test]
    fn media_is_known_by_its_signature_before_its_extension() {
        let png = b"\x89PNG\r\n\x1a\n....";
        assert_eq!(
            Media::of(Path::new("a.txt"), png),
            Some(Media::Image("image/png"))
        );
        assert_eq!(
            Media::of(Path::new("a.bin"), b"RIFF....WEBPVP8 "),
            Some(Media::Image("image/webp"))
        );
        assert_eq!(
            Media::of(Path::new("a"), b"junk before\n%PDF-1.7\n"),
            Some(Media::Pdf)
        );
        assert_eq!(
            Media::of(Path::new("a.pdf"), b"not a pdf"),
            None,
            "a name does not make a PDF"
        );
        assert_eq!(Media::of(Path::new("a.ipynb"), b"{"), Some(Media::Notebook));
        assert_eq!(Media::of(Path::new("a.png"), b"not an image"), None);
    }
}

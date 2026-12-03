//! Images the user brings to a prompt: the one on the clipboard (Ctrl+V), or the path of an image
//! file pasted into the input (a drag and drop on most terminals). The input shows a chip,
//! `[Image #1]`, where the image goes; the chips still in the text when it is sent are the images
//! that go with it.
//!
//! The clipboard is read with `wl-paste` (Wayland) or `xclip` (X11): no library, no dependency.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tmrw_provider::ImageSource;

/// The largest image taken, in bytes: what the core accepts.
const MAX_BYTES: usize = ImageSource::MAX_BYTES;
/// How long the clipboard tool has to answer.
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(1);
const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// An image attached to the prompt being written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Image {
    number: usize,
    mime: &'static str,
    data: Vec<u8>,
}

impl Image {
    /// What the input shows in the image's place.
    pub(crate) fn chip(&self) -> String {
        chip(self.number)
    }

    /// The image as the core takes it.
    pub(crate) fn source(&self) -> ImageSource {
        ImageSource::base64(self.mime, &self.data)
    }

    /// `[Image #1] image/png, 640×480, 12.3 KB, ~410 tokens`.
    pub(crate) fn describe(&self) -> String {
        let size = dimensions(self.mime, &self.data)
            .map(|(width, height)| format!("{width}×{height}, "))
            .unwrap_or_default();
        format!(
            "{} {}, {size}{:.1} KB, {}",
            self.chip(),
            self.mime,
            self.data.len() as f64 / 1024.0,
            tokens_label(self.tokens())
        )
    }

    /// What the image costs the model, as the API counts it: width × height / 750 once it is
    /// scaled to fit 1568 pixels on its long side and 1.15 megapixels.
    pub(crate) fn tokens(&self) -> u64 {
        dimensions(self.mime, &self.data).map_or(MAX_TOKENS, |(width, height)| {
            let (width, height) = (f64::from(width), f64::from(height));
            let scale = (LONG_EDGE / width.max(height))
                .min((MAX_PIXELS / (width * height)).sqrt())
                .min(1.0);
            let tokens = (width * scale) * (height * scale) / 750.0;
            (tokens.ceil() as u64).clamp(1, MAX_TOKENS)
        })
    }
}

/// The long side the API scales an image down to.
const LONG_EDGE: f64 = 1568.0;
/// The pixels the API scales an image down to.
const MAX_PIXELS: f64 = 1_150_000.0;
/// The most an image costs: what an image of unknown size is counted.
const MAX_TOKENS: u64 = 1600;

/// `~410 tokens`, `~1.2k tokens`.
pub(crate) fn tokens_label(tokens: u64) -> String {
    match tokens {
        0..1000 => format!("~{tokens} tokens"),
        _ => format!("~{:.1}k tokens", tokens as f64 / 1000.0),
    }
}

/// Width and height read from the header of a PNG, GIF, JPEG or WebP.
fn dimensions(mime: &str, data: &[u8]) -> Option<(u32, u32)> {
    let be16 = |at: usize| {
        Some(u32::from(u16::from_be_bytes(
            data.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    let le16 = |at: usize| {
        Some(u32::from(u16::from_le_bytes(
            data.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    let be32 = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let le24 = |at: usize| {
        let bytes = data.get(at..at + 3)?;
        Some(u32::from(bytes[0]) | u32::from(bytes[1]) << 8 | u32::from(bytes[2]) << 16)
    };
    match mime {
        "image/png" => Some((be32(16)?, be32(20)?)),
        "image/gif" => Some((le16(6)?, le16(8)?)),
        "image/jpeg" => {
            let mut at = 2;
            loop {
                if *data.get(at)? != 0xFF {
                    return None;
                }
                let marker = *data.get(at + 1)?;
                let length = be16(at + 2)? as usize;
                if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                    return Some((be16(at + 7)?, be16(at + 5)?));
                }
                at += 2 + length;
            }
        }
        "image/webp" => match data.get(12..16)? {
            b"VP8 " => Some((le16(26)? & 0x3FFF, le16(28)? & 0x3FFF)),
            b"VP8L" => {
                let bits = u32::from_le_bytes(data.get(21..25)?.try_into().ok()?);
                Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
            }
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            _ => None,
        },
        _ => None,
    }
}

fn chip(number: usize) -> String {
    format!("[Image #{number}]")
}

/// The images of the session, numbered in the order they came. Under the input they can be
/// selected, as in the `Attachments` context of Claude Code: ←→ move, Tab previews, Delete or
/// Backspace removes, ↓ or Esc leaves.
#[derive(Debug, Default)]
pub(crate) struct Attachments {
    images: Vec<Image>,
    last: usize,
    selected: Option<usize>,
}

impl Attachments {
    /// Attaches `data`.
    ///
    /// # Errors
    /// A message for the user: the image is too big.
    pub(crate) fn add(&mut self, mime: &'static str, data: Vec<u8>) -> Result<&Image, String> {
        if data.len() > MAX_BYTES {
            return Err(format!(
                "the image is {:.1} MB, over the {:.2} MB limit",
                data.len() as f64 / (1024.0 * 1024.0),
                MAX_BYTES as f64 / (1024.0 * 1024.0)
            ));
        }
        self.last += 1;
        self.images.push(Image {
            number: self.last,
            mime,
            data,
        });
        Ok(self.images.last().expect("just pushed"))
    }

    /// The images whose chip is still in `text`: the ones that go with the prompt. Empties the
    /// list: the next prompt starts with none.
    pub(crate) fn take_in(&mut self, text: &str) -> Vec<Image> {
        self.selected = None;
        let mut images = std::mem::take(&mut self.images);
        images.retain(|image| text.contains(&image.chip()));
        images
    }

    /// A new session: the numbers start again.
    pub(crate) fn reset(&mut self) {
        self.images.clear();
        self.last = 0;
        self.selected = None;
    }

    /// The images attached to the prompt being written, those whose chip is still in `text`.
    pub(crate) fn shown<'a>(&'a self, text: &'a str) -> impl Iterator<Item = &'a Image> + 'a {
        self.images
            .iter()
            .filter(move |image| text.contains(&image.chip()))
    }

    /// The image selected under the input, by its number.
    pub(crate) fn selected(&self) -> Option<&Image> {
        self.images.get(self.selected?)
    }

    pub(crate) fn is_selecting(&self) -> bool {
        self.selected.is_some()
    }

    /// ↓ from the input: selects the last image of `text`. False when it has none.
    pub(crate) fn select(&mut self, text: &str) -> bool {
        self.images.retain(|image| text.contains(&image.chip()));
        self.selected = self.images.len().checked_sub(1);
        self.selected.is_some()
    }

    /// → or ←: the next or the previous image, round.
    pub(crate) fn step(&mut self, forward: bool) {
        let count = self.images.len();
        if let Some(at) = self.selected.filter(|_| count > 0) {
            self.selected = Some(match forward {
                true => (at + 1) % count,
                false => (at + count - 1) % count,
            });
        }
    }

    /// ↓ or Esc: back to the input.
    pub(crate) fn leave(&mut self) {
        self.selected = None;
    }

    /// Removes the selected image and returns its chip; the selection moves to the one before,
    /// and ends with the last image.
    pub(crate) fn remove_selected(&mut self) -> Option<String> {
        let at = self.selected?;
        let image = self.images.remove(at);
        self.selected = match self.images.is_empty() {
            true => None,
            false => Some(at.saturating_sub(1).min(self.images.len() - 1)),
        };
        Some(image.chip())
    }
}

/// The MIME type of an image file by its extension.
fn mime_of(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// The image files `pasted` is made of, when it is nothing else: one path or several, bare, in
/// quotes, with `\ ` for spaces or as `file://` links. Relative paths are `cwd`'s. Anything else
/// (some text, a path that is not an image or does not exist) is not an image paste.
pub(crate) fn pasted_files(cwd: &Path, pasted: &str) -> Option<Vec<(PathBuf, &'static str)>> {
    let tokens = split(pasted.trim());
    if tokens.is_empty() {
        return None;
    }
    tokens
        .iter()
        .map(|token| {
            let path = cwd.join(file_path(token));
            let mime = mime_of(&path)?;
            path.is_file().then_some((path, mime))
        })
        .collect()
}

/// The words of `text`, as a shell would split them: on blanks, except in quotes or after `\`.
fn split(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(open), ch) if ch == open => quote = None,
            (Some('\''), ch) => word.push(ch),
            (_, '\\') => word.extend(chars.next()),
            (None, '\'' | '"') => {
                quote = Some(ch);
                started = true;
            }
            (None, ch) if ch.is_whitespace() => {
                if started || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (_, ch) => word.push(ch),
        }
    }
    if started || !word.is_empty() {
        words.push(word);
    }
    words
}

/// The path of a `file://` link, with its `%20`s; any other word is the path itself.
fn file_path(word: &str) -> PathBuf {
    let Some(link) = word.strip_prefix("file://") else {
        return PathBuf::from(word);
    };
    let link = link.strip_prefix("localhost").unwrap_or(link);
    let bytes = link.as_bytes();
    let mut path = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let decoded = (bytes[at] == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match decoded {
            Some(byte) => {
                path.push(byte);
                at += 3;
            }
            None => {
                path.push(bytes[at]);
                at += 1;
            }
        }
    }
    PathBuf::from(String::from_utf8_lossy(&path).into_owned())
}

/// Reads an image file.
///
/// # Errors
/// A message for the user: the file cannot be read.
pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let size = std::fs::metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    if size > MAX_BYTES as u64 {
        return Err(format!(
            "{}: {:.1} MB, over the {:.2} MB limit",
            path.display(),
            size as f64 / (1024.0 * 1024.0),
            MAX_BYTES as f64 / (1024.0 * 1024.0)
        ));
    }
    std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// The image on the clipboard, as a PNG.
///
/// # Errors
/// A message for the user: there is no image, or no tool to read the clipboard with.
pub(crate) fn clipboard_image() -> Result<Vec<u8>, String> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty());
    let (program, args): (&str, &[&str]) = if wayland {
        ("wl-paste", &["--no-newline", "--type", "image/png"])
    } else {
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        )
    };
    let data = capture(program, args).map_err(|error| match error {
        Capture::Missing => format!(
            "reading the clipboard needs `{program}`{}",
            if wayland { " (wl-clipboard)" } else { "" }
        ),
        Capture::Failed => "there is no image on the clipboard".to_owned(),
    })?;
    if data.starts_with(PNG_MAGIC) {
        Ok(data)
    } else {
        Err("there is no image on the clipboard".to_owned())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Capture {
    /// The program is not installed.
    Missing,
    /// It failed, was too slow or printed too much.
    Failed,
}

/// What `program` prints on its standard output, if it ends well within [`CLIPBOARD_TIMEOUT`].
fn capture(program: &str, args: &[&str]) -> Result<Vec<u8>, Capture> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child =
        tmrw_sandbox::MemoryCap::confined_std(tmrw_sandbox::ProcessClass::Helper, command)
            .spawn()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => Capture::Missing,
                _ => Capture::Failed,
            })?;
    let mut stdout = child.stdout.take().ok_or(Capture::Failed)?;
    // The pipe is read on its own thread, or a program that fills it would wait for us forever.
    let reader = std::thread::spawn(move || {
        let mut data = Vec::new();
        stdout
            .by_ref()
            .take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .map(|_| data)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < CLIPBOARD_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Capture::Failed);
            }
        }
    };
    let data = reader
        .join()
        .map_err(|_| Capture::Failed)?
        .map_err(|_| Capture::Failed)?;
    (status.success() && !data.is_empty())
        .then_some(data)
        .ok_or(Capture::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            std::fs::write(dir.path().join(file), b"x").unwrap();
        }
        dir
    }

    #[test]
    fn the_images_are_numbered_and_only_those_whose_chip_stays_go() {
        let mut attachments = Attachments::default();
        let first = attachments.add("image/png", vec![1]).unwrap().chip();
        let second = attachments.add("image/jpeg", vec![2]).unwrap().chip();
        assert_eq!(
            (first.as_str(), second.as_str()),
            ("[Image #1]", "[Image #2]")
        );

        let sent = attachments.take_in("look at [Image #2] please");

        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].chip(), "[Image #2]");
        assert!(
            attachments.take_in("[Image #1]").is_empty(),
            "the list was emptied"
        );
        let third = attachments.add("image/png", vec![3]).unwrap().chip();
        assert_eq!(third, "[Image #3]", "numbers go on within the session");
        attachments.reset();
        assert_eq!(
            attachments.add("image/png", vec![4]).unwrap().chip(),
            "[Image #1]"
        );
    }

    #[test]
    fn an_image_costs_its_scaled_pixels_over_750() {
        let mut png = PNG_MAGIC.to_vec();
        png.extend([0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        png.extend(200u32.to_be_bytes());
        png.extend(150u32.to_be_bytes());
        let mut attachments = Attachments::default();
        let image = attachments.add("image/png", png).unwrap();

        assert_eq!(image.tokens(), 40);
        assert!(image.describe().contains("200×150"), "{}", image.describe());
        assert_eq!(tokens_label(1590), "~1.6k tokens");
        let mut big = PNG_MAGIC.to_vec();
        big.extend([0; 8]);
        big.extend(4000u32.to_be_bytes());
        big.extend(3000u32.to_be_bytes());
        assert_eq!(attachments.add("image/png", big).unwrap().tokens(), 1534);
    }

    #[test]
    fn a_selected_image_is_removed_and_the_selection_moves_back() {
        let mut attachments = Attachments::default();
        for _ in 0..3 {
            attachments.add("image/png", vec![0]).unwrap();
        }
        let text = "[Image #1] [Image #2] [Image #3]";
        assert!(attachments.select(text));
        attachments.step(true);
        assert_eq!(attachments.selected().unwrap().chip(), "[Image #1]");
        attachments.step(true);

        assert_eq!(attachments.remove_selected().as_deref(), Some("[Image #2]"));
        assert_eq!(attachments.selected().unwrap().chip(), "[Image #1]");
        assert!(!Attachments::default().select(text), "nothing attached");
    }

    #[test]
    fn an_image_over_the_limit_is_refused() {
        let mut attachments = Attachments::default();

        let error = attachments
            .add("image/png", vec![0; MAX_BYTES + 1])
            .unwrap_err();

        assert!(error.contains("over the 3.75 MB limit"), "{error}");
        assert_eq!(attachments.last, 0);
    }

    #[test]
    fn a_pasted_path_is_an_image_when_the_file_exists() {
        let dir = dir_with(&["a.png", "b c.JPG", "notes.txt"]);
        let cwd = dir.path();
        let absolute = cwd.join("a.png");

        let one = pasted_files(cwd, &format!("{}\n", absolute.display())).unwrap();
        assert_eq!(one, [(absolute.clone(), "image/png")]);

        assert_eq!(
            pasted_files(cwd, "a.png").unwrap().len(),
            1,
            "relative to cwd"
        );
        let spaced = pasted_files(cwd, "'b c.JPG'").unwrap();
        assert_eq!(spaced, [(cwd.join("b c.JPG"), "image/jpeg")]);
        assert_eq!(pasted_files(cwd, r"b\ c.JPG a.png").unwrap().len(), 2);
        assert_eq!(
            pasted_files(cwd, &format!("file://{}/b%20c.JPG", cwd.display())).unwrap(),
            [(cwd.join("b c.JPG"), "image/jpeg")]
        );
    }

    #[test]
    fn a_paste_that_is_not_only_image_files_is_text() {
        let dir = dir_with(&["a.png", "notes.txt"]);
        let cwd = dir.path();

        assert_eq!(pasted_files(cwd, "hello"), None);
        assert_eq!(pasted_files(cwd, ""), None);
        assert_eq!(pasted_files(cwd, "notes.txt"), None, "not an image");
        assert_eq!(pasted_files(cwd, "missing.png"), None, "no such file");
        assert_eq!(pasted_files(cwd, "see a.png"), None, "text around the path");
        assert_eq!(pasted_files(cwd, "a.png notes.txt"), None);
    }

    #[test]
    fn words_are_split_like_a_shell_does() {
        assert_eq!(split(r#"a "b c" 'd e' f\ g"#), ["a", "b c", "d e", "f g"]);
        assert_eq!(split("  "), Vec::<String>::new());
        assert_eq!(split("''"), [""]);
        assert_eq!(split(r#"it's"#), ["its"], "an open quote runs to the end");
    }

    #[test]
    fn a_program_that_is_missing_or_fails_is_told_apart() {
        assert_eq!(capture("tmrw-no-such-program", &[]), Err(Capture::Missing));
        assert_eq!(capture("sh", &["-c", "exit 1"]), Err(Capture::Failed));
        assert_eq!(capture("sh", &["-c", "printf abc"]), Ok(b"abc".to_vec()));
        assert_eq!(
            capture("sh", &["-c", "true"]),
            Err(Capture::Failed),
            "nothing printed"
        );
    }

    #[test]
    fn a_program_that_is_too_slow_is_stopped() {
        let started = Instant::now();

        assert_eq!(capture("sleep", &["30"]), Err(Capture::Failed));

        assert!(started.elapsed() < Duration::from_secs(10));
    }
}

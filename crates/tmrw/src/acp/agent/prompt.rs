//! The content blocks of a `session/prompt`, read as the text and the images of a core prompt.

use serde_json::Value;
use tmrw_provider::ImageSource;

/// The most bytes of text one block of the client adds to the prompt: what comes from outside
/// is bounded, as the other third-party inputs are.
const MAX_BLOCK_BYTES: usize = 1024 * 1024;

/// What a client's prompt gives the core.
#[derive(Debug, Default, PartialEq)]
pub struct ClientPrompt {
    pub text: String,
    pub images: Vec<ImageSource>,
}

impl ClientPrompt {
    /// Reads `blocks`, the `prompt` array of the request. A block of a kind tmrw does not read is
    /// left out; an image too big or of a format no model takes is named in the text instead.
    pub fn read(blocks: &Value) -> Self {
        let mut prompt = Self::default();
        for block in blocks.as_array().map(Vec::as_slice).unwrap_or_default() {
            prompt.add(block);
        }
        prompt
    }

    fn add(&mut self, block: &Value) {
        match block["type"].as_str() {
            Some("text") => self.line(block["text"].as_str().unwrap_or_default()),
            Some("resource_link") => {
                let uri = block["uri"].as_str().unwrap_or_default();
                self.line(&format!(
                    "[{}]({uri})",
                    block["name"].as_str().unwrap_or(uri)
                ));
            }
            Some("resource") => {
                let uri = block["resource"]["uri"].as_str().unwrap_or_default();
                match block["resource"]["text"].as_str() {
                    Some(text) => self.line(&format!(
                        "<resource uri=\"{uri}\">\n{}\n</resource>",
                        bounded(text)
                    )),
                    None => self.line(&format!("[{uri}: binary content, not sent]")),
                }
            }
            Some("image") => self.image(block),
            _ => {}
        }
    }

    fn image(&mut self, block: &Value) {
        let media_type = block["mimeType"].as_str().unwrap_or_default();
        let data = block["data"].as_str().unwrap_or_default();
        match ImageSource::MEDIA_TYPES.contains(&media_type)
            && data.len() <= ImageSource::MAX_BASE64_BYTES
        {
            true => self.images.push(ImageSource::Base64 {
                media_type: media_type.to_owned(),
                data: data.to_owned(),
            }),
            false => self.line(&format!(
                "[image {media_type}: not sent, unreadable or too big]"
            )),
        }
    }

    fn line(&mut self, text: &str) {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(&bounded(text));
    }
}

fn bounded(text: &str) -> &str {
    let end = text
        .char_indices()
        .map(|(at, _)| at)
        .take_while(|at| *at <= MAX_BLOCK_BYTES)
        .last()
        .unwrap_or(0);
    match text.len() <= MAX_BLOCK_BYTES {
        true => text,
        false => &text[..end],
    }
}

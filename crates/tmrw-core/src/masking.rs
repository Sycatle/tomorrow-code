//! Masks the secrets of what tools return (#70), before the journal, the events and the model see
//! it: a known token, a JWT, a private key or the password of a URL keeps a readable start and
//! the rest becomes `…[masked]` (see [`SecretScanner`]).

use tmrw_policy::SecretScanner;
use tmrw_provider::{ResultBlock, ToolContent};

/// `content` with its secrets masked, and how many there were. Text without one is moved through
/// unchanged.
pub(crate) fn mask_content(content: ToolContent) -> (ToolContent, usize) {
    match content {
        ToolContent::Text(mut text) => {
            let masked = mask(&mut text);
            (ToolContent::Text(text), masked)
        }
        ToolContent::Blocks(mut blocks) => {
            let masked = blocks
                .iter_mut()
                .map(|block| match block {
                    ResultBlock::Text { text } => mask(text),
                    _ => 0,
                })
                .sum();
            (ToolContent::Blocks(blocks), masked)
        }
    }
}

/// Masks the secrets of `text` in place and returns how many there were.
pub(crate) fn mask(text: &mut String) -> usize {
    SecretScanner::shared().mask(text)
}

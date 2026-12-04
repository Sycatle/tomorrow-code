//! The catalogue of the words of the screen, in English and French, one module per part of it:
//! the footer, the permission dialogs, the agents' questions, the interruption, the review of a
//! turn and the welcome. Where Claude Code 2.1.330 says the same thing, the English text is its
//! own, with tmrw (or the model) in place of Claude; the tests of each module hold them side by
//! side. The story of the conversation keeps its words in `narration`.

pub(crate) mod commands;
pub(crate) mod footer;
pub(crate) mod interruption;
pub(crate) mod keys;
pub(crate) mod permission;
pub(crate) mod question;
pub(crate) mod review;
pub(crate) mod side;
pub(crate) mod welcome;

/// A text of Claude Code 2.1.330 as tmrw says it: `by` in place of `Claude`.
#[cfg(test)]
fn claude_code(text: &str, by: &str) -> String {
    text.replace("Claude", by)
}

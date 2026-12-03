//! The text of a chapter of a conversation (ADR 0018), for `Read` and `Grep` on `chapter:<n>`.
//!
//! The first chapter is the conversation as it began. Each `Chapter` edit of the journal ends the
//! chapter before it and opens the next, at the number of messages it follows; `ChapterAbandon`
//! takes the last boundary back, and the messages of that chapter belong to the one before it
//! again. The last chapter is the open one.

use std::fmt::Write as _;

use tmrw_provider::{ContentBlock, Recorded, Role};

use crate::{ContextEdit, JournaledEdit, JournaledMessage};

/// The text of chapter `n` (counted from 1) of the conversation `messages` make with the `edits`
/// made along the way, in the order they were made. `None` when it has no such chapter.
///
/// # Errors
/// An edit or a message of the journal that does not read.
pub fn chapter_text(
    messages: &[JournaledMessage],
    edits: &[JournaledEdit],
    n: u32,
) -> Result<Option<String>, String> {
    let mut bounds = Vec::new();
    for edit in edits {
        match serde_json::from_str::<ContextEdit>(&edit.json)
            .map_err(|err| format!("a context edit of the journal cannot be read: {err}"))?
        {
            ContextEdit::Chapter { .. } => bounds.push(edit.after_messages),
            ContextEdit::ChapterAbandon { .. } => {
                bounds.pop();
            }
            _ => {}
        }
    }
    let Some(at) = usize::try_from(n).ok().and_then(|n| n.checked_sub(1)) else {
        return Ok(None);
    };
    if at > bounds.len() {
        return Ok(None);
    }
    let start = at
        .checked_sub(1)
        .map_or(0, |before| bounds[before])
        .min(messages.len());
    let end = bounds
        .get(at)
        .copied()
        .unwrap_or(messages.len())
        .min(messages.len());
    let mut text = String::new();
    for row in &messages[start..end.max(start)] {
        let recorded = Recorded::parse(row.role, row.json.clone())
            .map_err(|err| format!("a message of the journal cannot be read: {err}"))?;
        let _ = writeln!(text, "[{}]", role(recorded.role()));
        for block in &recorded.message().content {
            if let Some(line) = render(block) {
                let _ = writeln!(text, "{line}");
            }
        }
        text.push('\n');
    }
    Ok(Some(text))
}

fn role(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::System => "system",
    }
}

/// A block as a line of text; the reasoning is not part of what was said.
fn render(block: &ContentBlock) -> Option<String> {
    match block {
        ContentBlock::Text { text, .. } => Some(text.clone()),
        ContentBlock::Thinking { .. } => None,
        ContentBlock::ToolUse { id, name, input }
        | ContentBlock::ServerToolUse { id, name, input } => {
            Some(format!("[call {id}: {name}({input})]"))
        }
        ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => Some(format!(
            "[result of {tool_use_id}{}]\n{}",
            if *is_error { ", failed" } else { "" },
            content.text()
        )),
        ContentBlock::WebSearchToolResult { tool_use_id, .. } => {
            Some(format!("[web search result of {tool_use_id}]"))
        }
        ContentBlock::AdvisorToolResult { tool_use_id, .. } => {
            Some(format!("[advice of {tool_use_id}]"))
        }
        ContentBlock::Image { .. } => Some("[image]".into()),
        // What a system message sets is the business of the request, not of what was said.
        ContentBlock::MessageOptions { .. }
        | ContentBlock::ToolAddition { .. }
        | ContentBlock::ToolRemoval { .. } => None,
        ContentBlock::Compaction { content } => content
            .as_ref()
            .map(|summary| format!("[summary of the provider]\n{summary}")),
    }
}

#[cfg(test)]
mod tests {
    use tmrw_provider::{Message, SharedMessage};

    use super::*;

    fn row(role: Role, text: &str) -> JournaledMessage {
        let message = Message {
            role,
            content: vec![ContentBlock::text(text)],
        };
        JournaledMessage {
            role,
            json: SharedMessage::new(&message).content_json().to_owned(),
        }
    }

    fn edit(after_messages: usize, edit: &ContextEdit) -> JournaledEdit {
        JournaledEdit {
            after_messages,
            json: serde_json::to_string(edit).expect("an edit"),
        }
    }

    fn opened() -> ContextEdit {
        ContextEdit::Chapter {
            summary: "s".into(),
            blocks: Vec::new(),
            tokens_before: 0,
            tokens_after: 0,
            decision: None,
        }
    }

    fn conversation() -> Vec<JournaledMessage> {
        vec![
            row(Role::User, "one"),
            row(Role::Assistant, "two"),
            row(Role::User, "three"),
            row(Role::Assistant, "four"),
        ]
    }

    #[test]
    fn a_chapter_runs_from_one_boundary_to_the_next() {
        let edits = [edit(2, &opened())];
        let first = chapter_text(&conversation(), &edits, 1).unwrap().unwrap();
        let second = chapter_text(&conversation(), &edits, 2).unwrap().unwrap();
        assert!(first.contains("one") && first.contains("two") && !first.contains("three"));
        assert!(second.contains("three") && second.contains("four") && !second.contains("two"));
        assert_eq!(chapter_text(&conversation(), &edits, 3), Ok(None));
        assert_eq!(chapter_text(&conversation(), &edits, 0), Ok(None));
    }

    #[test]
    fn without_a_chapter_the_conversation_is_the_first() {
        let all = chapter_text(&conversation(), &[], 1).unwrap().unwrap();
        assert!(all.contains("one") && all.contains("four"));
        assert_eq!(chapter_text(&conversation(), &[], 2), Ok(None));
    }

    #[test]
    fn an_abandoned_chapter_goes_back_to_the_one_before() {
        let edits = [
            edit(2, &opened()),
            edit(4, &ContextEdit::ChapterAbandon { chapter: 2 }),
        ];
        let first = chapter_text(&conversation(), &edits, 1).unwrap().unwrap();
        assert!(first.contains("one") && first.contains("four"));
        assert_eq!(chapter_text(&conversation(), &edits, 2), Ok(None));
    }

    #[test]
    fn a_result_shows_its_text_and_the_reasoning_is_left_out() {
        let message = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "a".into(),
                content: "ok".into(),
                is_error: true,
            }],
        };
        let rows = [JournaledMessage {
            role: Role::User,
            json: SharedMessage::new(&message).content_json().to_owned(),
        }];
        let text = chapter_text(&rows, &[], 1).unwrap().unwrap();
        assert!(text.contains("[result of a, failed]\nok"), "{text}");
    }
}

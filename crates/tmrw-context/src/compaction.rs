//! The texts of a compaction and of a masking (ADR 0007): the request that asks the model for a
//! structured summary, the message that resumes from it, and the stub that stands for a tool
//! output left in the journal.
//!
//! The summary has the sections of Claude Code's: the model thinks in `<analysis>` tags, which are
//! dropped, then writes `<summary>`.

const REQUEST: &str = "The conversation has grown too long to go on as it is. Stop working on the \
task and write a summary of it, from which you will resume with no other memory of what came \
before. Reply with text only: do not call any tool.

First think in <analysis> tags: go through the conversation in order and note the requests of the \
user, what you did about each, the decisions, the files, the errors, and what the user corrected. \
Then write the summary in <summary> tags, with these sections:

1. Primary Request and Intent: what the user asked for, in detail, changes of direction included.
2. Key Technical Concepts: the technologies, frameworks and conventions that matter.
3. Files and Code Sections: the files read, edited or created, why each matters, and the code that \
must survive word for word (signatures, the snippets of the edits).
4. Errors and fixes: each error met, how it was fixed, and what the user said about it.
5. Problem Solving: what is solved, and what is still being worked on.
6. All user messages: every user message that is not a tool result, in order, close to the \
user's words.
7. Pending Tasks: what was asked and is not done yet.
8. Current Work: exactly what was under way just before this summary, with the file names and \
the code involved.
9. Optional Next Step: the next step in line with the latest request, with a quote of the last \
exchange that shows where you stopped. Leave it out when the last task is finished.";

/// The request that follows the conversation, as a user message. `prompt` (`compact_prompt`)
/// replaces the default text of the request. The conversation before it is
/// the one the model already has: the request replays it, so that a warm cache serves it.
pub fn summary_request(
    prompt: Option<&str>,
    instructions: Option<&str>,
    keeps_recent_turns: bool,
) -> String {
    let mut text = prompt
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(REQUEST)
        .to_owned();
    if keeps_recent_turns {
        text.push_str(
            "\n\nThe most recent turns of the conversation stay as they are after your summary: \
             say in a line what they did, and summarize what came before them.",
        );
    }
    if let Some(instructions) = instructions.map(str::trim).filter(|text| !text.is_empty()) {
        text.push_str("\n\nAdditional instructions for this summary:\n");
        text.push_str(instructions);
    }
    text
}

/// What the last try asks besides, when the first summary did not fit the room of an answer.
const SHORTER: &str = "\n\nYour previous summary was cut short: it did not fit in one answer. \
Write it again, shorter: keep every section, give each a few lines, and quote code only where it \
must survive word for word.";

/// [`summary_request`] for the last try, after a summary that ran out of room: the same request,
/// asking for a shorter summary.
pub fn shorter_summary_request(
    prompt: Option<&str>,
    instructions: Option<&str>,
    keeps_recent_turns: bool,
) -> String {
    let mut text = summary_request(prompt, instructions, keeps_recent_turns);
    text.push_str(SHORTER);
    text
}

/// The summary a model wrote: its text, without the thinking that came with it, never empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary(String);

impl Summary {
    /// The summary in `reply`: what is inside `<summary>` tags, or the reply itself when the model
    /// left them out, the `<analysis>` removed either way. `None` when nothing is left.
    ///
    /// A reply that `cut_short` (the model ran out of tokens or asked for a tool) is a summary only
    /// once `</summary>` closes it: what stopped halfway would replace the conversation.
    pub fn from_reply(reply: &str, cut_short: bool) -> Option<Self> {
        if cut_short && !reply.contains("</summary>") {
            return None;
        }
        let without_analysis = match (reply.find("<analysis>"), reply.find("</analysis>")) {
            (Some(start), Some(end)) if start < end => {
                format!("{}{}", &reply[..start], &reply[end + "</analysis>".len()..])
            }
            _ => reply.to_owned(),
        };
        let inside = without_analysis
            .split_once("<summary>")
            .map(|(_, rest)| rest.split_once("</summary>").map_or(rest, |(text, _)| text));
        let text = inside.unwrap_or(&without_analysis).trim();
        (!text.is_empty()).then(|| Self(text.to_owned()))
    }

    pub fn text(&self) -> &str {
        &self.0
    }

    pub fn into_text(self) -> String {
        self.0
    }
}

/// The user message that opens the conversation after a compaction.
pub fn continuation(summary: &str) -> String {
    format!(
        "This session is being continued from a previous conversation that ran out of context. \
         The summary below covers the earlier part of the conversation.\n\n{summary}\n\n\
         Continue from where the conversation left off, without asking the user any further \
         question. Resume directly: do not acknowledge the summary, do not recap what was \
         happening, and do not preface your answer with a sentence like \"I'll continue\". Pick \
         up the last task as if the break had never happened."
    )
}

/// What stands for the output of a tool call whose result was dropped from the context. The model
/// has no way to read it back: the stub says so and tells it to run the tool again.
pub fn masked_output(tool: &str, id: &str, bytes: usize) -> String {
    format!(
        "[Output of {tool} (tool call {id}) masked to save context: {bytes} bytes. Run the tool \
         again if you need it.]"
    )
}

/// What stands for a `Read` output that a compaction drops because the file was read again or
/// changed later in the turns it keeps: the latest version is the one that stays.
pub fn superseded_output(id: &str, bytes: usize) -> String {
    format!(
        "[Output of Read (tool call {id}) removed at the compaction: {bytes} bytes, the file was \
         read again or changed later. Read it again if you need it.]"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_asks_for_the_nine_sections_and_no_tool() {
        let request = summary_request(None, None, false);
        for section in [
            "Primary Request and Intent",
            "Key Technical Concepts",
            "Files and Code Sections",
            "Errors and fixes",
            "Problem Solving",
            "All user messages",
            "Pending Tasks",
            "Current Work",
            "Optional Next Step",
        ] {
            assert!(request.contains(section), "{section}");
        }
        assert!(request.contains("do not call any tool"));
        assert!(!request.contains("stay as they are"));
        assert!(!request.contains("Additional instructions"));
    }

    #[test]
    fn the_request_tells_about_the_turns_kept_and_carries_the_instructions() {
        let request = summary_request(None, Some("  keep the Rust errors  "), true);
        assert!(request.contains("stay as they are after your summary"));
        assert!(
            request.ends_with("Additional instructions for this summary:\nkeep the Rust errors")
        );
        assert!(!summary_request(None, Some("  "), false).contains("Additional instructions"));
    }

    #[test]
    fn the_summary_is_what_the_tags_hold_without_the_analysis() {
        let reply = "<analysis>\nthinking <summary>not this</summary>\n</analysis>\n\
                     <summary>\n1. Primary Request and Intent:\n   fix it\n</summary>\nbye";
        let summary = Summary::from_reply(reply, false).unwrap();
        assert_eq!(summary.text(), "1. Primary Request and Intent:\n   fix it");
        assert_eq!(Summary::from_reply(reply, true), Some(summary));
    }

    #[test]
    fn a_reply_without_tags_is_the_summary_and_an_empty_one_is_none() {
        assert_eq!(
            Summary::from_reply("  plain  ", false).unwrap().text(),
            "plain"
        );
        assert_eq!(
            Summary::from_reply("<summary>unclosed", false)
                .unwrap()
                .text(),
            "unclosed"
        );
        assert!(Summary::from_reply("<analysis>only thoughts</analysis>", false).is_none());
        assert!(Summary::from_reply("<summary> </summary>", false).is_none());
        assert!(Summary::from_reply("", false).is_none());
    }

    #[test]
    fn a_reply_cut_short_is_not_a_summary_until_it_is_closed() {
        assert!(Summary::from_reply("<summary>cut off", true).is_none());
        assert!(Summary::from_reply("plain text", true).is_none());
        assert_eq!(
            Summary::from_reply("<summary>whole</summary>", true)
                .unwrap()
                .text(),
            "whole"
        );
    }

    #[test]
    fn the_continuation_holds_the_summary_between_its_two_paragraphs() {
        let text = continuation("the summary");
        assert!(text.starts_with("This session is being continued"));
        assert!(text.contains("\n\nthe summary\n\n"));
        assert!(text.contains("Pick up the last task"));
    }

    #[test]
    fn the_stub_names_the_tool_the_size_and_the_call() {
        let stub = masked_output("Bash", "toolu_1", 4096);
        assert!(stub.contains("Bash") && stub.contains("4096") && stub.contains("toolu_1"));
    }
}

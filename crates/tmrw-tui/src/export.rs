//! `/export` and `/copy`, as Claude Code 2.1.330 has them: the conversation as text, in its
//! format (`> ` before a prompt, `⏺ ` before an answer or a call, `  ⎿  ` before what a call
//! gave), to the clipboard or to a file; the last answer, or the one `n` before it, to the
//! clipboard.

use std::path::{Path, PathBuf};

use crate::conversation::{Conversation, Entry, ToolState};

/// The conversation as Claude Code exports it.
pub(crate) fn text(conversation: &Conversation) -> String {
    let mut out = String::new();
    for entry in conversation.entries() {
        let block = match entry {
            Entry::User(text) => indented("> ", text),
            Entry::Assistant(text) if !text.trim().is_empty() => indented("⏺ ", text.trim()),
            Entry::Tool(call) => {
                let head = format!("⏺ {}({})", call.name(), call.summary());
                match call.state() {
                    ToolState::Done(result) if !result.is_empty() => {
                        format!("{head}\n{}", indented("  ⎿  ", result))
                    }
                    ToolState::Failed(error) => format!("{head}\n{}", indented("  ⎿  ", error)),
                    ToolState::Denied(denial) => {
                        format!("{head}\n{}", indented("  ⎿  ", denial.reason()))
                    }
                    _ => head,
                }
            }
            Entry::Command { command, output } => {
                let head = format!("! {command}");
                match output {
                    Some(output) if !output.text.is_empty() => {
                        format!("{head}\n{}", indented("  ⎿  ", output.text.trim_end()))
                    }
                    _ => head,
                }
            }
            _ => continue,
        };
        out.push_str(&block);
        out.push_str("\n\n");
    }
    out.truncate(out.trim_end().len());
    out.push('\n');
    out
}

/// `text`, its first line after `first`, the others under it.
fn indented(first: &str, text: &str) -> String {
    let pad = " ".repeat(first.chars().count());
    text.lines()
        .enumerate()
        .map(|(at, line)| match at {
            0 => format!("{first}{line}"),
            _ if line.is_empty() => String::new(),
            _ => format!("{pad}{line}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The answer `back` answers before the last one (`/copy 2` is the one before it): `None` when
/// there are not that many.
pub(crate) fn answer(conversation: &Conversation, back: usize) -> Option<&str> {
    conversation
        .entries()
        .iter()
        .rev()
        .filter_map(|entry| match entry {
            Entry::Assistant(text) if !text.trim().is_empty() => Some(text.trim()),
            _ => None,
        })
        .nth(back.saturating_sub(1))
}

/// The file `/export` writes, in `cwd`: the name given (`.txt` added when it has no extension),
/// else the time and the first prompt, as Claude Code names it.
pub(crate) fn file(cwd: &Path, name: &str, conversation: &Conversation) -> PathBuf {
    let name = match name.trim() {
        "" => default_name(conversation),
        name if Path::new(name).extension().is_none() => format!("{name}.txt"),
        name => name.to_owned(),
    };
    cwd.join(name)
}

fn default_name(conversation: &Conversation) -> String {
    let stamp = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d-%H%M%S")
        .to_string();
    let first = conversation
        .entries()
        .iter()
        .find_map(|entry| match entry {
            Entry::User(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_default();
    let slug: String = first
        .chars()
        .map(|ch| match ch.is_alphanumeric() {
            true => ch.to_ascii_lowercase(),
            false => '-',
        })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(50)
        .collect();
    match slug.is_empty() {
        true => format!("{stamp}.txt"),
        false => format!("{stamp}-{slug}.txt"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_without_extension_gets_txt() {
        let conversation = Conversation::new("m");
        let path = file(Path::new("/p"), "notes", &conversation);
        assert_eq!(path, Path::new("/p/notes.txt"));
        assert!(
            file(Path::new("/p"), "", &conversation)
                .to_string_lossy()
                .ends_with(".txt")
        );
    }
}

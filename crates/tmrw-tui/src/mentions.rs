//! The files a prompt mentions with `@`: `@src/main.rs`, or `@"a file.rs"` for a name with spaces.
//! A mentioned file travels with the prompt, its content when it is text of a reasonable size and
//! a reference otherwise, so that the model need not spend a turn to read it.

use std::fs;
use std::io::Read;
use std::path::{Component, Path};

/// The largest file whose content is attached.
const MAX_INLINE: u64 = 100 * 1024;
/// How many files one prompt attaches.
const MAX_FILES: usize = 20;

/// What `@` followed by `path` looks like in the input.
pub(crate) fn token(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// The paths `text` mentions, each once, in order. An `@` counts at the start of a word only, so
/// an address (`me@host`) is not a mention. What follows is up to the next space, or between
/// quotes.
pub(crate) fn mentioned(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut previous_is_space = true;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if ch == '@' && previous_is_space {
            let rest = &text[at + 1..];
            let (path, length) = match rest.strip_prefix('"') {
                Some(quoted) => match quoted.split_once('"') {
                    Some((path, _)) if !path.contains('\n') => (path, path.len() + 2),
                    _ => ("", 0),
                },
                None => {
                    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                    (&rest[..end], end)
                }
            };
            if !path.is_empty() && !found.iter().any(|known| known == path) {
                found.push(path.to_owned());
            }
            // Skip what was read, so that an `@` inside a path is not a second mention.
            for _ in 0..rest[..length].chars().count() {
                chars.next();
            }
        }
        previous_is_space = ch.is_whitespace();
    }
    found
}

/// The block that goes after the prompt: the files it mentions that exist under `root`. `None`
/// when it mentions none. A mention that is no file (`@alice`) is left alone.
pub(crate) fn attachments(root: &Path, text: &str) -> Option<String> {
    let mut parts = Vec::new();
    for mention in mentioned(text) {
        let Some(found) = find(root, &mention) else {
            continue;
        };
        if parts.len() == MAX_FILES {
            parts.push(format!(
                "(more than {MAX_FILES} files are mentioned: the others are not attached)"
            ));
            break;
        }
        parts.push(found.render());
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "[tmrw] The user mentioned files with @:\n{}",
        parts.join("\n")
    ))
}

/// A mentioned file, read.
struct Found {
    path: String,
    body: Body,
}

enum Body {
    Text(String),
    /// Not attached, and why.
    Reference(String),
}

impl Found {
    fn render(&self) -> String {
        match &self.body {
            Body::Text(text) => format!(
                "<file path=\"{}\">\n{}{}</file>",
                self.path,
                text,
                if text.ends_with('\n') { "" } else { "\n" }
            ),
            Body::Reference(why) => {
                format!("<file path=\"{}\" attached=\"no\">{why}</file>", self.path)
            }
        }
    }
}

/// `mention` as a file or a directory under `root`. A trailing punctuation mark of the sentence is
/// not part of the name when the name with it does not exist.
fn find(root: &Path, mention: &str) -> Option<Found> {
    let trimmed = mention.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
    [mention, trimmed]
        .into_iter()
        .filter(|candidate| !candidate.is_empty())
        .find_map(|candidate| read(root, candidate))
}

fn read(root: &Path, path: &str) -> Option<Found> {
    let relative = Path::new(path);
    // A mention names a file of the project: never above it, never absolute.
    let inside = relative
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    if !inside {
        return None;
    }
    let full = root.join(relative);
    let metadata = fs::metadata(&full).ok()?;
    let path = path.to_owned();
    if metadata.is_dir() {
        return Some(Found {
            path,
            body: Body::Reference("a directory: list it with a tool if needed".into()),
        });
    }
    if !metadata.is_file() {
        return None;
    }
    if metadata.len() > MAX_INLINE {
        return Some(Found {
            path,
            body: Body::Reference(format!(
                "{} KiB, too large to attach: read what you need with the Read tool",
                metadata.len() / 1024
            )),
        });
    }
    let mut bytes = Vec::new();
    fs::File::open(&full)
        .and_then(|file| file.take(MAX_INLINE).read_to_end(&mut bytes))
        .ok()?;
    let body = match String::from_utf8(bytes) {
        Ok(text) => Body::Text(text),
        Err(_) => Body::Reference("binary, not attached".into()),
    };
    Some(Found { path, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mention_starts_a_word_and_runs_to_the_next_space_or_the_closing_quote() {
        assert_eq!(
            mentioned("look at @src/main.rs and @\"my file.md\", then @src/main.rs"),
            ["src/main.rs", "my file.md"]
        );
        assert_eq!(mentioned("mail me@host.com or @a/b.rs"), ["a/b.rs"]);
        assert_eq!(mentioned("@one\n@two"), ["one", "two"]);
        assert_eq!(mentioned("a lone @ and @\"unclosed"), Vec::<String>::new());
        assert_eq!(mentioned("é @ü.rs"), ["ü.rs"]);
    }

    #[test]
    fn the_token_quotes_a_name_with_spaces() {
        assert_eq!(token("a/b.rs"), "@a/b.rs");
        assert_eq!(token("my file.md"), "@\"my file.md\"");
        assert_eq!(mentioned(&token("my file.md")), ["my file.md"]);
    }

    #[test]
    fn a_text_file_is_attached_whole() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/a.rs"), "fn a() {}\n").unwrap();

        let block = attachments(dir.path(), "explain @src/a.rs.").unwrap();

        assert!(
            block.contains("<file path=\"src/a.rs\">\nfn a() {}\n</file>"),
            "{block}"
        );
    }

    #[test]
    fn big_binary_and_foreign_files_are_referenced_or_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("big.txt"), vec![b'x'; 200 * 1024]).unwrap();
        fs::write(dir.path().join("blob.bin"), [0xff, 0xfe, 0x00]).unwrap();
        fs::create_dir(dir.path().join("dir")).unwrap();

        let block = attachments(
            dir.path(),
            "@big.txt @blob.bin @dir @alice @../x @/etc/passwd",
        )
        .unwrap();

        assert!(
            block.contains("big.txt\" attached=\"no\">200 KiB"),
            "{block}"
        );
        assert!(
            block.contains("blob.bin\" attached=\"no\">binary"),
            "{block}"
        );
        assert!(
            block.contains("dir\" attached=\"no\">a directory"),
            "{block}"
        );
        assert!(!block.contains("alice") && !block.contains("passwd") && !block.contains("../x"));
        assert_eq!(attachments(dir.path(), "no mention, @alice"), None);
    }

    #[test]
    fn a_prompt_attaches_a_bounded_number_of_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut prompt = String::new();
        for n in 0..(MAX_FILES + 5) {
            fs::write(dir.path().join(format!("f{n}")), "x").unwrap();
            prompt.push_str(&format!("@f{n} "));
        }

        let block = attachments(dir.path(), &prompt).unwrap();

        assert_eq!(block.matches("<file path").count(), MAX_FILES);
        assert!(block.contains("more than 20 files"));
    }
}

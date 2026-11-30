//! Fuzzy matching of a short query against paths and labels: what the file list of `@`, the
//! command list and the selectors filter with.

/// A substring of the text beats any run of scattered letters.
const SUBSTRING: i32 = 4_000;
/// Inside the file name rather than the directories.
const IN_NAME: i32 = 1_000;
/// The file name starts with the query.
const NAME_STARTS: i32 = 500;
const SCATTERED: i32 = 1_000;
const ADJACENT: i32 = 15;
const AT_BOUNDARY: i32 = 10;

/// A query, lowercased once. It matches a text that holds its letters in order; the text is given
/// lowercased too (see [`lower`]), so that a list lowers each of its entries once, not once per
/// keystroke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    text: String,
}

/// `text` as a [`Query`] and [`Query::score`] read it.
pub(crate) fn lower(text: &str) -> String {
    text.to_lowercase()
}

impl Query {
    pub fn new(text: &str) -> Self {
        Self { text: lower(text) }
    }

    /// How well `lower` matches, the higher the better; `None` when it does not match. An empty
    /// query matches everything equally. The text between the last `/` and the end is the name.
    pub fn score(&self, lower: &str) -> Option<i32> {
        let query = self.text.as_str();
        if query.is_empty() {
            return Some(0);
        }
        let name = lower.rfind('/').map_or(0, |slash| slash + 1);
        if let Some(at) = lower.find(query) {
            let mut score = SUBSTRING;
            if at >= name {
                score += IN_NAME - (at - name).min(200) as i32;
                if at == name {
                    score += NAME_STARTS;
                }
            } else {
                score -= at.min(200) as i32;
            }
            return Some(score);
        }
        scattered(lower.as_bytes(), query.as_bytes())
    }
}

/// The letters of `query` found in order in `text`, the first of each as early as possible.
/// Letters that follow each other and letters that start a word count for more, a long span for
/// less.
fn scattered(text: &[u8], query: &[u8]) -> Option<i32> {
    let mut from = 0;
    let mut first = None;
    let mut previous: Option<usize> = None;
    let mut bonus = 0;
    for letter in query {
        let at = from + text.get(from..)?.iter().position(|byte| byte == letter)?;
        if previous.is_some_and(|previous| previous + 1 == at) {
            bonus += ADJACENT;
        }
        if at == 0 || matches!(text[at - 1], b'/' | b'.' | b'_' | b'-' | b' ') {
            bonus += AT_BOUNDARY;
        }
        first.get_or_insert(at);
        previous = Some(at);
        from = at + 1;
    }
    let span = previous? - first?;
    Some(SCATTERED + bonus - span.min(900) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(query: &str, text: &str) -> Option<i32> {
        Query::new(query).score(&lower(text))
    }

    #[test]
    fn the_letters_must_all_be_there_in_order() {
        assert!(score("mrs", "src/main.rs").is_some());
        assert!(score("srm", "src/main.rs").is_some());
        assert_eq!(score("zz", "src/main.rs"), None);
        assert_eq!(score("sm", "main/src.rs"), None, "no m after the s");
    }

    #[test]
    fn case_does_not_matter_and_an_empty_query_matches_everything() {
        assert!(score("README", "docs/readme.md").is_some());
        assert_eq!(score("", "anything"), Some(0));
    }

    #[test]
    fn a_substring_beats_scattered_letters_and_the_name_beats_the_directories() {
        let name = score("main", "crates/x/src/main.rs").unwrap();
        let directory = score("main", "main/x/src/lib.rs").unwrap();
        let scattered = score("main", "m/a/i/n/x.rs").unwrap();
        assert!(name > directory, "{name} {directory}");
        assert!(directory > scattered, "{directory} {scattered}");
        assert!(score("main", "src/main.rs") > score("main", "src/domain.rs"));
    }

    #[test]
    fn letters_at_the_start_of_words_and_close_together_rank_higher() {
        let tight = score("cfg", "src/cfg_load.rs").unwrap();
        let loose = score("cfg", "src/c_something_f_other_g.rs").unwrap();
        assert!(tight > loose, "{tight} {loose}");
    }

    #[test]
    fn non_ascii_text_never_breaks_a_match() {
        assert!(score("é", "docs/café.md").is_some());
        assert!(score("cé", "docs/café.md").is_some());
        assert_eq!(score("ü", "docs/cafe.md"), None);
    }
}

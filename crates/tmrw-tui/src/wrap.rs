//! Cuts text into rows of at most `width` terminal cells.

use std::ops::Range;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The rows of one line, cut at a space when there is one in reach and anywhere otherwise.
/// Indentation is kept, and the space a row is cut at goes.
pub fn words(line: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![line.to_owned()];
    }
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut row_width = 0;
    // Where the row can be cut: the byte of its last space that follows some text.
    let mut cut = None;
    let mut has_text = false;
    for ch in line.chars() {
        let cells = ch.width().unwrap_or(0);
        if row_width + cells > width {
            // A space that does not fit is where the row ends.
            if ch == ' ' && has_text {
                rows.push(std::mem::take(&mut row));
                row_width = 0;
                has_text = false;
                cut = None;
                continue;
            }
            match cut.take() {
                Some(at) => {
                    let rest = row[at + 1..].to_owned();
                    row.truncate(at);
                    rows.push(std::mem::replace(&mut row, rest));
                    row_width = row.width();
                }
                None => {
                    rows.push(std::mem::take(&mut row));
                    row_width = 0;
                    has_text = false;
                }
            }
        }
        if ch == ' ' && has_text {
            cut = Some(row.len());
        } else if ch != ' ' {
            has_text = true;
        }
        row.push(ch);
        row_width += cells;
    }
    rows.push(row);
    rows
}

/// The rows of one line as ranges of character indices, cut at the width and nowhere else, so
/// that a cursor position maps to a row. An empty line has one empty row; a line that fills its
/// last row has an empty one after it, where the cursor at the end goes.
pub fn chunks(line: &str, width: usize) -> Vec<Range<usize>> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut start = 0;
    let mut row_width = 0;
    let mut count = 0;
    for (at, ch) in line.chars().enumerate() {
        let cells = ch.width().unwrap_or(0);
        if row_width + cells > width {
            rows.push(start..at);
            start = at;
            row_width = 0;
        }
        row_width += cells;
        count = at + 1;
    }
    rows.push(start..count);
    if row_width == width {
        rows.push(count..count);
    }
    rows
}

/// `text` cut to `width` cells, ending in `…` when something was left out.
pub fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cells = ch.width().unwrap_or(0);
        if used + cells + 1 > width {
            break;
        }
        out.push(ch);
        used += cells;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_break_at_spaces_and_keep_the_indentation() {
        assert_eq!(words("one two three", 7), ["one two", "three"]);
        assert_eq!(
            words("    indented code here", 12),
            ["    indented", "code here"]
        );
        assert_eq!(words("short", 80), ["short"]);
        assert_eq!(words("", 10), [""]);
    }

    #[test]
    fn a_word_longer_than_the_row_is_cut_where_it_overflows() {
        assert_eq!(words("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(words("ab cdefghij", 4), ["ab", "cdef", "ghij"]);
    }

    #[test]
    fn wide_characters_count_for_two_cells() {
        assert_eq!(words("日本語です", 4), ["日本", "語で", "す"]);
    }

    #[test]
    fn chunks_map_characters_to_rows() {
        assert_eq!(chunks("abcdef", 4), [0..4, 4..6]);
        assert_eq!(chunks("", 4), vec![0..0]);
        assert_eq!(
            chunks("abcd", 4),
            [0..4, 4..4],
            "the cursor at the end has a cell"
        );
    }

    #[test]
    fn truncation_ends_in_an_ellipsis_within_the_width() {
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("日本語", 4), "日…");
    }
}

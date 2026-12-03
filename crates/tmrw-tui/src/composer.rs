//! The text being typed: several lines and a cursor, edited by character.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composer {
    lines: Vec<String>,
    row: usize,
    /// In characters, never past the end of the line.
    col: usize,
}

impl Default for Composer {
    fn default() -> Self {
        Self {
            lines: vec![String::new()],
            row: 0,
            col: 0,
        }
    }
}

impl Composer {
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// The cursor: line and column, in characters.
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    /// The one character the input holds, if it holds only that.
    pub fn single(&self) -> Option<char> {
        let [line] = self.lines.as_slice() else {
            return None;
        };
        let mut chars = line.chars();
        chars.next().filter(|_| chars.next().is_none())
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    /// Returns the text and starts over.
    pub fn take(&mut self) -> String {
        let text = self.text();
        *self = Self::default();
        text
    }

    pub fn insert(&mut self, ch: char) {
        let at = self.byte_at(self.col);
        self.lines[self.row].insert(at, ch);
        self.col += 1;
    }

    /// Inserts pasted text, its line breaks included. A tab becomes spaces: a terminal draws it
    /// wider than one cell.
    pub fn paste(&mut self, text: &str) {
        let mut clean = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    chars.next_if_eq(&'\n');
                    clean.push('\n');
                }
                '\n' => clean.push('\n'),
                '\t' => clean.push_str("    "),
                ch if ch.is_control() => {}
                ch => clean.push(ch),
            }
        }
        let mut parts = clean.split('\n');
        let first = parts.next().unwrap_or_default();
        let at = self.byte_at(self.col);
        let tail = self.lines[self.row].split_off(at);
        self.lines[self.row].push_str(first);
        self.col += first.chars().count();
        let rest: Vec<&str> = parts.collect();
        let Some((last, middle)) = rest.split_last() else {
            self.lines[self.row].push_str(&tail);
            return;
        };
        let added = middle
            .iter()
            .map(|line| (*line).to_owned())
            .chain(std::iter::once(format!("{last}{tail}")));
        self.lines.splice(self.row + 1..self.row + 1, added);
        self.row += rest.len();
        self.col = last.chars().count();
    }

    pub fn newline(&mut self) {
        let at = self.byte_at(self.col);
        let rest = self.lines[self.row].split_off(at);
        self.row += 1;
        self.lines.insert(self.row, rest);
        self.col = 0;
    }

    /// When the line ends with a backslash, swaps it for a line break and says so: the way to
    /// type a new line on a terminal that sends the same key for Enter and Shift+Enter.
    pub fn continue_line(&mut self) -> bool {
        let at_end = self.row == self.lines.len() - 1 && self.col == self.len(self.row);
        if !at_end || !self.lines[self.row].ends_with('\\') {
            return false;
        }
        self.lines[self.row].pop();
        self.newline();
        true
    }

    pub fn backspace(&mut self) {
        if self.col > 0 {
            let at = self.byte_at(self.col - 1);
            self.lines[self.row].remove(at);
            self.col -= 1;
        } else if self.row > 0 {
            let line = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.len(self.row);
            self.lines[self.row].push_str(&line);
        }
    }

    pub fn delete(&mut self) {
        if self.col < self.len(self.row) {
            let at = self.byte_at(self.col);
            self.lines[self.row].remove(at);
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
        }
    }

    pub fn left(&mut self) {
        if self.col > 0 {
            self.col -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.len(self.row);
        }
    }

    pub fn right(&mut self) {
        if self.col < self.len(self.row) {
            self.col += 1;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        }
    }

    pub fn up(&mut self) {
        if self.row > 0 {
            self.row -= 1;
            self.col = self.col.min(self.len(self.row));
        }
    }

    pub fn down(&mut self) {
        if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = self.col.min(self.len(self.row));
        }
    }

    /// The line of the cursor, up to the cursor.
    pub fn before_cursor(&self) -> &str {
        &self.lines[self.row][..self.byte_at(self.col)]
    }

    /// The line of the cursor, from the cursor on.
    pub fn after_cursor(&self) -> &str {
        &self.lines[self.row][self.byte_at(self.col)..]
    }

    /// Swaps the `count` characters before the cursor for `text`, which holds no line break.
    pub fn replace_before(&mut self, count: usize, text: &str) {
        let count = count.min(self.col);
        let from = self.byte_at(self.col - count);
        let to = self.byte_at(self.col);
        self.lines[self.row].replace_range(from..to, text);
        self.col = self.col - count + text.chars().count();
    }

    /// Ctrl+K: cuts what follows the cursor on its line.
    pub fn kill_to_end(&mut self) {
        let from = self.byte_at(self.col);
        self.lines[self.row].truncate(from);
    }

    /// Removes the first `text` found on a line, with one blank after it, and keeps the cursor
    /// on the character it was on.
    pub fn remove(&mut self, text: &str) {
        let Some((row, at)) = self
            .lines
            .iter()
            .enumerate()
            .find_map(|(row, line)| line.find(text).map(|at| (row, at)))
        else {
            return;
        };
        let line = &mut self.lines[row];
        let end = at + text.len();
        let end = end + usize::from(line[end..].starts_with(' '));
        let (from, removed) = (line[..at].chars().count(), line[at..end].chars().count());
        line.replace_range(at..end, "");
        if row == self.row && self.col > from {
            self.col = from.max(self.col.saturating_sub(removed));
        }
    }

    /// The cursor as a position in [`Composer::text`], in characters.
    pub(crate) fn offset(&self) -> usize {
        self.lines[..self.row]
            .iter()
            .map(|line| line.chars().count() + 1)
            .sum::<usize>()
            + self.col
    }

    /// Replaces the whole text with `text` and puts the cursor at `offset` characters into it.
    pub(crate) fn set_text(&mut self, text: &str, offset: usize) {
        self.lines = text.split('\n').map(str::to_owned).collect();
        self.row = 0;
        self.col = 0;
        self.place(offset);
    }

    /// Puts the cursor at `offset` characters into the text, or at its end.
    pub(crate) fn place(&mut self, offset: usize) {
        let mut left = offset;
        for (row, line) in self.lines.iter().enumerate() {
            let len = line.chars().count();
            if left <= len || row + 1 == self.lines.len() {
                self.row = row;
                self.col = left.min(len);
                return;
            }
            left -= len + 1;
        }
    }

    pub fn line_start(&mut self) {
        self.col = 0;
    }

    pub fn line_end(&mut self) {
        self.col = self.len(self.row);
    }

    fn len(&self, row: usize) -> usize {
        self.lines[row].chars().count()
    }

    fn byte_at(&self, col: usize) -> usize {
        let line = &self.lines[self.row];
        line.char_indices()
            .nth(col)
            .map_or(line.len(), |(at, _)| at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Composer {
        let mut composer = Composer::default();
        composer.paste(text);
        composer
    }

    #[test]
    fn typing_inserts_at_the_cursor_by_character() {
        let mut composer = typed("héllo");
        composer.left();
        composer.left();
        composer.insert('X');

        assert_eq!(composer.text(), "hélXlo");
        assert_eq!(composer.cursor(), (0, 4));
    }

    #[test]
    fn a_newline_splits_the_line_and_backspace_joins_it_back() {
        let mut composer = typed("abcd");
        composer.left();
        composer.left();
        composer.newline();
        assert_eq!(composer.lines(), ["ab", "cd"]);
        assert_eq!(composer.cursor(), (1, 0));

        composer.backspace();
        assert_eq!(composer.lines(), ["abcd"]);
        assert_eq!(composer.cursor(), (0, 2));
    }

    #[test]
    fn delete_removes_the_next_character_or_joins_the_next_line() {
        let mut composer = typed("ab\ncd");
        composer.up();
        composer.line_end();
        composer.delete();
        assert_eq!(composer.lines(), ["abcd"]);
        composer.line_start();
        composer.delete();
        assert_eq!(composer.text(), "bcd");
    }

    #[test]
    fn the_cursor_moves_across_lines_and_keeps_to_the_shorter_one() {
        let mut composer = typed("long line\nab\nlonger line");
        composer.up();
        assert_eq!(composer.cursor(), (1, 2));
        composer.up();
        composer.line_end();
        composer.down();
        assert_eq!(composer.cursor(), (1, 2));
        composer.right();
        assert_eq!(
            composer.cursor(),
            (2, 0),
            "past the end goes to the next line"
        );
        composer.left();
        assert_eq!(composer.cursor(), (1, 2));
    }

    #[test]
    fn a_paste_keeps_its_lines_and_drops_control_characters() {
        let composer = typed("one\r\ntwo\tx\u{1b}[31m");

        assert_eq!(composer.lines(), ["one", "two    x[31m"]);
    }

    #[test]
    fn a_paste_in_the_middle_splits_the_line_around_the_cursor() {
        let mut composer = typed("abcd");
        composer.left();
        composer.left();

        composer.paste("X\nY\nZ");

        assert_eq!(composer.lines(), ["abX", "Y", "Zcd"]);
        assert_eq!(composer.cursor(), (2, 1));

        composer.paste("é");
        assert_eq!(composer.lines(), ["abX", "Y", "Zécd"]);
        assert_eq!(composer.cursor(), (2, 2));
    }

    #[test]
    fn a_large_paste_is_not_quadratic() {
        let started = std::time::Instant::now();
        let composer = typed(&"line of text\n".repeat(20_000));

        assert_eq!(composer.lines().len(), 20_001);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn a_trailing_backslash_continues_on_a_new_line() {
        let mut composer = typed("first\\");
        assert!(composer.continue_line());
        assert_eq!(composer.lines(), ["first", ""]);
        assert!(!composer.continue_line());
    }

    #[test]
    fn the_text_around_the_cursor_can_be_read_and_the_text_before_it_replaced() {
        let mut composer = typed("look at @sr and more");
        for _ in 0..9 {
            composer.left();
        }
        assert_eq!(composer.before_cursor(), "look at @sr");
        assert_eq!(composer.after_cursor(), " and more");

        composer.replace_before(3, "@src/é.rs");

        assert_eq!(composer.text(), "look at @src/é.rs and more");
        assert_eq!(composer.cursor(), (0, 17));
        assert_eq!(composer.before_cursor(), "look at @src/é.rs");
    }

    #[test]
    fn taking_the_text_empties_the_composer() {
        let mut composer = typed("a\nb");
        assert_eq!(composer.take(), "a\nb");
        assert!(composer.is_empty());
        assert_eq!(composer.cursor(), (0, 0));
    }
}

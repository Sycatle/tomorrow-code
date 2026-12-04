//! The text the mouse selects in the conversation, and what of it goes to the clipboard: the
//! words as written, without the gutter, the margins or the cuts of the wrapping.

use std::ops::Range;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;
use unicode_width::UnicodeWidthChar;

/// Two clicks closer than this, on the same cell, make a double click.
const MULTI_CLICK: Duration = Duration::from_millis(400);

/// The marks the screen draws before a line and that are no part of its text.
const MARKS: [&str; 3] = ["⏺ ", "⎿  ", "› "];

/// A cell of the conversation: its line from the top of the whole conversation, so that a
/// selection stays on its text while the view scrolls, and its column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub line: usize,
    pub col: usize,
}

/// Where the last frame drew the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drawn {
    pub area: Rect,
    /// The line of the conversation on the first row of `area`.
    pub first: usize,
    pub total: usize,
}

impl Drawn {
    /// The cell under the screen position `x`, `y`, held inside the conversation; `None` when the
    /// conversation is empty.
    pub fn point(&self, x: u16, y: u16) -> Option<Point> {
        if self.total == 0 || self.area.height == 0 {
            return None;
        }
        let row = usize::from(y.saturating_sub(self.area.y)).min(usize::from(self.area.height) - 1);
        Some(Point {
            line: (self.first + row).min(self.total - 1),
            col: usize::from(x.saturating_sub(self.area.x)),
        })
    }

    /// Whether the screen position is over the conversation.
    pub fn covers(&self, x: u16, y: u16) -> bool {
        self.area.contains(ratatui::layout::Position { x, y })
    }
}

/// What a press of the button selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Cell,
    Word,
    Line,
}

#[derive(Debug, Clone)]
pub struct Selection {
    anchor: Point,
    head: Point,
    unit: Unit,
    /// The button is down: the selection follows the mouse.
    held: bool,
}

impl Selection {
    /// The first and last cells, in reading order; the last one is selected too.
    pub fn bounds(&self) -> (Point, Point) {
        match self.anchor <= self.head {
            true => (self.anchor, self.head),
            false => (self.head, self.anchor),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.unit == Unit::Cell && self.anchor == self.head
    }

    /// The columns of `line` the selection covers, if any; the end runs past the text when the
    /// selection goes on to the next line.
    pub fn columns(&self, line: usize) -> Option<Range<usize>> {
        let (start, end) = self.bounds();
        if line < start.line || line > end.line {
            return None;
        }
        let from = if line == start.line { start.col } else { 0 };
        let to = if line == end.line {
            end.col + 1
        } else {
            usize::MAX
        };
        Some(from..to)
    }
}

/// The selection and the clicks that make it.
#[derive(Debug, Default)]
pub struct Selector {
    selection: Option<Selection>,
    last_click: Option<(Instant, Point, u8)>,
}

impl Selector {
    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    pub fn clear(&mut self) -> bool {
        self.selection.take().is_some()
    }

    /// The button goes down on `point`, whose line reads `row`: one click starts a selection,
    /// two select the word, three the line.
    pub fn press(&mut self, point: Point, row: &str, now: Instant) {
        let clicks = match self.last_click {
            Some((at, last, clicks)) if last == point && now - at < MULTI_CLICK => clicks % 3 + 1,
            _ => 1,
        };
        self.last_click = Some((now, point, clicks));
        let (anchor, head, unit) = match clicks {
            2 => {
                let word = word(row, point.col);
                (
                    Point {
                        col: word.start,
                        ..point
                    },
                    Point {
                        col: word.end.saturating_sub(1).max(word.start),
                        ..point
                    },
                    Unit::Word,
                )
            }
            3 => (
                Point { col: 0, ..point },
                Point {
                    col: usize::MAX / 2,
                    ..point
                },
                Unit::Line,
            ),
            _ => (point, point, Unit::Cell),
        };
        self.selection = Some(Selection {
            anchor,
            head,
            unit,
            held: true,
        });
    }

    /// The mouse moves to `point` with the button down.
    pub fn drag(&mut self, point: Point) {
        if let Some(selection) = self.selection.as_mut().filter(|selection| selection.held) {
            selection.head = match selection.unit {
                Unit::Line => Point {
                    col: usize::MAX / 2,
                    ..point
                },
                _ => point,
            };
            if selection.unit == Unit::Word {
                selection.unit = Unit::Cell;
            }
        }
    }

    /// The button comes up: the selection to copy, if it holds any text. An empty one goes.
    pub fn release(&mut self) -> Option<&Selection> {
        let selection = self.selection.as_mut()?;
        selection.held = false;
        if selection.is_empty() {
            self.selection = None;
        }
        self.selection.as_ref()
    }
}

/// The columns of the word at `col` in `row`: the run of non-blank characters around it, or the
/// cell itself on a blank.
fn word(row: &str, col: usize) -> Range<usize> {
    let cells = cells(row);
    let blank = |at: usize| cells.get(at).is_none_or(|(ch, _)| ch.is_whitespace());
    let at = cells
        .iter()
        .position(|(_, start)| *start >= col)
        .unwrap_or(cells.len());
    let at = match cells.get(at) {
        Some((_, start)) if *start > col && at > 0 => at - 1,
        _ => at,
    };
    if blank(at) {
        return col..col + 1;
    }
    let mut from = at;
    while from > 0 && !blank(from - 1) {
        from -= 1;
    }
    let mut to = at;
    while !blank(to + 1) && to + 1 < cells.len() {
        to += 1;
    }
    let end = cells[to].1 + cells[to].0.width().unwrap_or(1);
    cells[from].1..end
}

/// Each character of `row` with the column it starts at.
fn cells(row: &str) -> Vec<(char, usize)> {
    let mut col = 0;
    row.chars()
        .map(|ch| {
            let at = col;
            col += ch.width().unwrap_or(0);
            (ch, at)
        })
        .collect()
}

/// The part of `row` between the columns `range`.
fn slice(row: &str, range: Range<usize>) -> String {
    cells(row)
        .into_iter()
        .filter(|(_, at)| range.contains(at))
        .map(|(ch, _)| ch)
        .collect()
}

fn width(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
}

/// `row` with its marks turned to blanks: what is left is indentation and text.
fn unmarked(row: &str) -> String {
    let lead = row.len() - row.trim_start().len();
    let rest = &row[lead..];
    match MARKS.iter().find(|mark| rest.starts_with(**mark)) {
        Some(mark) => {
            let text = &rest[mark.len()..];
            // A prompt carries the time it was sent at the right edge.
            let text = match text.trim_end().rsplit_once("  ") {
                Some((said, time)) if *mark == "› " && is_time(time.trim_start()) => said,
                _ => text,
            };
            format!("{}{}", " ".repeat(lead + width(mark)), text)
        }
        None => row.to_owned(),
    }
}

/// `20:09`.
fn is_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    matches!(bytes.len(), 4 | 5)
        && bytes[bytes.len() - 3] == b':'
        && text
            .chars()
            .filter(|ch| *ch != ':')
            .all(|ch| ch.is_ascii_digit())
}

fn indent(row: &str) -> usize {
    width(row) - width(row.trim_start())
}

/// The column the text of a row starts at, after its indentation and a list mark.
fn text_start(row: &str) -> usize {
    let rest = row.trim_start();
    let mark = ["• ", "- ", "* "]
        .iter()
        .find(|mark| rest.starts_with(**mark))
        .map_or_else(
            || {
                let digits = rest.chars().take_while(char::is_ascii_digit).count();
                match digits > 0 && rest[digits..].starts_with(". ") {
                    true => digits + 2,
                    false => 0,
                }
            },
            |mark| width(mark),
        );
    indent(row) + mark
}

/// The text of the selection over `rows`, the lines it covers as the screen shows them at
/// `width` columns: the marks and the common margin go, and a line the wrapping cut is whole
/// again.
pub fn text(selection: &Selection, rows: &[String], width_: usize) -> String {
    let rows: Vec<String> = rows.iter().map(|row| unmarked(row)).collect();
    let (start, _) = selection.bounds();
    // A row continues the one above when the wrapping cut it there: it starts where the text of
    // the row above starts, and its first word did not fit on that row.
    let continues = |at: usize| -> Option<&'static str> {
        let (above, row) = (rows[at - 1].trim_end(), rows[at].as_str());
        if above.is_empty() || row.trim().is_empty() || indent(row) != text_start(above) {
            return None;
        }
        let word = width(row.trim_start().split(' ').next().unwrap_or(""));
        if width(above) >= width_ {
            Some("")
        } else if width(above) + 1 + word > width_ {
            Some(" ")
        } else {
            None
        }
    };
    let mut lines: Vec<(Option<usize>, String)> = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        let columns = selection.columns(start.line + at).unwrap_or(0..0);
        let part = slice(row, columns.clone());
        let joint = match at {
            0 => None,
            _ => continues(at),
        };
        match (joint, lines.last_mut()) {
            (Some(joint), Some((_, line))) => {
                line.truncate(line.trim_end().len());
                line.push_str(joint);
                line.push_str(part.trim_start());
            }
            _ => {
                // A line the selection takes past its indentation has no margin to lose.
                let margin = match columns.start {
                    0 => Some(indent(row)),
                    _ => None,
                };
                lines.push((margin, part));
            }
        }
    }
    let margin = lines
        .iter()
        .filter(|(_, line)| !line.trim().is_empty())
        .filter_map(|(margin, _)| *margin)
        .min()
        .unwrap_or(0);
    lines
        .into_iter()
        .map(|(own, line)| {
            let cut = own.map_or(0, |own| own.min(margin));
            let line: String = line.chars().skip(cut).collect();
            line.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim_matches('\n')
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(anchor: (usize, usize), head: (usize, usize)) -> Selection {
        Selection {
            anchor: Point {
                line: anchor.0,
                col: anchor.1,
            },
            head: Point {
                line: head.0,
                col: head.1,
            },
            unit: Unit::Cell,
            held: false,
        }
    }

    #[test]
    fn the_copy_mends_the_wrapping_and_drops_the_gutter() {
        let rows: Vec<String> = [
            "⏺ Le snapshot prenait deux fois le",
            "  verrou de la Vue.",
            "",
            "  • web.rs calcule les périodes",
            "    avant",
        ]
        .map(String::from)
        .to_vec();
        let copied = text(&selection((0, 0), (4, 80)), &rows, 35);
        assert_eq!(
            copied,
            "Le snapshot prenait deux fois le verrou de la Vue.\n\n• web.rs calcule les périodes avant"
        );
    }

    #[test]
    fn a_prompt_loses_its_time_and_the_lines_under_it_their_margin() {
        let rows: Vec<String> = ["› renomme x                20:23", "", "  Fait."]
            .map(String::from)
            .to_vec();
        assert_eq!(
            text(&selection((0, 2), (2, 80)), &rows, 40),
            "renomme x\n\nFait."
        );
    }

    #[test]
    fn a_short_line_keeps_its_end() {
        let rows: Vec<String> = ["  un", "  deux"].map(String::from).to_vec();
        assert_eq!(text(&selection((0, 0), (1, 80)), &rows, 40), "un\ndeux");
    }

    #[test]
    fn a_double_click_takes_the_word() {
        assert_eq!(word("  le verrou de", 5), 5..11);
        let mut selector = Selector::default();
        let now = Instant::now();
        let at = Point { line: 3, col: 6 };
        selector.press(at, "  le verrou de", now);
        selector.press(at, "  le verrou de", now);
        let chosen = selector.release().unwrap();
        assert_eq!(chosen.columns(3), Some(5..11));
    }
}

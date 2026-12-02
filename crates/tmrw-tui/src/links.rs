//! Clickable paths (OSC 8). ratatui writes no escape sequence in a cell: the view notes where the
//! paths of the frame sit, and once the frame is drawn they are written over it again, the same
//! cells inside a link. The lists keep their room from frame to frame: a frame allocates nothing.

use std::io::{self, Write};
use std::ops::Range;
use std::sync::Arc;

use ratatui::backend::Backend;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;

/// A path that a line of an entry shows: the row in the entry, the columns in the row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Link {
    row: usize,
    column: u16,
    width: u16,
    path: Arc<str>,
}

impl Link {
    pub(crate) fn new(row: usize, column: usize, width: usize, path: &str) -> Option<Self> {
        let column = u16::try_from(column).ok()?;
        let width = u16::try_from(width).ok().filter(|width| *width > 0)?;
        Some(Self {
            row,
            column,
            width,
            path: Arc::from(path),
        })
    }

    pub(crate) fn row(&self) -> usize {
        self.row
    }
}

/// A link on the screen.
#[derive(Debug)]
struct Spot {
    x: u16,
    y: u16,
    width: u16,
    path: Arc<str>,
}

/// A link of the drawn frame, with the cells it covers there.
#[derive(Debug)]
struct Placed {
    x: u16,
    y: u16,
    path: Arc<str>,
    /// Its cells in [`Hyperlinks::cells`].
    cells: Range<usize>,
}

/// The links of the frame: noted while it is drawn, then placed with their cells once it is.
#[derive(Debug, Default)]
pub(crate) struct Hyperlinks {
    spots: Vec<Spot>,
    placed: Vec<Placed>,
    cells: Vec<Cell>,
}

impl Hyperlinks {
    /// A new frame begins: the links of the last one are gone.
    pub(crate) fn begin_frame(&mut self) {
        self.spots.clear();
        self.placed.clear();
        self.cells.clear();
    }

    /// `link` shows on row `y` of the screen, its row starting at column `x`, cut at `right`.
    pub(crate) fn mark(&mut self, x: u16, y: u16, right: u16, link: &Link) {
        let x = x.saturating_add(link.column);
        let width = link.width.min(right.saturating_sub(x));
        if width > 0 {
            self.spots.push(Spot {
                x,
                y,
                width,
                path: Arc::clone(&link.path),
            });
        }
    }

    /// What was drawn over `area` after the links were noted (a list under the input) hides
    /// those under it.
    pub(crate) fn hide(&mut self, area: Rect) {
        self.spots.retain(|spot| {
            !(spot.y >= area.y
                && spot.y < area.bottom()
                && spot.x < area.right()
                && spot.x + spot.width > area.x)
        });
    }

    /// The frame is drawn: each link noted is placed with its cells as `frame` shows them,
    /// style and tint included. Only placed links are written.
    pub(crate) fn capture(&mut self, frame: &Buffer) {
        for spot in &self.spots {
            let first = self.cells.len();
            for x in spot.x..spot.x + spot.width {
                if let Some(cell) = frame.cell((x, spot.y)) {
                    self.cells.push(cell.clone());
                }
            }
            if self.cells.len() > first {
                self.placed.push(Placed {
                    x: spot.x,
                    y: spot.y,
                    path: Arc::clone(&spot.path),
                    cells: first..self.cells.len(),
                });
            }
        }
    }

    /// Writes the links over the drawn frame, the paths from `cwd`, and puts the cursor back.
    ///
    /// # Errors
    /// The terminal cannot be written to.
    pub(crate) fn write<B: Backend + Write>(&self, out: &mut B, cwd: &str) -> io::Result<()>
    where
        io::Error: From<B::Error>,
    {
        if self.placed.is_empty() {
            return Ok(());
        }
        // DECSC: the cursor of the input stays where the frame put it.
        out.write_all(b"\x1b7")?;
        for spot in &self.placed {
            out.write_all(b"\x1b]8;;file://")?;
            if !spot.path.starts_with('/') {
                encode(out, cwd.trim_end_matches('/'))?;
                out.write_all(b"/")?;
            }
            encode(out, &spot.path)?;
            out.write_all(b"\x1b\\")?;
            let cells = &self.cells[spot.cells.clone()];
            out.draw((spot.x..).zip(cells).map(|(x, cell)| (x, spot.y, cell)))?;
            out.write_all(b"\x1b]8;;\x1b\\")?;
        }
        out.write_all(b"\x1b8")?;
        Write::flush(out)
    }

    #[cfg(test)]
    pub(crate) fn paths(&self) -> Vec<(u16, u16, &str)> {
        self.spots
            .iter()
            .map(|spot| (spot.x, spot.y, &*spot.path))
            .collect()
    }
}

/// `path` as a URI writes it: the bytes that are not plain stay percent-encoded.
fn encode(out: &mut impl Write, path: &str) -> io::Result<()> {
    for &byte in path.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.write_all(&[byte])?;
            }
            _ => write!(out, "%{byte:02X}")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use ratatui::backend::CrosstermBackend;
    use ratatui::style::{Color, Style};

    use super::*;

    #[test]
    fn a_link_is_written_around_the_cells_it_covers_and_the_cursor_comes_back() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 2));
        buffer.set_string(4, 1, "a b.rs", Style::new().bg(Color::Blue));
        let mut links = Hyperlinks::default();
        links.mark(2, 1, 20, &Link::new(0, 2, 6, "src/a b.rs").unwrap());
        links.capture(&buffer);
        let mut bytes = Vec::new();

        links
            .write(&mut CrosstermBackend::new(&mut bytes), "/work/")
            .unwrap();

        let written = String::from_utf8(bytes).unwrap();
        let open = written
            .find("\x1b]8;;file:///work/src/a%20b.rs\x1b\\")
            .unwrap();
        let close = written.rfind("\x1b]8;;\x1b\\").unwrap();
        assert!(
            written.starts_with("\x1b7") && written.ends_with("\x1b8"),
            "{written:?}"
        );
        assert!(written[open..close].contains("a b.rs"), "{written:?}");
    }

    #[test]
    fn a_link_cut_by_the_edge_or_hidden_by_a_list_is_not_written_past_it() {
        let link = Link::new(0, 5, 10, "/abs/x.rs").unwrap();
        let mut links = Hyperlinks::default();

        links.mark(0, 0, 8, &link);
        links.mark(0, 3, 80, &link);
        links.hide(Rect::new(0, 3, 80, 1));

        assert_eq!(links.paths(), [(5, 0, "/abs/x.rs")]);
        assert_eq!(links.spots[0].width, 3);
    }
}

//! Which part of the conversation the screen shows.

/// The window on the conversation. It follows the end until the user scrolls up; then it stays
/// on the same lines while the conversation grows below.
#[derive(Debug, Default)]
pub struct Viewport {
    /// How many lines the window is above the end.
    above_end: usize,
    total: usize,
    height: usize,
}

impl Viewport {
    pub fn is_following(&self) -> bool {
        self.above_end == 0
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.above_end = (self.above_end + lines).min(self.max_above());
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.above_end = self.above_end.saturating_sub(lines);
    }

    /// A page is the height of the window, less two lines of context.
    pub fn page_up(&mut self) {
        self.scroll_up(self.height.saturating_sub(2).max(1));
    }

    pub fn page_down(&mut self) {
        self.scroll_down(self.height.saturating_sub(2).max(1));
    }

    pub fn follow(&mut self) {
        self.above_end = 0;
    }

    /// Places the window on a conversation of `total` lines shown on `height` rows, and returns
    /// the first line to show.
    pub fn fit(&mut self, total: usize, height: usize) -> usize {
        if self.above_end > 0 && total > self.total {
            self.above_end += total - self.total;
        }
        self.total = total;
        self.height = height;
        self.above_end = self.above_end.min(self.max_above());
        total.saturating_sub(height + self.above_end)
    }

    /// Moves the window on a conversation of `total` lines shown on `height` rows so that the
    /// `len` lines from `start` show, the least it can.
    pub fn reveal(&mut self, start: usize, len: usize, total: usize, height: usize) {
        self.total = total;
        self.height = height;
        let first = total.saturating_sub(height + self.above_end);
        let end = (start + len).min(total);
        if start < first {
            self.above_end = total.saturating_sub(height + start);
        } else if end > first + height {
            self.above_end = total - end;
        }
        self.above_end = self.above_end.min(self.max_above());
    }

    fn max_above(&self) -> usize {
        self.total.saturating_sub(self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_shows_the_end_until_the_user_scrolls() {
        let mut viewport = Viewport::default();
        assert_eq!(viewport.fit(100, 10), 90);
        assert!(viewport.is_following());

        viewport.scroll_up(5);
        assert_eq!(viewport.fit(100, 10), 85);
        assert!(!viewport.is_following());
    }

    #[test]
    fn it_stays_on_the_same_lines_while_the_conversation_grows() {
        let mut viewport = Viewport::default();
        viewport.fit(100, 10);
        viewport.scroll_up(20);
        let first = viewport.fit(100, 10);

        assert_eq!(viewport.fit(130, 10), first);
    }

    #[test]
    fn it_cannot_go_past_either_end() {
        let mut viewport = Viewport::default();
        viewport.fit(25, 10);
        viewport.scroll_up(1_000);
        assert_eq!(viewport.fit(25, 10), 0);
        viewport.scroll_down(1_000);
        assert_eq!(viewport.fit(25, 10), 15);
        assert!(viewport.is_following());
    }

    #[test]
    fn a_short_conversation_starts_at_the_top() {
        let mut viewport = Viewport::default();
        assert_eq!(viewport.fit(3, 10), 0);
        viewport.scroll_up(5);
        assert_eq!(viewport.fit(3, 10), 0);
    }

    #[test]
    fn a_page_is_the_window_less_two_lines() {
        let mut viewport = Viewport::default();
        viewport.fit(100, 10);
        viewport.page_up();
        assert_eq!(viewport.fit(100, 10), 82);
        viewport.page_down();
        assert_eq!(viewport.fit(100, 10), 90);
    }

    #[test]
    fn reveal_moves_the_least_to_show_the_lines() {
        let mut viewport = Viewport::default();
        assert_eq!(viewport.fit(100, 10), 90);
        viewport.reveal(20, 3, 100, 10);
        assert_eq!(viewport.fit(100, 10), 20, "up to the first line");
        viewport.reveal(28, 4, 100, 10);
        assert_eq!(viewport.fit(100, 10), 22, "down to the last line");
        viewport.reveal(25, 2, 100, 10);
        assert_eq!(viewport.fit(100, 10), 22, "already shown");
    }
}

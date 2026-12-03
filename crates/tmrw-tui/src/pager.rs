//! A text that fills the screen and scrolls: what `/diff` shows.

#[derive(Debug)]
pub struct Pager {
    title: String,
    lines: Vec<String>,
    /// The first line shown.
    top: usize,
    /// Rows the text had at the last frame.
    height: usize,
}

impl Pager {
    pub fn new(title: impl Into<String>, text: &str) -> Self {
        Self {
            title: title.into(),
            lines: text.lines().map(str::to_owned).collect(),
            top: 0,
            height: 0,
        }
    }

    /// Puts the text of the pager in its place, scrolled to its end.
    pub fn replace(&mut self, title: impl Into<String>, text: &str) {
        self.title = title.into();
        self.lines = text.lines().map(str::to_owned).collect();
        self.top = usize::MAX;
    }

    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.top = self.top.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.top = (self.top + lines).min(self.last_top());
    }

    /// A page is the height of the screen, less two lines of context.
    pub fn page_up(&mut self) {
        self.scroll_up(self.page());
    }

    pub fn page_down(&mut self) {
        self.scroll_down(self.page());
    }

    /// The lines that fit `height` rows.
    pub fn fit(&mut self, height: usize) -> &[String] {
        self.height = height;
        self.top = self.top.min(self.last_top());
        let end = (self.top + height).min(self.lines.len());
        &self.lines[self.top..end]
    }

    fn page(&self) -> usize {
        self.height.saturating_sub(2).max(1)
    }

    fn last_top(&self) -> usize {
        self.lines.len().saturating_sub(self.height.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(count: usize) -> Pager {
        let text: Vec<String> = (0..count).map(|n| format!("line {n}")).collect();
        Pager::new("t", &text.join("\n"))
    }

    #[test]
    fn it_starts_at_the_top_and_stops_at_the_end() {
        let mut pager = numbered(30);
        assert_eq!(pager.fit(10)[0], "line 0");

        pager.scroll_down(1_000);
        let shown = pager.fit(10);
        assert_eq!(shown.len(), 10);
        assert_eq!(shown[9], "line 29");

        pager.scroll_up(1_000);
        assert_eq!(pager.fit(10)[0], "line 0");
    }

    #[test]
    fn a_page_is_the_screen_less_two_lines() {
        let mut pager = numbered(100);
        pager.fit(10);

        pager.page_down();
        assert_eq!(pager.fit(10)[0], "line 8");
        pager.page_up();
        assert_eq!(pager.fit(10)[0], "line 0");
    }

    #[test]
    fn a_short_text_does_not_scroll() {
        let mut pager = numbered(3);
        pager.fit(10);
        pager.scroll_down(5);
        assert_eq!(pager.fit(10).len(), 3);
        assert_eq!(pager.fit(0).len(), 0);
    }
}

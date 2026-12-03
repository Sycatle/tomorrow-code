//! The review of the last turn that changed files, over the conversation: its files on the left,
//! the hunks of the file chosen on the right, each kept or taken back. `/diff`, or `d` in Ctrl+O,
//! opens it; what it shows comes from the core ([`tmrw_core::Event::Review`]).

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use tmrw_config::Lang;
use tmrw_core::{ReviewedFile, TurnReview};

use crate::app::Action;
use crate::narration;
use crate::theme::Theme;
use crate::view::clean;
use crate::wrap;

/// The widest the column of the files gets.
const FILES_MAX: usize = 40;
/// The narrowest.
const FILES_MIN: usize = 16;

/// The review and its cursor: a file, and a hunk of it.
#[derive(Debug)]
pub(crate) struct Review {
    review: TurnReview,
    /// The snapshot of the turn reviewed; the last turn that changed files when `None`.
    snapshot: Option<String>,
    file: usize,
    hunk: usize,
}

/// What a key in the review asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    Nothing,
    Close,
    /// Take back the hunk of `path` that starts at `hunk` on the side of the snapshot, or the
    /// whole file.
    Revert {
        path: String,
        hunk: Option<u32>,
    },
    /// Write to the agent about the place under the cursor: what the input starts with.
    Comment(String),
}

impl Review {
    /// The review of the turn of `snapshot`, or of the last turn that changed files.
    pub(crate) fn new(review: TurnReview, snapshot: Option<String>) -> Self {
        Self {
            review,
            snapshot,
            file: 0,
            hunk: 0,
        }
    }

    /// Whether a later turn changed files since the one reviewed, as the core told.
    pub(crate) fn earlier(&self) -> bool {
        self.review.earlier()
    }

    /// The snapshot of the turn reviewed: what a revert names.
    pub(crate) fn snapshot(&self) -> Option<&str> {
        self.snapshot.as_deref()
    }

    /// The review after a change: the cursor stays on its file, as near its hunk as it can.
    pub(crate) fn update(&mut self, review: TurnReview) {
        let path = self.current().map(|file| file.path().to_owned());
        self.review = review;
        self.file = path
            .and_then(|path| {
                self.review
                    .files()
                    .iter()
                    .position(|file| file.path() == path)
            })
            .unwrap_or(0);
        let hunks = self.current().map_or(0, |file| file.hunks().len());
        self.hunk = self.hunk.min(hunks.saturating_sub(1));
    }

    fn current(&self) -> Option<&ReviewedFile> {
        self.review.files().get(self.file)
    }

    /// What `action` does in the review.
    pub(crate) fn handle(&mut self, action: &Action) -> Asked {
        let files = self.review.files().len();
        let hunks = self.current().map_or(0, |file| file.hunks().len());
        match action {
            Action::Up | Action::Insert('k') => self.hunk = self.hunk.saturating_sub(1),
            Action::Down | Action::Insert('j') => {
                self.hunk = (self.hunk + 1).min(hunks.saturating_sub(1));
            }
            Action::Complete if files > 0 => {
                self.file = (self.file + 1) % files;
                self.hunk = 0;
            }
            Action::Insert('u') => return self.revert(false),
            Action::Insert('U') => return self.revert(true),
            Action::Insert('c') => {
                if let Some(file) = self.current() {
                    let line = file
                        .hunks()
                        .get(self.hunk)
                        .map_or(1, |hunk| hunk.hunk().new_start().max(1));
                    return Asked::Comment(format!("{}:{line} ", file.path()));
                }
            }
            Action::Interrupt | Action::Insert('q') => return Asked::Close,
            _ => {}
        }
        Asked::Nothing
    }

    fn revert(&self, whole: bool) -> Asked {
        let Some(file) = self.current() else {
            return Asked::Nothing;
        };
        if whole {
            return match file.undone() {
                true => Asked::Nothing,
                false => Asked::Revert {
                    path: file.path().to_owned(),
                    hunk: None,
                },
            };
        }
        match file.hunks().get(self.hunk) {
            Some(hunk) if !hunk.undone() => Asked::Revert {
                path: file.path().to_owned(),
                hunk: Some(hunk.hunk().old_start()),
            },
            _ => Asked::Nothing,
        }
    }

    /// The rows of the review in `width` × `height`: a title, the two columns, the keys.
    pub(crate) fn rows(
        &self,
        width: usize,
        height: usize,
        theme: &Theme,
        lang: Lang,
    ) -> Vec<Line<'static>> {
        let dim = Style::new().fg(theme.dim);
        let review = &self.review;
        let mut title = vec![
            Span::styled(
                narration::review_title(lang, self.review.earlier()).to_owned(),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · {}", narration::files(lang, review.files().len())),
                dim,
            ),
            Span::styled(format!(" +{}", review.added()), Style::new().fg(theme.ok)),
            Span::styled(
                format!(" −{}", review.removed()),
                Style::new().fg(theme.error),
            ),
        ];
        if review.undone() > 0 {
            title.push(Span::styled(
                format!(" · {}", narration::undone_count(lang, review.undone())),
                dim,
            ));
        }
        let mut rows = vec![Line::from(title)];
        let body = height.saturating_sub(2);
        let left = (width / 4).clamp(FILES_MIN, FILES_MAX).min(width);
        let right = width.saturating_sub(left + 3);
        let files_column = self.files_column(left, body, theme);
        let hunks_column = self.hunks_column(right, body, theme, lang);
        for at in 0..body {
            let mut spans = files_column.get(at).cloned().unwrap_or_default();
            spans.push(Span::styled(" │ ", dim));
            spans.extend(hunks_column.get(at).cloned().unwrap_or_default());
            rows.push(Line::from(spans));
        }
        rows.push(Line::from(Span::styled(
            wrap::truncate(narration::turn_review_keys(lang), width),
            dim,
        )));
        rows
    }

    /// One row per file, the chosen one tinted, each padded to `width`.
    fn files_column(&self, width: usize, height: usize, theme: &Theme) -> Vec<Vec<Span<'static>>> {
        let files = self.review.files();
        let start = self.file.saturating_sub(height.saturating_sub(1));
        files
            .iter()
            .enumerate()
            .skip(start)
            .take(height)
            .map(|(at, file)| {
                let counts = format!(" +{} −{}", file.added(), file.removed());
                let room = width.saturating_sub(counts.chars().count());
                let name = wrap::truncate(&clean(file.path()), room);
                let pad = width.saturating_sub(name.chars().count() + counts.chars().count());
                let mut base = Style::new();
                if file.undone() {
                    base = base.fg(theme.dim).add_modifier(Modifier::CROSSED_OUT);
                }
                if at == self.file {
                    base = base.bg(theme.selection);
                }
                vec![
                    Span::styled(name, base),
                    Span::styled(" ".repeat(pad), base),
                    Span::styled(format!(" +{}", file.added()), base.fg(theme.ok)),
                    Span::styled(format!(" −{}", file.removed()), base.fg(theme.error)),
                ]
            })
            .collect()
    }

    /// The hunks of the chosen file: a header with what became of it, then its lines; a hunk
    /// taken back shows its first changed line only. Starts so that the chosen hunk shows.
    fn hunks_column(
        &self,
        width: usize,
        height: usize,
        theme: &Theme,
        lang: Lang,
    ) -> Vec<Vec<Span<'static>>> {
        let Some(file) = self.current() else {
            return Vec::new();
        };
        let dim = Style::new().fg(theme.dim);
        let mut rows = Vec::new();
        let mut chosen = 0;
        for (at, reviewed) in file.hunks().iter().enumerate() {
            let hunk = reviewed.hunk();
            if at == self.hunk {
                chosen = rows.len();
            }
            let header = format!(
                "@@ -{},{} +{},{} @@",
                hunk.old_start(),
                hunk.old_lines(),
                hunk.new_start(),
                hunk.new_lines()
            );
            let (state, state_style) = match reviewed.undone() {
                true => (narration::undone(lang), Style::new().fg(theme.error)),
                false => (narration::kept(lang), Style::new().fg(theme.ok)),
            };
            let header = wrap::truncate(&header, width.saturating_sub(state.chars().count() + 1));
            let pad = width.saturating_sub(header.chars().count() + state.chars().count());
            let mut tint = Style::new();
            if at == self.hunk {
                tint = tint.bg(theme.selection);
            }
            rows.push(vec![
                Span::styled(header, tint.fg(theme.accent)),
                Span::styled(" ".repeat(pad), tint),
                Span::styled(state.to_owned(), tint.patch(state_style)),
            ]);
            let lines = hunk.lines().iter();
            if reviewed.undone() {
                let first = lines
                    .clone()
                    .find(|line| line.starts_with(['+', '-']))
                    .or(hunk.lines().first());
                if let Some(line) = first {
                    rows.push(vec![Span::styled(wrap::truncate(&clean(line), width), dim)]);
                }
                continue;
            }
            for line in lines {
                let style = match line.as_bytes().first() {
                    Some(b'+') => Style::new().fg(theme.ok),
                    Some(b'-') => Style::new().fg(theme.error),
                    _ => Style::new(),
                };
                rows.push(vec![Span::styled(
                    wrap::truncate(&clean(line), width),
                    style,
                )]);
            }
        }
        let start = match chosen + 1 > height {
            true => chosen,
            false => 0,
        };
        rows.into_iter().skip(start).take(height).collect()
    }
}

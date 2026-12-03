//! The vim mode of the input (`/vim`, `editorMode: "vim"` of Claude Code): Escape leaves the
//! insert mode for the normal mode, where the letters move, delete, yank and paste; `v` selects.
//! What the normal mode does not use (Enter, the arrows, the control keys) works as without it.

use crate::app::Action;
use crate::composer::Composer;

/// The mode of the input, as the status line's JSON and the indicator under the input name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VimMode {
    Insert,
    Normal,
    Visual,
}

impl VimMode {
    /// `INSERT`, `NORMAL`, `VISUAL`: the `vim.mode` of the status line's JSON.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Normal => "NORMAL",
            Self::Visual => "VISUAL",
        }
    }

    /// `-- INSERT --` under the input; nothing in the normal mode, as in Claude Code.
    pub(crate) fn indicator(self) -> Option<String> {
        (self != Self::Normal).then(|| format!("-- {} --", self.name()))
    }
}

/// An operator waiting for its motion: `d`, `c`, `y`, or the `g` of `gg`, the `r` of `rx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    Delete,
    Change,
    Yank,
    G,
    Replace,
}

/// The state of the vim mode of one input.
#[derive(Debug)]
pub(crate) struct Vim {
    mode: VimMode,
    pending: Option<Pending>,
    count: Option<usize>,
    /// Where `v` started the selection.
    anchor: usize,
    /// What `d`, `c` and `y` took last, and whether it was whole lines.
    register: (String, bool),
    /// The text and cursor before each change, for `u`.
    undo: Vec<(String, usize)>,
}

impl Default for Vim {
    fn default() -> Self {
        Self {
            mode: VimMode::Insert,
            pending: None,
            count: None,
            anchor: 0,
            register: (String::new(), false),
            undo: Vec::new(),
        }
    }
}

/// How many changes `u` goes back.
const UNDO_DEPTH: usize = 100;

impl Vim {
    pub(crate) fn mode(&self) -> VimMode {
        self.mode
    }

    /// The input was sent or emptied: the next one starts typing.
    pub(crate) fn reset(&mut self) {
        self.mode = VimMode::Insert;
        self.pending = None;
        self.count = None;
        self.undo.clear();
    }

    /// Acts on `action` when the mode gives it a meaning; `false` lets it through.
    pub(crate) fn key(&mut self, action: &Action, composer: &mut Composer) -> bool {
        match (self.mode, action) {
            (VimMode::Insert, Action::Interrupt) => {
                self.mode = VimMode::Normal;
                let (_, col) = composer.cursor();
                if col > 0 {
                    composer.left();
                }
                true
            }
            (VimMode::Insert, _) => false,
            (VimMode::Visual, Action::Interrupt) => {
                self.mode = VimMode::Normal;
                true
            }
            (VimMode::Normal, Action::Interrupt) if self.pending.is_some() => {
                self.pending = None;
                self.count = None;
                true
            }
            (_, Action::Insert(ch)) => {
                self.letter(*ch, composer);
                true
            }
            _ => false,
        }
    }

    /// The selection of the visual mode, in characters of the text, the end excluded.
    pub(crate) fn selection(&self, composer: &Composer) -> Option<(usize, usize)> {
        (self.mode == VimMode::Visual).then(|| {
            let at = composer.offset();
            (self.anchor.min(at), self.anchor.max(at) + 1)
        })
    }

    fn letter(&mut self, ch: char, composer: &mut Composer) {
        let text: Vec<char> = composer.text().chars().collect();
        let at = composer.offset();
        if self.pending == Some(Pending::Replace) {
            self.pending = None;
            if text.get(at).is_some_and(|c| *c != '\n') {
                self.save(composer);
                let mut next = text;
                next[at] = ch;
                composer.set_text(&next.iter().collect::<String>(), at);
            }
            return;
        }
        if let Some(digit) = ch.to_digit(10)
            && (digit > 0 || self.count.is_some())
        {
            self.count = Some(self.count.unwrap_or(0) * 10 + digit as usize);
            return;
        }
        let count = self.count.take().unwrap_or(1).max(1);
        if self.pending == Some(Pending::G) {
            self.pending = None;
            if ch == 'g' {
                composer.place(0);
            }
            return;
        }
        // `dd`, `cc`, `yy`: whole lines.
        if let Some(op) = self.pending
            && matches!(
                (op, ch),
                (Pending::Delete, 'd') | (Pending::Change, 'c') | (Pending::Yank, 'y')
            )
        {
            self.pending = None;
            let (start, end) = lines_around(&text, at, count);
            self.operate(op, composer, &text, start, end, true);
            return;
        }
        if let Some(target) = motion(&text, at, ch, count) {
            match (self.mode, self.pending.take()) {
                (VimMode::Visual, _) | (_, None) => composer.place(clamp_normal(&text, target)),
                (_, Some(op)) => {
                    let (start, end) = match ch {
                        // `e` and `$` take the character they land on.
                        'e' | '$' => (at.min(target), at.max(target) + 1),
                        // `cw` changes to the end of the word, as vim does.
                        'w' if op == Pending::Change => {
                            let end = motion(&text, at, 'e', count).unwrap_or(at);
                            (at, end + 1)
                        }
                        _ => (at.min(target), at.max(target)),
                    };
                    let end = end.min(text.len());
                    self.operate(op, composer, &text, start, end, false);
                }
            }
            return;
        }
        if self.mode == VimMode::Visual {
            let start = self.anchor.min(at);
            let end = (self.anchor.max(at) + 1).min(text.len());
            let op = match ch {
                'd' | 'x' => Some(Pending::Delete),
                'c' | 's' => Some(Pending::Change),
                'y' => Some(Pending::Yank),
                _ => None,
            };
            if let Some(op) = op {
                self.mode = VimMode::Normal;
                self.operate(op, composer, &text, start, end, false);
            }
            return;
        }
        self.pending = None;
        match ch {
            'd' => self.pending = Some(Pending::Delete),
            'c' => self.pending = Some(Pending::Change),
            'y' => self.pending = Some(Pending::Yank),
            'g' => self.pending = Some(Pending::G),
            'r' => self.pending = Some(Pending::Replace),
            'i' => self.mode = VimMode::Insert,
            'a' => {
                if text.get(at).is_some_and(|c| *c != '\n') {
                    composer.place(at + 1);
                }
                self.mode = VimMode::Insert;
            }
            'I' => {
                composer.place(first_blank(&text, line_start(&text, at)));
                self.mode = VimMode::Insert;
            }
            'A' => {
                composer.place(line_end(&text, at));
                self.mode = VimMode::Insert;
            }
            'o' | 'O' => {
                self.save(composer);
                let place = match ch {
                    'o' => line_end(&text, at),
                    _ => line_start(&text, at),
                };
                let mut next = text;
                next.insert(place, '\n');
                let cursor = if ch == 'o' { place + 1 } else { place };
                composer.set_text(&next.iter().collect::<String>(), cursor);
                self.mode = VimMode::Insert;
            }
            'x' => {
                let end = (at + count).min(line_end(&text, at));
                if at < end {
                    self.operate(Pending::Delete, composer, &text, at, end, false);
                }
            }
            'X' => {
                let start = at.saturating_sub(count).max(line_start(&text, at));
                if start < at {
                    self.operate(Pending::Delete, composer, &text, start, at, false);
                }
            }
            's' => {
                let end = (at + count).min(line_end(&text, at));
                self.operate(Pending::Change, composer, &text, at, end, false);
            }
            'D' | 'C' => {
                let op = if ch == 'D' {
                    Pending::Delete
                } else {
                    Pending::Change
                };
                self.operate(op, composer, &text, at, line_end(&text, at), false);
            }
            'S' => {
                let (start, end) = lines_around(&text, at, count);
                self.operate(Pending::Change, composer, &text, start, end, true);
            }
            'p' | 'P' => self.put(composer, &text, at, ch == 'p', count),
            'u' => {
                if let Some((previous, cursor)) = self.undo.pop() {
                    composer.set_text(&previous, cursor);
                }
            }
            'v' => {
                self.anchor = at;
                self.mode = VimMode::Visual;
            }
            '~' => {
                let end = (at + count).min(line_end(&text, at));
                if at < end {
                    self.save(composer);
                    let mut next = text;
                    for c in &mut next[at..end] {
                        *c = if c.is_uppercase() {
                            c.to_lowercase().next().unwrap_or(*c)
                        } else {
                            c.to_uppercase().next().unwrap_or(*c)
                        };
                    }
                    composer.set_text(&next.iter().collect::<String>(), clamp_normal(&next, end));
                }
            }
            _ => {}
        }
    }

    fn save(&mut self, composer: &Composer) {
        if self.undo.len() == UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.undo.push((composer.text(), composer.offset()));
    }

    /// `op` on `start..end` of `text`; `lines` when whole lines are taken.
    fn operate(
        &mut self,
        op: Pending,
        composer: &mut Composer,
        text: &[char],
        start: usize,
        end: usize,
        lines: bool,
    ) {
        let taken: String = text[start..end].iter().collect();
        self.register = (taken, lines);
        if op == Pending::Yank {
            composer.place(start);
            return;
        }
        self.save(composer);
        let mut next = text.to_vec();
        if lines && op == Pending::Delete {
            // The line break that joined the lines goes too.
            let (from, to) = if end < next.len() {
                (start, end + 1)
            } else {
                (start.saturating_sub(1), end)
            };
            next.drain(from..to);
            let cursor = from.min(next.len());
            let cursor = first_blank(&next, line_start(&next, cursor));
            composer.set_text(&next.iter().collect::<String>(), cursor);
            return;
        }
        next.drain(start..end);
        let rest: String = next.iter().collect();
        if op == Pending::Change {
            composer.set_text(&rest, start);
            self.mode = VimMode::Insert;
        } else {
            composer.set_text(&rest, clamp_normal(&next, start));
        }
    }

    /// `p` (after the cursor) or `P` (before) the register, `count` times.
    fn put(
        &mut self,
        composer: &mut Composer,
        text: &[char],
        at: usize,
        after: bool,
        count: usize,
    ) {
        let (taken, lines) = self.register.clone();
        if taken.is_empty() {
            return;
        }
        self.save(composer);
        let mut next = text.to_vec();
        let block: Vec<char> = taken.repeat(count).chars().collect();
        if lines {
            let mut block = block;
            let place = if after {
                let end = line_end(text, at);
                block.insert(0, '\n');
                end
            } else {
                block.push('\n');
                line_start(text, at)
            };
            let cursor = if after { place + 1 } else { place };
            next.splice(place..place, block);
            composer.set_text(&next.iter().collect::<String>(), cursor);
        } else {
            let place = if after && text.get(at).is_some_and(|c| *c != '\n') {
                at + 1
            } else {
                at
            };
            let len = block.len();
            next.splice(place..place, block);
            composer.set_text(&next.iter().collect::<String>(), place + len - 1);
        }
    }
}

/// Where `ch` moves the cursor from `at`, when it is a motion.
fn motion(text: &[char], at: usize, ch: char, count: usize) -> Option<usize> {
    let mut at_now = at;
    let step = |from: usize| -> Option<usize> {
        Some(match ch {
            'h' => {
                if from > line_start(text, from) {
                    from - 1
                } else {
                    from
                }
            }
            'l' => {
                if from + 1 < line_end(text, from) {
                    from + 1
                } else {
                    from
                }
            }
            'j' | 'k' => vertical(text, from, ch == 'j'),
            'w' => word_forward(text, from),
            'b' => word_back(text, from),
            'e' => word_end(text, from),
            '0' => line_start(text, from),
            '^' => first_blank(text, line_start(text, from)),
            '$' => line_end(text, from)
                .saturating_sub(1)
                .max(line_start(text, from)),
            'G' => line_start(text, text.len()),
            _ => return None,
        })
    };
    for _ in 0..count {
        at_now = step(at_now)?;
        if matches!(ch, '0' | '^' | '$' | 'G') {
            break;
        }
    }
    Some(at_now)
}

fn line_start(text: &[char], at: usize) -> usize {
    text[..at.min(text.len())]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |at| at + 1)
}

fn line_end(text: &[char], at: usize) -> usize {
    text[at.min(text.len())..]
        .iter()
        .position(|c| *c == '\n')
        .map_or(text.len(), |end| at + end)
}

fn first_blank(text: &[char], start: usize) -> usize {
    let end = line_end(text, start);
    (start..end)
        .find(|i| !text[*i].is_whitespace())
        .unwrap_or(start)
}

/// The cursor of the normal mode rests on a character, never past the end of the line.
fn clamp_normal(text: &[char], at: usize) -> usize {
    let (start, end) = (line_start(text, at), line_end(text, at));
    at.min(end.saturating_sub(1)).max(start)
}

/// `j` or `k`: the same column on the next or previous line.
fn vertical(text: &[char], at: usize, down: bool) -> usize {
    let start = line_start(text, at);
    let col = at - start;
    let target = if down {
        let end = line_end(text, at);
        if end >= text.len() {
            return at;
        }
        end + 1
    } else {
        if start == 0 {
            return at;
        }
        line_start(text, start - 1)
    };
    let end = line_end(text, target);
    (target + col).min(end.saturating_sub(1).max(target))
}

#[derive(PartialEq, Eq)]
enum Class {
    Blank,
    Word,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Blank
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

fn word_forward(text: &[char], at: usize) -> usize {
    let mut i = at;
    if i >= text.len() {
        return at;
    }
    let first = class(text[i]);
    while i < text.len() && class(text[i]) == first && first != Class::Blank {
        i += 1;
    }
    while i < text.len() && class(text[i]) == Class::Blank {
        i += 1;
    }
    i.min(text.len())
}

fn word_back(text: &[char], at: usize) -> usize {
    let mut i = at;
    while i > 0 && class(text[i - 1]) == Class::Blank {
        i -= 1;
    }
    if i == 0 {
        return 0;
    }
    let kind = class(text[i - 1]);
    while i > 0 && class(text[i - 1]) == kind {
        i -= 1;
    }
    i
}

fn word_end(text: &[char], at: usize) -> usize {
    let mut i = at + 1;
    while i < text.len() && class(text[i]) == Class::Blank {
        i += 1;
    }
    if i >= text.len() {
        return text.len().saturating_sub(1).max(at.min(text.len()));
    }
    let kind = class(text[i]);
    while i + 1 < text.len() && class(text[i + 1]) == kind {
        i += 1;
    }
    i
}

/// The `count` lines from the one of `at`, without the last line break.
fn lines_around(text: &[char], at: usize, count: usize) -> (usize, usize) {
    let start = line_start(text, at);
    let mut end = line_end(text, at);
    for _ in 1..count {
        if end >= text.len() {
            break;
        }
        end = line_end(text, end + 1);
    }
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Composer {
        let mut composer = Composer::default();
        composer.paste(text);
        composer
    }

    fn keys(vim: &mut Vim, composer: &mut Composer, keys: &str) {
        for ch in keys.chars() {
            let action = match ch {
                '\u{1b}' => Action::Interrupt,
                ch => Action::Insert(ch),
            };
            if !vim.key(&action, composer) {
                composer.insert(ch);
            }
        }
    }

    #[test]
    fn escape_then_letters_edit_in_the_normal_mode() {
        let mut vim = Vim::default();
        let mut composer = typed("hello big world");
        keys(&mut vim, &mut composer, "\u{1b}0wdw");
        assert_eq!(composer.text(), "hello world");
        keys(&mut vim, &mut composer, "u");
        assert_eq!(composer.text(), "hello big world");
        keys(&mut vim, &mut composer, "$xA!");
        assert_eq!(composer.text(), "hello big worl!");
        assert_eq!(vim.mode(), VimMode::Insert);
    }

    #[test]
    fn dd_and_p_move_whole_lines() {
        let mut vim = Vim::default();
        let mut composer = typed("one\ntwo\nthree");
        keys(&mut vim, &mut composer, "\u{1b}ggddp");
        assert_eq!(composer.text(), "two\none\nthree");
    }

    #[test]
    fn the_visual_mode_selects_then_deletes() {
        let mut vim = Vim::default();
        let mut composer = typed("abcdef");
        keys(&mut vim, &mut composer, "\u{1b}0lvlld");
        assert_eq!(composer.text(), "aef");
        assert_eq!(vim.mode(), VimMode::Normal);
    }
}

//! An answer of the model as Markdown: bold, italic, `code`, links and struck text in the lines;
//! headings, lists, quotes, rules, tables and code blocks between them. Every row starts with a
//! margin of two columns, which the first row of an answer gives to its ⏺.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::syntax::{Grammar, Highlighter, fence};
use crate::theme::Theme;
use crate::view::clean;

const MARGIN: &str = "  ";

/// A run of text and its style.
type Piece = (String, Style);

/// The rows of `text` at `width` columns.
pub fn lines(text: &str, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let source: Vec<String> = text.lines().map(clean).collect();
    let mut at = 0;
    while at < source.len() {
        let line = source[at].as_str();
        let trimmed = line.trim_start();
        if let Some(info) = fence(line) {
            let mut code = Vec::new();
            at += 1;
            while at < source.len() && fence(&source[at]).is_none() {
                code.push(source[at].clone());
                at += 1;
            }
            at += 1;
            out.extend(code_block(&code, info, width, theme));
            continue;
        }
        if trimmed.starts_with('|') {
            let mut rows = Vec::new();
            while at < source.len() && source[at].trim_start().starts_with('|') {
                rows.push(source[at].clone());
                at += 1;
            }
            out.extend(table(&rows, width, theme));
            continue;
        }
        at += 1;
        if trimmed.is_empty() {
            if out.last().is_some_and(|last| last.width() > 0) {
                out.push(Line::default());
            }
            continue;
        }
        if let Some((level, title)) = heading(trimmed) {
            // A heading parts from what is above it.
            if out.last().is_some_and(|last| last.width() > 0) {
                out.push(Line::default());
            }
            let mut style = Style::new().add_modifier(Modifier::BOLD);
            if level == 1 {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            out.extend(wrap(&inline(title, style, theme), width, MARGIN, MARGIN));
            continue;
        }
        if is_rule(trimmed) {
            out.push(Line::from(vec![
                Span::raw(MARGIN),
                Span::styled(
                    "─".repeat(width.saturating_sub(2).min(60)),
                    Style::new().fg(theme.dim),
                ),
            ]));
            continue;
        }
        if let Some(quoted) = trimmed.strip_prefix('>') {
            let style = Style::new().fg(theme.dim).add_modifier(Modifier::ITALIC);
            out.extend(wrap(
                &inline(quoted.trim_start(), style, theme),
                width,
                "    ",
                "    ",
            ));
            continue;
        }
        let depth = (line.len() - trimmed.len()) / 2;
        if let Some((mark, item)) = list_item(trimmed) {
            let indent = format!("{MARGIN}{}", "  ".repeat(depth));
            let first = format!("{indent}{mark} ");
            let rest = " ".repeat(first.width());
            out.extend(wrap(
                &inline(item, Style::new(), theme),
                width,
                &first,
                &rest,
            ));
            continue;
        }
        out.extend(wrap(
            &inline(trimmed, Style::new(), theme),
            width,
            MARGIN,
            MARGIN,
        ));
    }
    while out.last().is_some_and(|last| last.width() == 0) {
        out.pop();
    }
    out
}

/// `## Title` → (2, "Title").
fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.chars().take_while(|ch| *ch == '#').count();
    match (1..=6).contains(&level) && line[level..].starts_with(' ') {
        true => Some((level, line[level..].trim())),
        false => None,
    }
}

fn is_rule(line: &str) -> bool {
    let line: String = line.chars().filter(|ch| *ch != ' ').collect();
    line.len() >= 3
        && ['-', '*', '_']
            .iter()
            .any(|mark| line.chars().all(|ch| ch == *mark))
}

/// `- item`, `* item`, `+ item` → ("•", "item"); `3. item` → ("3.", "item").
fn list_item(line: &str) -> Option<(String, &str)> {
    for mark in ["- ", "* ", "+ "] {
        if let Some(item) = line.strip_prefix(mark) {
            return Some(("•".into(), item));
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    let rest = &line[digits..];
    match digits > 0 && digits < 4 && (rest.starts_with(". ") || rest.starts_with(") ")) {
        true => Some((line[..digits + 1].to_owned(), &rest[2..])),
        false => None,
    }
}

/// A fenced block on the surface colour, the full width, its language at the right of its
/// first row; long lines are cut at the width.
fn code_block(code: &[String], info: &str, width: usize, theme: Theme) -> Vec<Line<'static>> {
    let surface = Style::new().bg(theme.surface);
    let inner = width.saturating_sub(MARGIN.len() + 2).max(1);
    let mut highlighter = Grammar::named(info)
        .filter(|_| theme.syntax)
        .map(Highlighter::new);
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    for line in code {
        let segments = match highlighter.as_mut() {
            Some(highlighter) => highlighter.line(line, theme),
            None => vec![(line.clone(), None)],
        };
        rows.extend(crate::view::cut_segments(&segments, inner));
    }
    if rows.is_empty() {
        rows.push(Vec::new());
    }
    let language = info.split_whitespace().next().unwrap_or("");
    rows.into_iter()
        .enumerate()
        .map(|(row, spans)| {
            let used: usize = spans.iter().map(|span| span.content.width()).sum();
            let mut line = vec![Span::raw(MARGIN), Span::styled(" ", surface)];
            line.extend(spans.into_iter().map(|span| span.patch_style(surface)));
            let room = inner.saturating_sub(used) + 1;
            match row == 0 && !language.is_empty() && room > language.width() + 1 {
                true => {
                    line.push(Span::styled(
                        " ".repeat(room - language.width() - 1),
                        surface,
                    ));
                    line.push(Span::styled(language.to_owned(), surface.fg(theme.dim)));
                    line.push(Span::styled(" ", surface));
                }
                false => line.push(Span::styled(" ".repeat(room), surface)),
            }
            Line::from(line)
        })
        .collect()
}

/// The cells of a table row: `| a | b |` → ["a", "b"].
fn cells(row: &str) -> Vec<&str> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').unwrap_or(row);
    row.split('|').map(str::trim).collect()
}

/// `|---|:--:|`: the row under the header.
fn is_divider(row: &str) -> bool {
    cells(row)
        .iter()
        .all(|cell| !cell.is_empty() && cell.chars().all(|ch| matches!(ch, '-' | ':' | ' ')))
}

/// The rows of a table, aligned with thin rules when they fit the width, as lines of text
/// otherwise.
fn table(rows: &[String], width: usize, theme: Theme) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme.dim);
    let header = rows.len() > 1 && is_divider(&rows[1]);
    let parsed: Vec<Vec<Vec<Piece>>> = rows
        .iter()
        .enumerate()
        .filter(|(at, row)| !(*at == 1 && header) && !row.trim().is_empty())
        .map(|(at, row)| {
            let style = match at == 0 && header {
                true => Style::new().add_modifier(Modifier::BOLD),
                false => Style::new(),
            };
            cells(row)
                .into_iter()
                .map(|cell| inline(cell, style, theme))
                .collect()
        })
        .collect();
    let columns = parsed.iter().map(Vec::len).max().unwrap_or(0);
    let mut widths = vec![0; columns];
    for row in &parsed {
        for (at, cell) in row.iter().enumerate() {
            widths[at] = widths[at].max(pieces_width(cell));
        }
    }
    let total = widths.iter().sum::<usize>() + 3 * columns.saturating_sub(1) + MARGIN.len();
    let mut out = Vec::new();
    if total > width {
        for row in &parsed {
            let mut line: Vec<Piece> = Vec::new();
            for (at, cell) in row.iter().enumerate() {
                if at > 0 {
                    line.push((" │ ".into(), dim));
                }
                line.extend(cell.iter().cloned());
            }
            out.extend(wrap(&line, width, MARGIN, MARGIN));
        }
        return out;
    }
    for (at, row) in parsed.iter().enumerate() {
        let mut line = vec![Span::raw(MARGIN)];
        for (column, size) in widths.iter().enumerate() {
            if column > 0 {
                line.push(Span::styled(" │ ", dim));
            }
            let cell = row.get(column).map_or(&[][..], Vec::as_slice);
            line.extend(
                cell.iter()
                    .map(|(text, style)| Span::styled(text.clone(), *style)),
            );
            let pad = size - pieces_width(cell);
            if pad > 0 && column + 1 < columns {
                line.push(Span::raw(" ".repeat(pad)));
            }
        }
        out.push(Line::from(line));
        if at == 0 && header {
            let rule = widths
                .iter()
                .map(|size| "─".repeat(*size))
                .collect::<Vec<_>>()
                .join("─┼─");
            out.push(Line::from(vec![Span::raw(MARGIN), Span::styled(rule, dim)]));
        }
    }
    out
}

fn pieces_width(pieces: &[Piece]) -> usize {
    pieces.iter().map(|(text, _)| text.width()).sum()
}

/// The pieces of a line of Markdown in `base` style.
fn inline(text: &str, base: Style, theme: Theme) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut plain = String::new();
    let flush = |plain: &mut String, out: &mut Vec<Piece>| {
        if !plain.is_empty() {
            out.push((std::mem::take(plain), base));
        }
    };
    let chars: Vec<char> = text.chars().collect();
    let string = |from: usize, to: usize| chars[from..to].iter().collect::<String>();
    let find = |marker: &[char], from: usize| -> Option<usize> {
        (from..=chars.len().saturating_sub(marker.len()))
            .find(|at| chars[*at..].starts_with(marker))
    };
    let mut at = 0;
    while at < chars.len() {
        let ch = chars[at];
        let next = chars.get(at + 1).copied();
        // An escaped mark is text.
        if ch == '\\' && next.is_some_and(|next| next.is_ascii_punctuation()) {
            plain.push(chars[at + 1]);
            at += 2;
            continue;
        }
        if ch == '`' {
            let run = chars[at..].iter().take_while(|ch| **ch == '`').count();
            let marker = vec!['`'; run];
            if let Some(end) = find(&marker, at + run) {
                flush(&mut plain, &mut out);
                let code = string(at + run, end);
                let code = match code.len() > 2 && code.starts_with(' ') && code.ends_with(' ') {
                    true => code[1..code.len() - 1].to_owned(),
                    false => code,
                };
                out.push((code, base.fg(theme.code)));
                at = end + run;
                continue;
            }
            plain.extend(&chars[at..at + run]);
            at += run;
            continue;
        }
        let pair = [ch, next.unwrap_or(' ')];
        let doubled = matches!(pair, ['*', '*'] | ['_', '_'] | ['~', '~']);
        if doubled
            && chars.get(at + 2).is_some_and(|ch| !ch.is_whitespace())
            && (ch != '_' || at == 0 || !chars[at - 1].is_alphanumeric())
            && let Some(end) = find(&pair, at + 2)
            && !chars[end - 1].is_whitespace()
        {
            flush(&mut plain, &mut out);
            let style = match ch {
                '~' => base.add_modifier(Modifier::CROSSED_OUT),
                _ => base.add_modifier(Modifier::BOLD),
            };
            out.extend(inline(&string(at + 2, end), style, theme));
            at = end + 2;
            continue;
        }
        if (ch == '*' || ch == '_')
            && next.is_some_and(|next| !next.is_whitespace() && next != ch)
            && (ch == '*' || at == 0 || !chars[at - 1].is_alphanumeric())
        {
            let end = (at + 2..chars.len()).find(|end| {
                chars[*end] == ch
                    && !chars[end - 1].is_whitespace()
                    && chars.get(end + 1) != Some(&ch)
                    && (ch == '*'
                        || chars
                            .get(end + 1)
                            .is_none_or(|after| !after.is_alphanumeric()))
            });
            if let Some(end) = end {
                flush(&mut plain, &mut out);
                out.extend(inline(
                    &string(at + 1, end),
                    base.add_modifier(Modifier::ITALIC),
                    theme,
                ));
                at = end + 1;
                continue;
            }
        }
        if ch == '['
            && let Some(close) = find(&[']', '('], at + 1)
            && let Some(end) = find(&[')'], close + 2)
        {
            flush(&mut plain, &mut out);
            let label = string(at + 1, close);
            let target = string(close + 2, end);
            out.extend(inline(
                &label,
                base.add_modifier(Modifier::UNDERLINED),
                theme,
            ));
            if label != target {
                out.push((format!(" ({target})"), base.fg(theme.dim)));
            }
            at = end + 1;
            continue;
        }
        plain.push(ch);
        at += 1;
    }
    flush(&mut plain, &mut out);
    out
}

/// The pieces cut at the words into rows of `width` columns, the first one after `first`, the
/// others after `rest`. A word too long for a row is cut anywhere.
fn wrap(pieces: &[Piece], width: usize, first: &str, rest: &str) -> Vec<Line<'static>> {
    // The words, each made of the pieces it spans, and the spaces between them.
    let mut words: Vec<Vec<Piece>> = vec![Vec::new()];
    for (text, style) in pieces {
        for (at, part) in text.split(' ').enumerate() {
            if at > 0 {
                words.push(Vec::new());
            }
            if !part.is_empty() {
                words.last_mut().unwrap().push((part.to_owned(), *style));
            }
        }
    }
    let mut rows: Vec<Vec<Piece>> = vec![Vec::new()];
    let mut used = 0;
    let room = |row: usize| {
        width
            .saturating_sub(if row == 0 { first } else { rest }.width())
            .max(1)
    };
    for word in words.into_iter().filter(|word| !word.is_empty()) {
        let size = pieces_width(&word);
        let inner = room(rows.len() - 1);
        if used > 0 && used + 1 + size > inner {
            rows.push(Vec::new());
            used = 0;
        }
        if used > 0 {
            let style = word[0].1;
            rows.last_mut().unwrap().push((" ".into(), style));
            used += 1;
        }
        for (text, style) in word {
            for ch in text.chars() {
                let cells = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if used + cells > room(rows.len() - 1) && used > 0 {
                    rows.push(Vec::new());
                    used = 0;
                }
                let row = rows.last_mut().unwrap();
                match row.last_mut() {
                    Some((last, last_style)) if *last_style == style => last.push(ch),
                    _ => row.push((ch.to_string(), style)),
                }
                used += cells;
            }
        }
    }
    rows.into_iter()
        .enumerate()
        .map(|(at, row)| {
            let lead = if at == 0 { first } else { rest };
            let mut spans = vec![Span::raw(lead.to_owned())];
            spans.extend(
                row.into_iter()
                    .map(|(text, style)| Span::styled(text, style)),
            );
            Line::from(spans)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn the_marks_go_and_their_style_stays() {
        let theme = Theme::default();
        let lines = lines("Le **verrou** de la `Vue`, *deux* fois.", 80, theme);
        assert_eq!(text(&lines), ["  Le verrou de la Vue, deux fois."]);
        let spans = &lines[0].spans;
        let style = |word: &str| {
            spans
                .iter()
                .find(|span| span.content.trim() == word)
                .unwrap()
                .style
        };
        assert!(style("verrou").add_modifier.contains(Modifier::BOLD));
        assert_eq!(style("Vue").fg, Some(theme.code));
        assert!(style("deux").add_modifier.contains(Modifier::ITALIC));
    }

    #[test]
    fn snake_case_and_lone_stars_stay_text() {
        let lines = lines("a snake_case_name and 2 * 3 * 4", 80, Theme::default());
        assert_eq!(text(&lines), ["  a snake_case_name and 2 * 3 * 4"]);
    }

    #[test]
    fn headings_lists_and_tables_are_laid_out() {
        let source = "Avant.\n## Cause\n- un point assez long pour passer à la ligne\n1. premier\n\n| Fichier | Lignes |\n|---|---|\n| web.rs | +12 |";
        assert_eq!(
            text(&lines(source, 30, Theme::default())),
            [
                "  Avant.",
                "",
                "  Cause",
                "  • un point assez long pour",
                "    passer à la ligne",
                "  1. premier",
                "",
                "  Fichier │ Lignes",
                "  ────────┼───────",
                "  web.rs  │ +12",
            ]
        );
    }

    #[test]
    fn a_code_block_lies_on_the_surface_with_its_language() {
        let theme = Theme::default();
        let lines = lines("```rust\nlet x = 1;\n```", 30, theme);
        assert_eq!(lines.len(), 1);
        let row: String = text(&lines)[0].clone();
        assert!(row.starts_with("   let x = 1;"), "{row:?}");
        assert!(row.trim_end().ends_with("rust"), "{row:?}");
        assert_eq!(row.width(), 30);
        assert_eq!(lines[0].spans[1].style.bg, Some(theme.surface));
    }

    #[test]
    fn a_link_shows_its_label_and_its_target() {
        let lines = lines("voir [la doc](https://x.dev)", 80, Theme::default());
        assert_eq!(text(&lines), ["  voir la doc (https://x.dev)"]);
    }
}

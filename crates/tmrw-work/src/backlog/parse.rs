//! The Markdown of a backlog file: `##` is an objective (decision of 2026-11-30), `- [ ]` and
//! `- [x]` are tickets, a list under an item makes it an epic (D1).

use std::collections::HashSet;

use crate::{Objective, Ticket, TicketRef, TicketState};

use super::identity::{fingerprint, normalize};

/// A ticket line, with what the identity and the delivery date are worked out from.
pub(super) struct Line {
    pub ticket: Ticket,
    /// The first line of its text, normalized: what a `git log -p` of the file shows of it.
    pub first_line: String,
    /// Its line in the file, from 0.
    pub at: usize,
}

/// Reads `text` into its objectives and ticket lines, in their order.
pub(super) fn parse(text: &str) -> (Vec<Objective>, Vec<Line>) {
    let mut objectives = Vec::new();
    let mut lines: Vec<Line> = Vec::new();
    let mut objective: Option<String> = None;
    let mut section: Option<String> = None;
    // The open items, by indent: the last one with a smaller indent is the parent.
    let mut open: Vec<(usize, TicketRef)> = Vec::new();
    let mut pending: Option<Pending> = None;
    let mut cited = HashSet::new();
    let mut fingerprints = HashSet::new();
    let mut fence = false;

    let mut finish =
        |pending: Option<Pending>, lines: &mut Vec<Line>, open: &mut Vec<(usize, TicketRef)>| {
            let Some(item) = pending else { return };
            let ticket = item.into_ticket(&mut cited, &mut fingerprints);
            open.retain(|(indent, _)| *indent < ticket.0);
            let mut line = ticket.1;
            if let Some((_, parent)) = open.last() {
                line.ticket = line.ticket.under(parent.clone());
            }
            open.push((ticket.0, line.ticket.reference().clone()));
            lines.push(line);
        };

    for (at, raw) in text.lines().enumerate() {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
            finish(pending.take(), &mut lines, &mut open);
            continue;
        }
        if fence {
            continue;
        }
        let indent = raw.len() - trimmed.len();
        if indent == 0 {
            if let Some(name) = heading(trimmed, 2) {
                finish(pending.take(), &mut lines, &mut open);
                open.clear();
                objectives.push(Objective::new(name));
                objective = Some(name.to_owned());
                section = None;
                continue;
            }
            if let Some(name) = heading(trimmed, 3).or_else(|| deeper(trimmed)) {
                finish(pending.take(), &mut lines, &mut open);
                open.clear();
                section = Some(name.to_owned());
                continue;
            }
            if heading(trimmed, 1).is_some() {
                finish(pending.take(), &mut lines, &mut open);
                open.clear();
                objective = None;
                section = None;
                continue;
            }
        }
        if let Some((done, rest)) = checkbox(trimmed) {
            finish(pending.take(), &mut lines, &mut open);
            pending = Some(Pending {
                indent,
                done,
                text: unnumbered(rest.trim()).to_owned(),
                first_line: normalize(rest),
                at,
                objective: objective.clone(),
                section: section.clone(),
            });
            continue;
        }
        match &mut pending {
            // A line indented under the item, not a list of its own, carries on its text.
            Some(item) if indent > item.indent && !is_list_item(trimmed) && !trimmed.is_empty() => {
                item.text.push(' ');
                item.text.push_str(trimmed);
            }
            Some(_) if trimmed.is_empty() => {}
            Some(_) => {
                finish(pending.take(), &mut lines, &mut open);
                if indent == 0 && !trimmed.is_empty() {
                    open.clear();
                }
            }
            None if indent == 0 && !trimmed.is_empty() && !is_list_item(trimmed) => open.clear(),
            None => {}
        }
    }
    finish(pending.take(), &mut lines, &mut open);
    (objectives, lines)
}

/// A ticket line being read: its text may go on over the lines that follow.
struct Pending {
    indent: usize,
    done: bool,
    text: String,
    first_line: String,
    at: usize,
    objective: Option<String>,
    section: Option<String>,
}

impl Pending {
    /// The ticket and its indent. A cited reference is its identity, the first time the file
    /// cites it; otherwise the fingerprint of its section and its text (D3).
    fn into_ticket(
        self,
        cited: &mut HashSet<String>,
        fingerprints: &mut HashSet<u64>,
    ) -> (usize, Line) {
        let scope = scope(self.objective.as_deref(), self.section.as_deref());
        let reference = first_reference(&self.text)
            .filter(|reference| cited.insert(reference.clone()))
            .map(|reference| TicketRef::issue(reference[1..].parse().unwrap_or_default()))
            .unwrap_or_else(|| {
                let normalized = normalize(&self.text);
                let mut nth = 0_u32;
                loop {
                    let hash = fingerprint(&scope, &normalized, nth);
                    if fingerprints.insert(hash) {
                        break TicketRef::fingerprint(hash);
                    }
                    nth += 1;
                }
            });
        let state = if self.done {
            TicketState::Delivered
        } else {
            TicketState::Todo
        };
        let labels = budget_tags(&self.text);
        let mut ticket = Ticket::new(reference, self.text, state);
        if !labels.is_empty() {
            ticket = ticket.labelled(labels);
        }
        if let Some(objective) = self.objective {
            ticket = ticket.in_objective(objective);
        }
        if let Some(section) = self.section {
            ticket = ticket.in_section(section);
        }
        (
            self.indent,
            Line {
                ticket,
                first_line: self.first_line,
                at: self.at,
            },
        )
    }
}

/// The `budget:<usd>` tags of a ticket line, as labels: the budget of the ticket in dollars.
fn budget_tags(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter(|word| word.starts_with("budget:"))
        .map(|word| word.trim_end_matches([',', '.', ';', ')']).to_owned())
        .collect()
}

/// What a ticket's fingerprint is scoped to: its objective and its section.
pub(super) fn scope(objective: Option<&str>, section: Option<&str>) -> String {
    format!("{}\n{}", objective.unwrap_or(""), section.unwrap_or(""))
}

/// The title of a heading of `level` exactly.
fn heading(line: &str, level: usize) -> Option<&str> {
    let rest = line.strip_prefix(&"#".repeat(level))?;
    rest.strip_prefix(' ').map(str::trim)
}

/// The title of a heading deeper than `###`, a section too.
fn deeper(line: &str) -> Option<&str> {
    (4..=6).find_map(|level| heading(line, level))
}

/// `- [ ] text` or `- [x] text`, with `*` or `+` as the bullet.
fn checkbox(line: &str) -> Option<(bool, &str)> {
    let rest = ["- ", "* ", "+ "]
        .iter()
        .find_map(|bullet| line.strip_prefix(bullet))?;
    let (done, rest) = if let Some(rest) = rest.strip_prefix("[ ]") {
        (false, rest)
    } else {
        let rest = rest
            .strip_prefix("[x]")
            .or_else(|| rest.strip_prefix("[X]"))?;
        (true, rest)
    };
    (rest.is_empty() || rest.starts_with(' ')).then_some((done, rest))
}

/// `Skills (#35).` for `1. Skills (#35).`: the number of an ordered list says nothing of the ticket.
fn unnumbered(text: &str) -> &str {
    match text.split_once(". ") {
        Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => text,
    }
}

fn is_list_item(line: &str) -> bool {
    ["- ", "* ", "+ "]
        .iter()
        .any(|bullet| line.starts_with(bullet))
        || line
            .split_once(". ")
            .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The first `#<n>` the text cites, not glued to a word (`PR#3`, `a#b` do not count).
fn first_reference(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    (0..bytes.len()).find_map(|at| {
        let glued = at > 0 && (bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'&');
        if bytes[at] != b'#' || glued {
            return None;
        }
        let digits = bytes[at + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let end = at + 1 + digits;
        let followed = bytes.get(end).is_some_and(|b| b.is_ascii_alphanumeric());
        (digits > 0 && !followed).then(|| text[at..end].to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objectives_tickets_and_epics() {
        let (objectives, lines) = parse(
            "# Backlog\n\n## Phase 3\n\n- [ ] Daemon #12\n  - [x] socket\n  - [ ] attach,\n    logs\n- [x] web\n\n### Lots\n\n- [ ] 1. Skills (#35, #36).\n",
        );
        assert_eq!(objectives.len(), 1);
        let tickets: Vec<_> = lines.iter().map(|line| &line.ticket).collect();
        assert_eq!(tickets.len(), 5);
        assert_eq!(tickets[0].reference().as_str(), "#12");
        assert_eq!(tickets[1].parent(), Some(tickets[0].reference()));
        assert_eq!(tickets[2].title(), "attach, logs");
        assert_eq!(tickets[3].parent(), None);
        assert!(tickets[3].is_delivered());
        assert_eq!(tickets[4].reference().as_str(), "#35");
        assert_eq!(tickets[4].title(), "Skills (#35, #36).");
        assert_eq!(tickets[4].section(), Some("Lots"));
        assert_eq!(tickets[4].objective(), Some("Phase 3"));
    }

    #[test]
    fn a_budget_tag_on_the_line_is_a_label_of_the_ticket() {
        let (_, lines) = parse("- [ ] Export CSV budget:4.50.\n- [ ] Import\n");
        assert_eq!(lines[0].ticket.labels(), ["budget:4.50"]);
        assert!(lines[1].ticket.labels().is_empty());
    }

    #[test]
    fn references_glued_to_a_word_are_not_cited() {
        assert_eq!(first_reference("PR#3 then #4"), Some("#4".into()));
        assert_eq!(first_reference("#12a"), None);
    }
}

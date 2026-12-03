//! The edits tmrw makes in a backlog file: each one touches a single line and leaves the rest of
//! the file as it was, bytes included (decision D6).

use crate::{Error, TicketRef, TicketState};

use super::{identity, parse};

/// The text of the file with the box of `reference` checked or unchecked, `None` when no ticket
/// of the file has this reference or `state` is not one a box shows.
pub(super) fn with_box(
    text: &str,
    previous: &[crate::Ticket],
    reference: &TicketRef,
    state: TicketState,
) -> Result<Option<String>, Error> {
    let (_, lines) = parse::parse(text);
    let tickets = identity::reconcile(
        previous,
        lines.iter().map(|line| line.ticket.clone()).collect(),
    );
    let Some(at) = tickets
        .iter()
        .position(|ticket| ticket.reference() == reference)
        .map(|index| lines[index].at)
    else {
        return Err(Error::UnknownTicket(reference.to_string()));
    };
    let (marks, to): (&[&str], &str) = if state == TicketState::Delivered {
        (&["[ ]"], "[x]")
    } else {
        (&["[x]", "[X]"], "[ ]")
    };
    Ok(edit_line(text, at, |line| {
        let found = marks.iter().find_map(|mark| line.find(mark))?;
        Some(format!("{}{}{}", &line[..found], to, &line[found + 3..]))
    }))
}

/// The text with `- [ ] title` added: under the line of `parent` (one level deeper), else at the
/// end of the section of `objective`, else at the end of the file.
pub(super) fn with_line(
    text: &str,
    title: &str,
    objective: Option<&str>,
    parent_at: Option<usize>,
) -> String {
    let rows: Vec<&str> = text.split_inclusive('\n').collect();
    let indent_of = |row: &str| row.len() - row.trim_start().len();
    let (at, indent) = if let Some(parent) = parent_at {
        let base = indent_of(rows[parent]);
        let end = (parent + 1..rows.len())
            .find(|&n| !rows[n].trim().is_empty() && indent_of(rows[n]) <= base)
            .unwrap_or(rows.len());
        (end, base + 2)
    } else {
        let start = objective.and_then(|name| {
            rows.iter()
                .position(|row| row.trim_end().strip_prefix("## ").map(str::trim) == Some(name))
        });
        let end = match start {
            Some(start) => (start + 1..rows.len())
                .find(|&n| rows[n].starts_with("# ") || rows[n].starts_with("## "))
                .unwrap_or(rows.len()),
            None => rows.len(),
        };
        (end, 0)
    };
    // Before the blank lines that close the block, so the spacing of the file is kept.
    let mut at = at;
    while at > 0 && rows[at - 1].trim().is_empty() {
        at -= 1;
    }
    let mut out: String = rows[..at].concat();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!("{}- [ ] {title}\n", " ".repeat(indent)));
    out.push_str(&rows[at..].concat());
    out
}

/// The text with `edit` applied to the line `at`, `None` when `edit` changes nothing there.
fn edit_line(text: &str, at: usize, edit: impl Fn(&str) -> Option<String>) -> Option<String> {
    let rows: Vec<&str> = text.split_inclusive('\n').collect();
    let row = rows.get(at)?;
    let body = row.trim_end_matches(['\n', '\r']);
    let edited = edit(body)?;
    let mut out: String = rows[..at].concat();
    out.push_str(&edited);
    out.push_str(&row[body.len()..]);
    out.push_str(&rows[at + 1..].concat());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checking_a_box_changes_one_line() {
        let text = "## A\r\n\r\n- [ ] one #1\r\n- [ ] two #2\r\n";
        let out = with_box(text, &[], &TicketRef::issue(2), TicketState::Delivered)
            .unwrap()
            .unwrap();
        assert_eq!(out, "## A\r\n\r\n- [ ] one #1\r\n- [x] two #2\r\n");
    }

    #[test]
    fn a_new_line_goes_to_the_end_of_its_objective() {
        let text = "## A\n\n- [ ] one\n\n## B\n\n- [ ] two\n";
        assert_eq!(
            with_line(text, "new", Some("A"), None),
            "## A\n\n- [ ] one\n- [ ] new\n\n## B\n\n- [ ] two\n"
        );
    }
}

//! The identity of a backlog line that cites no reference (decision D3): the fingerprint of its
//! section and its normalized text, and, when the text changes, the line of the same section it
//! is most like. Nothing is written into the file of the person.

use std::collections::{HashMap, HashSet};

use crate::{Ticket, TicketRef};

use super::parse::scope;

/// How alike two texts must be (shared words over all words) to be the same line edited.
const SAME_LINE: f64 = 0.5;

/// Lower case, letters and digits kept, every other run of characters one space.
pub(super) fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(word.chars().flat_map(char::to_lowercase));
    }
    out
}

/// FNV-1a over the scope, the text and the rank of a line equal to an earlier one: stable from
/// one version of tmrw to the next, unlike the hasher of the standard library.
pub(super) fn fingerprint(scope: &str, normalized: &str, nth: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let parts: [&[u8]; 4] = [
        scope.as_bytes(),
        b"\n",
        normalized.as_bytes(),
        &nth.to_le_bytes(),
    ];
    for byte in parts.into_iter().flatten() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Gives the tickets of a new reading of the file the references of the previous one: a line
/// whose fingerprint is new takes the one of the vanished line of its section that it is most
/// like, so an edited line stays the same ticket.
pub(super) fn reconcile(previous: &[Ticket], current: Vec<Ticket>) -> Vec<Ticket> {
    let present: HashSet<&TicketRef> = current.iter().map(Ticket::reference).collect();
    let mut vanished: Vec<&Ticket> = previous
        .iter()
        .filter(|ticket| !ticket.reference().is_cited() && !present.contains(ticket.reference()))
        .collect();
    let known: HashSet<&TicketRef> = previous.iter().map(Ticket::reference).collect();
    let mut renamed: HashMap<TicketRef, TicketRef> = HashMap::new();
    for ticket in &current {
        if ticket.reference().is_cited() || known.contains(ticket.reference()) {
            continue;
        }
        let here = scope(ticket.objective(), ticket.section());
        let words = words(ticket.title());
        let best = vanished
            .iter()
            .enumerate()
            .filter(|(_, old)| scope(old.objective(), old.section()) == here)
            .map(|(at, old)| (at, similarity(&words, &self::words(old.title()))))
            .filter(|(_, score)| *score >= SAME_LINE)
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((at, _)) = best {
            let old = vanished.swap_remove(at);
            renamed.insert(ticket.reference().clone(), old.reference().clone());
        }
    }
    if renamed.is_empty() {
        return current;
    }
    current
        .into_iter()
        .map(|ticket| {
            let parent = ticket.parent().and_then(|p| renamed.get(p)).cloned();
            let mut ticket = match renamed.get(ticket.reference()) {
                Some(old) => ticket.identified_as(old.clone()),
                None => ticket,
            };
            if let Some(parent) = parent {
                ticket = ticket.under(parent);
            }
            ticket
        })
        .collect()
}

fn words(text: &str) -> HashSet<String> {
    normalize(text).split(' ').map(str::to_owned).collect()
}

fn similarity(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    a.intersection(b).count() as f64 / union as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TicketState;

    #[test]
    fn an_edited_line_keeps_its_reference() {
        let old = Ticket::new(
            TicketRef::fingerprint(1),
            "Daemon socket and logs",
            TicketState::Todo,
        )
        .in_objective("P3");
        let new = Ticket::new(
            TicketRef::fingerprint(2),
            "Daemon socket, logs and stop",
            TicketState::Todo,
        )
        .in_objective("P3");
        let other = Ticket::new(TicketRef::fingerprint(3), "Web client", TicketState::Todo)
            .in_objective("P3");
        let tickets = reconcile(&[old], vec![new, other]);
        assert_eq!(tickets[0].reference(), &TicketRef::fingerprint(1));
        assert_eq!(tickets[1].reference(), &TicketRef::fingerprint(3));
    }

    #[test]
    fn normalizing_drops_case_and_punctuation() {
        assert_eq!(
            normalize("  Daemon : `--bg`,  Attach! "),
            "daemon bg attach"
        );
    }
}

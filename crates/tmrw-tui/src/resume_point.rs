//! The point of resumption on the welcome screen: the last sessions of the folder, one of them
//! chosen. Enter on an empty input resumes it; typing leaves the list aside.

use crate::host::SessionEntry;

/// The sessions listed under the welcome.
const SHOWN: usize = 3;

/// The last sessions of the folder, the most recent first, and the one Enter would resume. The
/// list is never empty, and the selection stays in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResumePoint {
    sessions: Vec<SessionEntry>,
    selected: usize,
}

impl ResumePoint {
    /// The last sessions of `sessions` (the most recent first) but the session `here`; `None`
    /// when no other session is left.
    pub(crate) fn new(sessions: Vec<SessionEntry>, here: &str) -> Option<Self> {
        let sessions: Vec<SessionEntry> = sessions
            .into_iter()
            .filter(|session| session.id != here)
            .take(SHOWN)
            .collect();
        (!sessions.is_empty()).then_some(Self {
            sessions,
            selected: 0,
        })
    }

    pub(crate) fn sessions(&self) -> &[SessionEntry] {
        &self.sessions
    }

    /// The index of the session Enter would resume.
    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    pub(crate) fn up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub(crate) fn down(&mut self) {
        self.selected = (self.selected + 1).min(self.sessions.len() - 1);
    }

    /// The id of the session Enter would resume.
    pub(crate) fn chosen(&self) -> &str {
        &self.sessions[self.selected].id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str) -> SessionEntry {
        SessionEntry {
            id: id.into(),
            title: format!("title {id}"),
            last_active_ms: 0,
            pr: None,
        }
    }

    #[test]
    fn it_lists_the_last_other_sessions_and_the_selection_stays_in_them() {
        let all = ["here", "a", "b", "c", "d"].map(entry).to_vec();
        let mut point = ResumePoint::new(all, "here").expect("other sessions");
        let ids: Vec<&str> = point.sessions().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "c"]);

        point.up();
        assert_eq!(point.chosen(), "a");
        point.down();
        point.down();
        point.down();
        assert_eq!(point.chosen(), "c");
        assert_eq!(point.selected(), 2);

        assert_eq!(ResumePoint::new(vec![entry("here")], "here"), None);
    }
}

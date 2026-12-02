//! The effort of a session: the one the requests carry, the one the person asked for last, and
//! the one the model works at, which a system message of the conversation may have changed.

use tmrw_provider::Effort;

/// Three efforts that must agree with the history, kept together so that no caller can set one
/// without the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct EffortState {
    /// What the requests carry: the effort the conversation began with, or the one it was brought
    /// back to by a summary.
    requested: Option<Effort>,
    /// What the person asked for last.
    wanted: Option<Effort>,
    /// What the model works at now: `requested`, or what a system message of the history changed
    /// it to.
    in_force: Option<Effort>,
    /// What the skills invoked in the turn ask for, over `wanted`, until the next prompt.
    turn: Option<Effort>,
}

impl EffortState {
    /// A session that starts at `configured`, or at the effort the system messages of a resumed
    /// history `noticed` ended on.
    pub(crate) fn new(configured: Option<Effort>, noticed: Option<Effort>) -> Self {
        Self {
            requested: configured,
            wanted: configured,
            in_force: noticed.or(configured),
            turn: None,
        }
    }

    /// The effort the model works at now.
    pub(crate) fn in_force(&self) -> Option<Effort> {
        self.in_force
    }

    /// The effort of the requests.
    pub(crate) fn request(&self) -> Option<Effort> {
        self.requested
    }

    /// The person asks for `effort`.
    pub(crate) fn ask(&mut self, effort: Effort) {
        self.wanted = Some(effort);
    }

    /// The skills of the turn ask for `effort` until the next prompt; `None` goes back to the one
    /// the person asked for.
    pub(crate) fn for_turn(&mut self, effort: Option<Effort>) {
        self.turn = effort;
    }

    /// The effort asked for, by a skill of the turn or else by the person.
    fn asked(&self) -> Option<Effort> {
        self.turn.or(self.wanted)
    }

    /// The effort asked for, when the model does not work at it yet.
    pub(crate) fn due(&self) -> Option<Effort> {
        self.asked().filter(|asked| self.in_force != Some(*asked))
    }

    /// A system message of the conversation put the effort asked for in force: the requests keep
    /// theirs, so that their prefix does not change.
    pub(crate) fn told(&mut self) {
        self.in_force = self.asked();
    }

    /// The requests carry the effort asked for.
    pub(crate) fn carried(&mut self) {
        self.requested = self.asked();
        self.in_force = self.requested;
    }

    /// The API summarized the conversation, or a compaction replaced it: the system messages that
    /// changed the effort are gone from the view, and the requests carry the one in force.
    pub(crate) fn summarized(&mut self) {
        self.requested = self.in_force;
    }

    /// The conversation went back to a history whose system messages `noticed` that effort last,
    /// over the effort of the requests: the model works at that one, and a change asked for
    /// meanwhile is due again.
    pub(crate) fn restored(&mut self, noticed: Option<Effort>) {
        self.in_force = noticed.or(self.requested);
    }

    /// The provider drops the system messages it cannot send: the requests carry the effort in
    /// force themselves.
    pub(crate) fn declined(&mut self) {
        self.requested = self.in_force;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_effort_told_leaves_the_requests_as_they_were() {
        let mut state = EffortState::new(Some(Effort::Low), None);
        state.ask(Effort::High);
        assert_eq!(state.due(), Some(Effort::High));
        state.told();
        assert_eq!((state.request(), state.due()), (Some(Effort::Low), None));
    }

    #[test]
    fn an_effort_carried_is_the_one_of_the_requests() {
        let mut state = EffortState::new(None, None);
        state.ask(Effort::High);
        state.carried();
        assert_eq!((state.request(), state.due()), (Some(Effort::High), None));
    }

    #[test]
    fn a_summary_brings_the_requests_to_the_effort_in_force() {
        let mut state = EffortState::new(Some(Effort::Low), None);
        state.ask(Effort::High);
        state.told();
        state.summarized();
        assert_eq!(state.request(), Some(Effort::High));
    }

    #[test]
    fn a_history_put_back_has_the_model_work_at_what_it_noticed_last() {
        // Low at first, told High, then a chapter: the requests carry High from there.
        let mut state = EffortState::new(Some(Effort::Low), None);
        state.ask(Effort::High);
        state.told();
        state.summarized();
        // `/full`: the history the requests now carry High over says nothing of the effort.
        state.restored(None);
        assert_eq!(state.due(), None, "High is in force");
        // One whose system messages had set Medium: High is due again.
        state.restored(Some(Effort::Medium));
        assert_eq!(state.due(), Some(Effort::High));
    }

    #[test]
    fn a_skill_of_the_turn_asks_over_the_person_until_the_next_prompt() {
        let mut state = EffortState::new(Some(Effort::Low), None);
        state.for_turn(Some(Effort::Max));
        assert_eq!(state.due(), Some(Effort::Max));
        state.told();
        assert_eq!(state.in_force(), Some(Effort::Max));
        state.for_turn(None);
        assert_eq!(state.due(), Some(Effort::Low));
    }

    #[test]
    fn a_resumed_session_starts_from_what_the_history_noticed() {
        let mut state = EffortState::new(Some(Effort::Low), Some(Effort::High));
        assert_eq!(
            state.due(),
            Some(Effort::Low),
            "it is brought back to the one asked for"
        );
        state.declined();
        assert_eq!(state.request(), Some(Effort::High));
    }
}

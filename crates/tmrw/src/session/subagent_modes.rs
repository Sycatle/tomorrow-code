//! The permission mode of each subagent: it follows the conversation that launched it, unless its
//! definition sets one (`permissionMode`), as Claude Code 2.1.330 decides.

use std::collections::HashMap;

use clap::ValueEnum;

use crate::cli::PermissionMode;

/// The subagents of a session, each with the conversation that launched it and the mode its
/// definition asks for. A subagent's mode is worked out on each check from its parent's mode as
/// it is then: a person who switches the main conversation to plan mode puts its subagents in it.
#[derive(Debug, Default)]
pub(crate) struct SubagentModes(HashMap<String, Spawned>);

#[derive(Debug)]
struct Spawned {
    parent: String,
    declared: Option<PermissionMode>,
    /// Its run is over; it stays while a subagent it launched in the background still runs,
    /// whose mode follows it.
    ended: bool,
}

impl SubagentModes {
    /// `child` was launched by the conversation `parent` from a definition whose
    /// `permissionMode` is `declared`; a value that names no mode is ignored, as Claude Code
    /// ignores it.
    pub(crate) fn spawn(&mut self, child: &str, parent: &str, declared: Option<&str>) {
        let declared = declared.and_then(|name| PermissionMode::from_str(name.trim(), false).ok());
        let parent = parent.to_owned();
        let spawned = Spawned {
            parent,
            declared,
            ended: false,
        };
        self.0.insert(child.to_owned(), spawned);
    }

    /// The run of `child` is over: it is forgotten once no subagent it launched still runs, and
    /// so is a parent that ended before it.
    pub(crate) fn forget(&mut self, child: &str) {
        let Some(spawned) = self.0.get_mut(child) else {
            return;
        };
        spawned.ended = true;
        let mut next = Some(child.to_owned());
        while let Some(id) = next.take() {
            let ended = self.0.get(&id).is_some_and(|spawned| spawned.ended);
            let launches = self.0.values().any(|spawned| spawned.parent == id);
            if ended && !launches {
                next = self.0.remove(&id).map(|spawned| spawned.parent);
            }
        }
    }

    /// The mode of `conversation`: `main` for the main conversation, or for any conversation
    /// that is not a subagent of this session.
    pub(crate) fn mode_of(&self, conversation: &str, main: PermissionMode) -> PermissionMode {
        match self.0.get(conversation) {
            None => main,
            Some(spawned) => inherit(self.mode_of(&spawned.parent, main), spawned.declared),
        }
    }
}

/// The mode a subagent runs in, under a parent in `parent`. A parent that bypasses permissions,
/// accepts edits, decides by itself (`auto`) or plans keeps its subagents in its own mode; under
/// another, the definition's mode applies, except `bypassPermissions`, which only a parent
/// already in it grants.
fn inherit(parent: PermissionMode, declared: Option<PermissionMode>) -> PermissionMode {
    use PermissionMode::{AcceptEdits, Auto, BypassPermissions, Plan};
    match declared {
        None => parent,
        Some(_) if matches!(parent, BypassPermissions | AcceptEdits | Auto | Plan) => parent,
        // The parent is not in bypass mode here: a definition cannot grant it.
        Some(BypassPermissions) => parent,
        Some(declared) => declared,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PermissionMode::{
        AcceptEdits, Auto, BypassPermissions, Default as Asking, DontAsk, Manual, Plan,
    };

    #[test]
    fn a_subagent_follows_its_parent_unless_its_definition_names_a_mode() {
        let mut modes = SubagentModes::default();
        modes.spawn("a", "main", None);
        modes.spawn("b", "main", Some("acceptEdits"));
        modes.spawn("c", "main", Some("not-a-mode"));
        assert_eq!(modes.mode_of("main", Asking), Asking);
        assert_eq!(modes.mode_of("a", DontAsk), DontAsk);
        assert_eq!(modes.mode_of("b", Asking), AcceptEdits);
        assert_eq!(modes.mode_of("c", Asking), Asking);
    }

    #[test]
    fn a_parent_that_bypasses_accepts_edits_decides_or_plans_keeps_its_own_mode() {
        for parent in [BypassPermissions, AcceptEdits, Auto, Plan] {
            for declared in [Asking, DontAsk, Plan, AcceptEdits, BypassPermissions] {
                assert_eq!(
                    inherit(parent, Some(declared)),
                    parent,
                    "{parent:?} {declared:?}"
                );
            }
        }
    }

    #[test]
    fn only_a_parent_in_bypass_mode_grants_it() {
        for parent in [Asking, Manual, DontAsk] {
            assert_eq!(inherit(parent, Some(BypassPermissions)), parent);
            assert_eq!(inherit(parent, Some(Plan)), Plan);
            assert_eq!(inherit(parent, Some(Auto)), Auto);
        }
    }

    #[test]
    fn a_nested_subagent_inherits_from_the_subagent_that_launched_it_as_it_is_now() {
        let mut modes = SubagentModes::default();
        modes.spawn("child", "main", Some("acceptEdits"));
        modes.spawn("grandchild", "child", None);
        assert_eq!(modes.mode_of("grandchild", Asking), AcceptEdits);
        assert_eq!(
            modes.mode_of("grandchild", Plan),
            Plan,
            "the main conversation went to plan mode"
        );
    }

    #[test]
    fn a_subagent_is_forgotten_at_its_end_once_the_subagents_it_launched_have_ended() {
        let mut modes = SubagentModes::default();
        modes.spawn("child", "main", Some("acceptEdits"));
        modes.spawn("grandchild", "child", None);
        modes.forget("child");
        assert_eq!(
            modes.mode_of("grandchild", Asking),
            AcceptEdits,
            "a subagent still in the background follows the one that launched it"
        );
        modes.forget("grandchild");
        assert!(modes.0.is_empty(), "{:?}", modes.0);
        modes.forget("unknown");
        modes.spawn("other", "main", None);
        modes.forget("other");
        assert!(modes.0.is_empty());
    }
}

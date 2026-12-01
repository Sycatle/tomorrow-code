//! The tools a session may use ([`crate::AgentConfig::allowed_tools`]).

use tmrw_tools::ToolRegistry;

/// A list of tool names that the registry of a session is cut down to when it is built, so that
/// the model is not announced, and cannot call, what is left out.
#[derive(Debug, Clone, Default)]
pub(crate) struct AllowedTools(Option<Vec<String>>);

impl AllowedTools {
    /// `None` allows every tool.
    pub(crate) fn new(names: Option<Vec<String>>) -> Self {
        Self(names)
    }

    pub(crate) fn allows(&self, name: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|names| names.iter().any(|allowed| allowed == name))
    }

    /// Cuts `tools` down to the allowed ones, the deferred ones and `ToolSearch` included.
    pub(crate) fn restrict(&self, tools: &mut ToolRegistry) {
        if self.0.is_some() {
            let allowed = self.clone();
            tools.retain(move |name| allowed.allows(name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_list_allows_everything_and_a_list_only_its_names() {
        assert!(AllowedTools::new(None).allows("Bash"));
        let only_read = AllowedTools::new(Some(vec!["Read".into()]));
        assert!(only_read.allows("Read"));
        assert!(!only_read.allows("Bash"));
    }
}

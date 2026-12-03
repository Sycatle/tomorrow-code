//! The one reader of the environment (decision L14-4): every `CLAUDE_CODE_X` is also read as
//! `TMRW_X`, and `TMRW_X` wins; `ANTHROPIC_*` and the others are read as they are. The crates
//! read the variables from the map this gives them, never from the process.

use std::collections::HashMap;

/// The variables of the process, the `TMRW_*` aliases folded into their `CLAUDE_CODE_*` names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Env {
    vars: HashMap<String, String>,
}

impl Env {
    const CLAUDE_CODE: &str = "CLAUDE_CODE_";
    const TMRW: &str = "TMRW_";
    /// The prefixes of the variables that change what tmrw does, which `tmrw doctor` lists.
    const TOLD: [&str; 4] = ["CLAUDE_CODE_", "TMRW_", "ANTHROPIC_", "DISABLE_"];
    /// Variables whose value is a secret: named, never shown.
    const SECRET: [&str; 4] = ["KEY", "TOKEN", "SECRET", "PASSPHRASE"];

    /// The environment of this process.
    pub fn from_process() -> Self {
        Self::new(std::env::vars().collect())
    }

    /// `vars` with each `TMRW_X` copied over `CLAUDE_CODE_X`.
    pub fn new(mut vars: HashMap<String, String>) -> Self {
        let aliases = vars
            .iter()
            .filter_map(|(name, value)| {
                let rest = name.strip_prefix(Self::TMRW)?;
                (!rest.is_empty()).then(|| (format!("{}{rest}", Self::CLAUDE_CODE), value.clone()))
            })
            .collect::<Vec<_>>();
        vars.extend(aliases);
        Self { vars }
    }

    /// The value of `name`, by its Claude Code name.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str)
    }

    /// The variables, aliases folded.
    pub fn vars(&self) -> &HashMap<String, String> {
        &self.vars
    }

    pub fn into_vars(self) -> HashMap<String, String> {
        self.vars
    }

    /// The variables set that change what tmrw does, sorted, a secret's value masked.
    pub fn active(&self) -> Vec<(String, String)> {
        let mut active = self
            .vars
            .iter()
            .filter(|(name, value)| {
                !value.is_empty() && Self::TOLD.iter().any(|prefix| name.starts_with(prefix))
            })
            .map(|(name, value)| {
                let secret = Self::SECRET.iter().any(|part| name.contains(part));
                let value = match secret {
                    true => "(set)".to_owned(),
                    false => value.clone(),
                };
                (name.clone(), value)
            })
            .collect::<Vec<_>>();
        active.sort();
        active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tmrw_name_is_read_as_its_claude_code_name_and_wins() {
        let env = Env::new(HashMap::from([
            ("CLAUDE_CODE_MAX_RETRIES".into(), "3".into()),
            ("TMRW_MAX_RETRIES".into(), "7".into()),
            ("TMRW_SIMPLE".into(), "1".into()),
            ("ANTHROPIC_API_KEY".into(), "sk".into()),
        ]));
        assert_eq!(env.get("CLAUDE_CODE_MAX_RETRIES"), Some("7"));
        assert_eq!(env.get("CLAUDE_CODE_SIMPLE"), Some("1"));
        assert!(
            env.active()
                .contains(&("ANTHROPIC_API_KEY".into(), "(set)".into()))
        );
    }
}

//! What the screen of the first launch offers beside the machine: the setups of the other coding
//! agents found on the computer, to import, and the login when no account is found. The host
//! detects and imports; the screen only lists and checks.

/// A tool whose setup was found, and the lines of what it brings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub name: String,
    pub items: Vec<String>,
}

pub trait Onboarding: Send + Sync {
    /// The tools found, each with what it brings.
    fn detected(&self) -> Vec<Detected>;

    /// Whether no account was found, so that the screen offers the login.
    fn needs_login(&self) -> bool;

    /// Imports the tools of [`Self::detected`] at the indexes `chosen`; what was done, for the
    /// user.
    fn import(&self, chosen: &[usize]) -> String;
}

impl std::fmt::Debug for dyn Onboarding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Onboarding")
    }
}

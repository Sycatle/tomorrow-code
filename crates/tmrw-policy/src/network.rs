//! What a sandboxed command may do on the network.

use crate::decision::{Ask, AskKind, Decision, Deny, DenyCause};
use crate::matching::RuleSet;
use crate::mode::Mode;
use crate::rule::Behavior;
use crate::sandbox::SandboxSettings;
use crate::web::DomainEntry;

/// `deniedDomains` and `WebFetch` deny rules refuse, `allowedDomains` and `WebFetch(domain:...)`
/// allow rules let through, and any other host is a question for the permission mode.
///
/// A snapshot of the policy when it was taken: rules added later are not seen.
#[derive(Debug, Clone)]
pub struct NetworkPolicy {
    mode: Mode,
    strict_allowlist: bool,
    allowed: Vec<DomainEntry>,
    denied: Vec<DomainEntry>,
}

impl NetworkPolicy {
    pub(crate) fn new(mode: Mode, settings: &SandboxSettings, rules: &RuleSet) -> Self {
        let entries = |listed: &[String], behavior| {
            listed
                .iter()
                .map(String::as_str)
                .chain(rules.fetch_domains(behavior))
                .map(DomainEntry::parse)
                .collect()
        };
        Self {
            mode,
            strict_allowlist: settings.strict_allowlist.on(),
            allowed: entries(&settings.allowed_domains, Behavior::Allow),
            denied: entries(&settings.denied_domains, Behavior::Deny),
        }
    }

    /// The decision for a connection to `host:port`.
    pub fn check(&self, host: &str, port: u16) -> Decision {
        let host = host
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let listed =
            |entries: &[DomainEntry]| entries.iter().any(|entry| entry.matches(&host, port));
        if listed(&self.denied) {
            return Decision::Deny(Deny::new(
                format!("{host} is denied by the sandbox network rules"),
                DenyCause::Sandbox,
            ));
        }
        if listed(&self.allowed) {
            return Decision::Allow;
        }
        let reason = format!("{host}:{port} is not in sandbox.network.allowedDomains");
        match self.strict_allowlist {
            true => Decision::Deny(Deny::new(
                format!("{reason} and strictAllowlist is on"),
                DenyCause::Sandbox,
            )),
            false => self.mode.resolve_unlisted_host(reason),
        }
    }

    /// The decision for the `allowed_domains` a Bash or Monitor call asks to open for itself:
    /// a denied host refuses the call, a host the settings do not list is put to the person with
    /// the command, and listed hosts need nothing.
    pub fn command_hosts(&self, hosts: &[String]) -> Decision {
        let mut unlisted = Vec::new();
        for host in hosts {
            match self.check(host, 443) {
                Decision::Deny(deny) => return Decision::Deny(deny),
                Decision::Allow => {}
                Decision::Ask(_) => unlisted.push(host.as_str()),
            }
        }
        match unlisted.is_empty() {
            true => Decision::Allow,
            false => Decision::Ask(Ask::new(
                format!(
                    "The command asks to reach {} with the sandbox",
                    unlisted.join(", ")
                ),
                AskKind::Mode,
            )),
        }
    }

    /// Whether `host` is in the allowed domains of the sandbox or of a `WebFetch` allow rule.
    pub fn lists(&self, host: &str) -> bool {
        let host = host
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase();
        self.allowed.iter().any(|entry| entry.matches(&host, 443))
    }

    /// The domains `WebSearch` must leave out of its results, as the API's `blocked_domains`
    /// writes them: the denied hosts of the sandbox and of the `WebFetch` deny rules, without
    /// port or `*.` (a subdomain is always included). A pattern the API cannot express is left
    /// out. Sorted, so that the tool definition is the same from one request to the next.
    pub(crate) fn blocked_search_domains(&self) -> Vec<String> {
        let mut domains = self
            .denied
            .iter()
            .filter_map(DomainEntry::blocked_search_host)
            .collect::<Vec<_>>();
        domains.sort();
        domains.dedup();
        domains
    }
}

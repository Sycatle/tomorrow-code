//! Joining the fleet by a six-digit code (decision of 2026-12-04, l.631). `tmrw daemon --join` on
//! the new machine leaves a code valid five minutes; the person types it in the System page; the
//! daemon there asks each host of `~/.ssh/config` over SSH whether it holds that code, and adds the
//! one that does to `remotes.json`. SSH stays the whole authentication: the code only says which
//! machine asked, and is spent on the first match.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// How long a code waits for the person.
const VALID: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Serialize, Deserialize)]
struct Pending {
    code: String,
    until: u64,
}

/// The code a machine waits with, in `join.json` of its state folder.
pub(crate) struct JoinCode(PathBuf);

impl JoinCode {
    pub(crate) fn new(state: &Path) -> Self {
        Self(state.join("join.json"))
    }

    /// Draws a new code and keeps it for five minutes.
    pub(crate) fn issue(&self) -> std::io::Result<String> {
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
        let code = format!("{:06}", u32::from_le_bytes(bytes) % 1_000_000);
        let pending = Pending {
            code: code.clone(),
            until: now() + VALID.as_secs(),
        };
        if let Some(parent) = self.0.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.0, serde_json::to_vec(&pending)?)?;
        Ok(code)
    }

    /// Whether `code` is the one waiting, still valid; a match spends it.
    pub(crate) fn redeem(&self, code: &str) -> bool {
        let Some(pending) = std::fs::read(&self.0)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Pending>(&bytes).ok())
        else {
            return false;
        };
        let matches = pending.code == code && now() <= pending.until;
        if matches || now() > pending.until {
            let _ = std::fs::remove_file(&self.0);
        }
        matches
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The hosts `~/.ssh/config` names, without patterns, in their order.
pub(crate) fn ssh_hosts(config: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for line in config.lines() {
        let mut words = line.split_whitespace();
        if !words
            .next()
            .is_some_and(|key| key.eq_ignore_ascii_case("host"))
        {
            continue;
        }
        for name in words {
            if !name.contains(['*', '?', '!']) && !hosts.iter().any(|known| known == name) {
                hosts.push(name.to_owned());
            }
        }
    }
    hosts
}

/// Whether `code` is a six-digit code.
pub(crate) fn well_formed(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_spent_by_its_match_and_the_hosts_skip_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let join = JoinCode::new(dir.path());
        let code = join.issue().unwrap();
        assert!(well_formed(&code));
        assert!(!join.redeem("abcdef"));
        assert!(join.redeem(&code));
        assert!(!join.redeem(&code), "spent");
        let config = "Host *\n  User me\nHost vps gpu-box\n  HostName 1.2.3.4\nhost lab-? vps\n";
        assert_eq!(ssh_hosts(config), ["vps", "gpu-box"]);
        assert!(!well_formed("12345") && !well_formed("12a456"));
    }
}

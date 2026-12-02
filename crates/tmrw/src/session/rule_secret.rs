//! Whether an allow rule looks like it holds a secret, as Claude Code 2.1.330 checks it before
//! it writes the rule to a settings file: such a rule is kept for the session only.
//!
//! The patterns of a password, a token or a key given to a command are Claude Code's. Its full
//! scanner of known token formats is not ported (#70): a few formats that cannot be mistaken
//! stand for it.

use std::sync::LazyLock;

use fancy_regex::Regex;

/// What the check found in a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuleSecret {
    None,
    /// The rule looks like it holds a secret.
    Held,
    /// A pattern could not be run on the rule: it is treated as one that holds a secret.
    Unchecked,
}

impl RuleSecret {
    /// Checks `rule`, written `Tool` or `Tool(content)`.
    pub(crate) fn of(rule: &str) -> Self {
        let text = match rule.split_once('(') {
            Some((tool, content)) => {
                format!("{tool} {}", content.strip_suffix(')').unwrap_or(content))
            }
            None => rule.to_owned(),
        };
        // A pattern that runs out of steps leaves the rule unchecked, never saved.
        let Ok(unquoted) = UNQUOTE.try_replacen(&text, 0, "$1") else {
            return Self::Unchecked;
        };
        let mut found = Self::None;
        for candidate in [text.as_str(), unquoted.as_ref()] {
            for pattern in PATTERNS.iter() {
                match pattern.is_match(candidate) {
                    Ok(true) => return Self::Held,
                    Ok(false) => {}
                    Err(_) => found = Self::Unchecked,
                }
            }
        }
        found
    }

    /// Why the rule is kept for the session only, in Claude Code's words; `None` when it may be
    /// saved.
    pub(crate) fn session_only(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Held => Some(
                "Allowed for this session only. The rule looks like it contains a secret, so it \
                 isn\u{2019}t saved to settings.",
            ),
            Self::Unchecked => Some(
                "Allowed for this session only. The rule couldn\u{2019}t be checked for secrets, \
                 so it isn\u{2019}t saved to settings.",
            ),
        }
    }
}

/// What may follow the sign before a secret: not a variable, a placeholder, a `1:2` range or a
/// 1Password reference.
const VALUE: &str = r#"(?:\$?["'])*(?!\d+:\d|op://)[^\s"'$`%*<({|;&~./=-]"#;

/// The names of a secret, without `private key`, which a flag names for a file as often.
const NAMES: &str = r"password|passwd|passphrase|_pass|(?<![a-z])(?<!--)secret(?:[_-]?key(?:_base)?)?|(?<!max[_-])(?<!min[_-])(?<!next[_-])(?<!starting[_-])(?<!page[_-])(?<!continuation[_-])token|api[_-]?key|access[_-]?key";

/// A quoted word: `'abc'` is read as `abc` too.
static UNQUOTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"'([^'\s]*[^'\s:])'(?!:\s)|'(?=-)").expect("valid pattern"));

static PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    let name = format!("(?:{NAMES}|private[_-]?key)");
    [
        format!("(?i){name}={VALUE}"),
        format!(r"(?i)\$env:\w{{0,40}}?{name}\s*=\s*{VALUE}"),
        format!(r#"(?i){name}["']\s*:\s*{VALUE}"#),
        format!(r"(?i)--(?!no-)[\w-]{{0,40}}(?:{NAMES})\s+{VALUE}"),
        format!(
            r#"(?i)--[\w-]{{0,40}}private[_-]?key\s+(?!(?=\S{{1,39}}(?:\s|$))\S*[/.]|\S{{0,300}}\.(?:pem|key|p8|p12|pfx|der)(?:["')\s]|$)){VALUE}"#
        ),
        format!(
            r"(?i)(?:authorization:\s*(?:(?:bearer|basic|token|apikey)\s+|(?!(?:bearer|basic|token|apikey)\b))|api-key:\s*|token:\s+){VALUE}"
        ),
        format!(r"\bsshpass\s+-p\s*{VALUE}"),
        format!(r"\b(?:mysql|mysqldump|mysqladmin|mariadb)\b[^|;&]{{0,400}}?\s-p{VALUE}"),
        format!(r"\bredis-cli\b[^|;&]{{0,400}}?\s(?:-a|--pass)\s+{VALUE}"),
        format!(r"\bdocker\s+login\b[^|;&]{{0,400}}?\s-p\s*{VALUE}"),
        format!(r#"\bcurl\b[^|;]{{0,400}}?\s(?:-u|--user)[\s=]*["']?[^\s:"'$]{{1,100}}:{VALUE}"#),
        // Token formats that are nothing else.
        r"\bsk-ant-[a-z]{2,6}\d{2}-[A-Za-z0-9_-]{20,}".to_owned(),
        r"\bgh[pousr]_[A-Za-z0-9]{36,}".to_owned(),
        r"\bgithub_pat_[A-Za-z0-9_]{22,}".to_owned(),
        r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b".to_owned(),
        r"\bxox[abprs]-[A-Za-z0-9-]{10,}".to_owned(),
        r"\bglpat-[A-Za-z0-9_-]{20,}".to_owned(),
        r"\bAIza[0-9A-Za-z_-]{35}".to_owned(),
        r"\bnpm_[A-Za-z0-9]{36}\b".to_owned(),
        r"\b[sr]k_live_[0-9A-Za-z]{24,}".to_owned(),
        r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}".to_owned(),
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----".to_owned(),
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).expect("valid pattern"))
    .collect()
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_that_gives_a_command_a_secret_holds_one() {
        for rule in [
            "Bash(curl -u admin:hunter2 https://example.com)",
            "Bash(mysql -u root -phunter2 db)",
            "Bash(sshpass -p hunter2 ssh host)",
            "Bash(docker login -u me -p hunter2)",
            "Bash(redis-cli -a hunter2 ping)",
            "Bash(API_KEY=abc123 npm test)",
            "Bash(deploy --api-key abc123)",
            "Bash(deploy --password 'abc123')",
            "Bash(env 'API_KEY'=abc123 npm test)",
            "Bash(curl -H 'Authorization: Bearer abc123' https://x.io)",
            "Bash(gh auth login --with-token ghp_0123456789abcdefghijklmnopqrstuvwxyzAB)",
            "Bash(aws s3 ls AKIAABCDEFGHIJKLMNOP)",
            "WebFetch(domain:x.io?token=abc)",
        ] {
            assert_eq!(RuleSecret::of(rule), RuleSecret::Held, "{rule}");
        }
    }

    #[test]
    fn a_rule_with_a_variable_a_placeholder_or_a_file_holds_none() {
        for rule in [
            "Bash(npm test:*)",
            "Bash(cargo test)",
            "Bash(curl -u admin:$PASSWORD https://example.com)",
            "Bash(deploy --api-key \"$KEY\")",
            "Bash(ssh-add --private-key ~/.ssh/id_ed25519)",
            "Bash(deploy --private-key key.pem)",
            "Bash(curl https://api.github.com/repos?max_token=5)",
            "Bash(op run --env-file x -- API_KEY=op://vault/item)",
            "Read(~/projects/**)",
            "WebFetch(domain:docs.rs)",
            "mcp__github__create_issue",
        ] {
            assert_eq!(RuleSecret::of(rule), RuleSecret::None, "{rule}");
        }
    }

    #[test]
    fn the_session_only_sentences_are_claude_codes() {
        assert_eq!(RuleSecret::None.session_only(), None);
        assert_eq!(
            RuleSecret::Held.session_only().unwrap(),
            "Allowed for this session only. The rule looks like it contains a secret, so it \
             isn’t saved to settings."
        );
        assert!(
            RuleSecret::Unchecked
                .session_only()
                .unwrap()
                .contains("couldn’t be checked for secrets")
        );
    }
}

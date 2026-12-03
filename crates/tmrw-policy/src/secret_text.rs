//! Secrets in text: the tokens of the main providers (Anthropic, OpenAI, Google, AWS, Azure,
//! GitHub, GitLab, Slack, Stripe, npm, PyPI, Hugging Face…), JWTs, PEM private keys and the
//! password of a URL (#70). Tool results are masked with it before the journal, the screen and
//! the model see them, and a rule that holds one is not written to a settings file.
//!
//! Tool output goes through it whole, so the scan is one pass of an Aho-Corasick automaton over
//! the literal each format starts with (or holds, for the few that start with free text); only a
//! hit runs the format's anchored pattern, from the hit. Text without a secret allocates nothing.

use std::ops::Range;
use std::sync::LazyLock;

use aho_corasick::{AhoCorasick, Input, MatchKind};
use regex::Regex;

/// What stands for a masked secret, after its readable start (`sk-ant-…[masked]`).
pub const MASK: &str = "\u{2026}[masked]";

/// A token format: the literals that give it away and the pattern of the whole token.
struct Format {
    /// The literals of the format. Where the secret starts with one, it stays as a readable mark.
    anchors: &'static [&'static str],
    /// How many bytes the token starts before its literal.
    back: usize,
    /// The token, from its first byte. A capture group, when there is one, is the secret: the
    /// rest is the context that tells it (`://user:`, `AccountKey=`).
    pattern: &'static str,
    /// Whether the token must not follow a letter, a digit or `_`.
    word: bool,
}

impl Format {
    const fn token(anchors: &'static [&'static str], pattern: &'static str) -> Self {
        Self {
            anchors,
            back: 0,
            pattern,
            word: true,
        }
    }

    const fn context(anchors: &'static [&'static str], pattern: &'static str) -> Self {
        Self {
            anchors,
            back: 0,
            pattern,
            word: false,
        }
    }
}

/// The formats, by the first literal that may find them: a hit tries every format of its literal.
const FORMATS: &[Format] = &[
    // Anthropic: API, admin and OAuth keys. Before OpenAI's `sk-`.
    Format::token(&["sk-ant-"], r"sk-ant-[A-Za-z0-9_-]{20,}"),
    // OpenAI: project, service account and admin keys, and the user keys before them.
    Format::token(
        &["sk-"],
        r"sk-(?:(?:proj|svcacct|admin)-[A-Za-z0-9_-]{20,}|[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20}|[A-Za-z0-9]{48}(?-u:\b))",
    ),
    // Google: API key, OAuth client secret and access token.
    Format::token(&["AIza"], r"AIza[0-9A-Za-z_-]{35}"),
    Format::token(&["GOCSPX-"], r"GOCSPX-[A-Za-z0-9_-]{28}"),
    Format::token(&["ya29."], r"ya29\.[0-9A-Za-z_-]{20,}"),
    // AWS: access key id, then the secret key and session token by their names.
    Format::token(
        &["AKIA", "ASIA", "ABIA", "ACCA", "A3T"],
        r"(?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z2-7]{16}(?-u:\b)",
    ),
    Format::context(
        &[
            "aws_secret_access_key",
            "AWS_SECRET_ACCESS_KEY",
            "SecretAccessKey",
        ],
        r#"(?:aws_secret_access_key|AWS_SECRET_ACCESS_KEY|SecretAccessKey)["']?\s*[:=]\s*["']?([A-Za-z0-9/+]{40})"#,
    ),
    Format::context(
        &["aws_session_token", "AWS_SESSION_TOKEN", "SessionToken"],
        r#"(?:aws_session_token|AWS_SESSION_TOKEN|SessionToken)["']?\s*[:=]\s*["']?([A-Za-z0-9/+=]{100,})"#,
    ),
    // Azure: storage and service bus keys of a connection string, and the client secret of an
    // app, found by its `Q~` four characters in.
    Format::context(
        &["AccountKey=", "SharedAccessKey="],
        r"(?:AccountKey|SharedAccessKey)=([A-Za-z0-9+/]{40,}={0,2})",
    ),
    Format {
        anchors: &["Q~"],
        back: 4,
        pattern: r"[A-Za-z0-9_~.]{3}[0-9]Q~[A-Za-z0-9_~.-]{31,34}",
        word: true,
    },
    // GitHub.
    Format::token(
        &["ghp_", "gho_", "ghu_", "ghs_", "ghr_"],
        r"gh[pousr]_[A-Za-z0-9]{36,}",
    ),
    Format::token(&["github_pat_"], r"github_pat_[A-Za-z0-9_]{22,}"),
    // GitLab.
    Format::token(
        &[
            "glpat-", "gldt-", "glrt-", "gloas-", "glptt-", "glagent-", "glimt-", "glsoat-",
            "glcbt-", "glft-", "glffct-",
        ],
        r"gl(?:pat|dt|rt|oas|ptt|agent|imt|soat|cbt|ft|ffct)-[A-Za-z0-9_-]{20,}",
    ),
    // Slack: tokens, app tokens and webhooks.
    Format::token(
        &[
            "xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-", "xoxe-", "xoxe.",
        ],
        r"xox[abprse](?:\.xox[a-z])?-[0-9A-Za-z-]{10,}",
    ),
    Format::token(&["xapp-"], r"xapp-[0-9]-[A-Za-z0-9-]{20,}"),
    Format::context(
        &["hooks.slack.com/"],
        r"hooks\.slack\.com/(?:services|workflows|triggers)/[A-Za-z0-9+/_-]{40,}",
    ),
    // Stripe: secret and restricted keys, webhook secrets.
    Format::token(
        &[
            "sk_live_", "sk_test_", "sk_prod_", "rk_live_", "rk_test_", "rk_prod_",
        ],
        r"[sr]k_(?:live|test|prod)_[A-Za-z0-9]{10,99}",
    ),
    Format::token(&["whsec_"], r"whsec_[A-Za-z0-9+/=]{32,}"),
    // Package registries.
    Format::token(&["npm_"], r"npm_[A-Za-z0-9]{36}"),
    Format::token(&["pypi-"], r"pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{50,}"),
    // Hugging Face.
    Format::token(&["hf_"], r"hf_[A-Za-z]{34}"),
    Format::token(&["api_org_"], r"api_org_[A-Za-z]{34}"),
    // Other hosts with a token of their own.
    Format::token(
        &["dop_v1_", "doo_v1_", "dor_v1_"],
        r"do[por]_v1_[a-f0-9]{64}",
    ),
    Format::token(&["sb_secret_"], r"sb_secret_[A-Za-z0-9_-]{20,}"),
    Format::token(&["sbp_"], r"sbp_[a-f0-9]{40}"),
    Format::token(&["SG."], r"SG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}"),
    Format::token(&["dapi"], r"dapi[a-f0-9]{32}"),
    Format::token(
        &["shpat_", "shpss_", "shpca_", "shppa_"],
        r"shp(?:at|ss|ca|pa)_[a-fA-F0-9]{32}",
    ),
    Format::token(&["glc_"], r"glc_[A-Za-z0-9+/]{32,400}={0,2}"),
    Format::token(&["glsa_"], r"glsa_[A-Za-z0-9]{32}_[A-Fa-f0-9]{8}"),
    Format::token(&["sntryu_"], r"sntryu_[a-f0-9]{64}"),
    Format::token(&["sntrys_"], r"sntrys_eyJ[A-Za-z0-9+/=_]{50,}"),
    Format::token(&["lin_api_"], r"lin_api_[A-Za-z0-9]{40}"),
    Format::token(&["PMAK-"], r"PMAK-[a-fA-F0-9]{24}-[a-fA-F0-9]{34}"),
    Format::token(&["pul-"], r"pul-[a-f0-9]{40}"),
    Format {
        anchors: &[".atlasv1."],
        back: 14,
        pattern: r"[A-Za-z0-9]{14}\.atlasv1\.[A-Za-z0-9_=-]{60,70}",
        word: true,
    },
    // A bearer token in a header, before the JWT it often is.
    Format::context(
        &["Bearer ", "bearer "],
        r"[Bb]earer ([A-Za-z0-9._~+/-]{20,}=*)",
    ),
    // A JWT.
    Format::token(
        &["eyJ"],
        r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]*",
    ),
    // A PEM private key, whole; without its end line (output cut short), the rest of the text.
    Format::context(
        &["-----BEGIN"],
        r"-----BEGIN[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----((?s:.*?)-----END[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----|(?s:.*))",
    ),
    // The password of a URL, not a variable, a placeholder or one already masked.
    Format::context(
        &["://"],
        r#"://[^\s/?#@:"'<>]{0,256}:([^\s/?#@"'<>$*%{\u{2026}][^\s/?#@"'<>]{0,255})@"#,
    ),
];

/// A format ready to run: its anchored pattern.
struct Check {
    regex: Regex,
    back: usize,
    word: bool,
}

/// A secret found in a text.
struct Found {
    /// The bytes masked.
    secret: Range<usize>,
    /// How many of them stay, as a readable mark.
    mark: usize,
    /// The end of the whole match, where the scan goes on.
    end: usize,
}

/// The scanner. One per process: [`SecretScanner::shared`].
pub struct SecretScanner {
    anchors: AhoCorasick,
    /// The checks of each anchor, in the order of [`FORMATS`].
    by_anchor: Vec<Vec<usize>>,
    checks: Vec<Check>,
}

static SHARED: LazyLock<SecretScanner> = LazyLock::new(SecretScanner::new);

impl SecretScanner {
    /// The scanner of the process, built on first use.
    pub fn shared() -> &'static Self {
        &SHARED
    }

    fn new() -> Self {
        let mut literals: Vec<&'static str> = Vec::new();
        let mut by_anchor: Vec<Vec<usize>> = Vec::new();
        let mut checks = Vec::with_capacity(FORMATS.len());
        for (index, format) in FORMATS.iter().enumerate() {
            for anchor in format.anchors {
                match literals.iter().position(|known| known == anchor) {
                    Some(at) => by_anchor[at].push(index),
                    None => {
                        literals.push(anchor);
                        by_anchor.push(vec![index]);
                    }
                }
            }
            checks.push(Check {
                regex: Regex::new(&format!("^(?:{})", format.pattern))
                    .expect("valid secret pattern"),
                back: format.back,
                word: format.word,
            });
        }
        let anchors = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostFirst)
            .build(&literals)
            .expect("valid anchors");
        Self {
            anchors,
            by_anchor,
            checks,
        }
    }

    /// Whether `text` holds a secret.
    pub fn holds_secret(&self, text: &str) -> bool {
        self.next(text, 0).is_some()
    }

    /// Masks the secrets of `text` in place, each after its readable start, and returns how
    /// many it masked. `text` is left untouched, and nothing is allocated, when it holds none.
    pub fn mask(&self, text: &mut String) -> usize {
        let Some(first) = self.next(text, 0) else {
            return 0;
        };
        let mut masked = String::with_capacity(text.len());
        let mut copied = 0;
        let mut count = 0;
        let mut found = Some(first);
        while let Some(secret) = found {
            masked.push_str(&text[copied..secret.secret.start + secret.mark]);
            masked.push_str(MASK);
            copied = secret.secret.end;
            count += 1;
            found = self.next(text, secret.end);
        }
        masked.push_str(&text[copied..]);
        *text = masked;
        count
    }

    /// The first secret that starts at or after `from`.
    fn next(&self, text: &str, from: usize) -> Option<Found> {
        let bytes = text.as_bytes();
        let mut at = from;
        while let Some(hit) = self.anchors.find(Input::new(bytes).span(at..bytes.len())) {
            let anchor = hit.start();
            for &index in &self.by_anchor[hit.pattern().as_usize()] {
                let check = &self.checks[index];
                let Some(start) = anchor.checked_sub(check.back) else {
                    continue;
                };
                if start < from
                    || !text.is_char_boundary(start)
                    || (check.word && start > 0 && is_word(bytes[start - 1]))
                {
                    continue;
                }
                let Some(whole) = check.regex.find(&text[start..]) else {
                    continue;
                };
                let end = start + whole.end();
                let secret = match check.regex.captures_len() {
                    1 => start..end,
                    _ => check
                        .regex
                        .captures(&text[start..])
                        .and_then(|groups| groups.get(1))
                        .map_or(start..end, |group| {
                            start + group.start()..start + group.end()
                        }),
                };
                let mark = match secret.start == anchor {
                    true => hit.len(),
                    false => 0,
                };
                return Some(Found { secret, mark, end });
            }
            at = anchor + 1;
        }
        None
    }
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake secret: `prefix`, then `len` characters of `alphabet` in a fixed order. Built at
    /// run time, so that no literal of the source has a token's form.
    fn fake(prefix: &str, alphabet: &str, len: usize) -> String {
        let alphabet = alphabet.as_bytes();
        let body: String = (0..len)
            .map(|i| alphabet[(i * 7 + 3) % alphabet.len()] as char)
            .collect();
        [prefix, &body].concat()
    }

    const ALNUM: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const HEX: &str = "0123456789abcdef";
    const UPPER32: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

    /// One fake secret of each format, with the mark its masking keeps.
    fn corpus() -> Vec<(String, &'static str)> {
        let jwt = [
            &fake("eyJ", ALNUM, 20),
            ".",
            &fake("eyJ", ALNUM, 30),
            ".",
            &fake("", ALNUM, 43),
        ]
        .concat();
        let pem = [
            "-----",
            "BEGIN RSA PRIVATE KEY-----\n",
            &fake("MII", ALNUM, 64),
            "\n",
            &fake("", ALNUM, 40),
            "\n-----",
            "END RSA PRIVATE KEY-----",
        ]
        .concat();
        vec![
            (fake("sk-ant-api03-", ALNUM, 93), "sk-ant-"),
            (fake("sk-ant-oat01-", ALNUM, 60), "sk-ant-"),
            (fake("sk-proj-", ALNUM, 120), "sk-"),
            (fake("sk-", ALNUM, 48), "sk-"),
            (fake("AIza", ALNUM, 35), "AIza"),
            (fake("GOCSPX-", ALNUM, 28), "GOCSPX-"),
            (fake("ya29.", ALNUM, 60), "ya29."),
            (fake("AKIA", UPPER32, 16), "AKIA"),
            (fake("ASIA", UPPER32, 16), "ASIA"),
            (fake("ghp_", ALNUM, 36), "ghp_"),
            (fake("ghs_", ALNUM, 36), "ghs_"),
            (fake("github_pat_", ALNUM, 82), "github_pat_"),
            (fake("glpat-", ALNUM, 20), "glpat-"),
            (fake("glrt-", ALNUM, 24), "glrt-"),
            (fake("xoxb-", HEX, 12) + "-" + &fake("", ALNUM, 24), "xoxb-"),
            (fake("xapp-1-", ALNUM, 40), "xapp-"),
            (fake("sk_live_", ALNUM, 24), "sk_live_"),
            (fake("rk_test_", ALNUM, 24), "rk_test_"),
            (fake("whsec_", ALNUM, 32), "whsec_"),
            (fake("npm_", ALNUM, 36), "npm_"),
            (fake("pypi-AgEIcHlwaS5vcmc", ALNUM, 60), "pypi-"),
            (fake("hf_", LETTERS, 34), "hf_"),
            (fake("dop_v1_", HEX, 64), "dop_v1_"),
            (fake("sb_secret_", ALNUM, 32), "sb_secret_"),
            (fake("SG.", ALNUM, 22) + &fake(".", ALNUM, 43), "SG."),
            (fake("dapi", HEX, 32), "dapi"),
            (fake("shpat_", HEX, 32), "shpat_"),
            (fake("lin_api_", ALNUM, 40), "lin_api_"),
            (jwt, "eyJ"),
        ]
        .into_iter()
        .chain([(pem, "")])
        .collect()
    }

    #[test]
    fn every_format_of_the_corpus_is_masked_after_its_mark() {
        let scanner = SecretScanner::shared();
        for (secret, mark) in corpus() {
            let mut text = format!("before {secret} after");
            assert!(scanner.holds_secret(&text), "{secret}");
            assert_eq!(scanner.mask(&mut text), 1, "{secret}");
            let shown = match secret.starts_with("-----") {
                true => format!("before -----BEGIN RSA PRIVATE KEY-----{MASK} after"),
                false => format!("before {mark}{MASK} after"),
            };
            assert_eq!(text, shown, "{secret}");
        }
    }

    #[test]
    fn a_secret_in_its_context_is_masked_and_the_context_stays() {
        let scanner = SecretScanner::shared();
        let aws = fake("", ALNUM, 40);
        let azure = fake("", ALNUM, 86) + "==";
        let bearer = fake("", ALNUM, 32);
        for (text, shown) in [
            (
                "postgres://admin:hunter2@db.local:5432/app".to_owned(),
                format!("postgres://admin:{MASK}@db.local:5432/app"),
            ),
            (
                "redis://:s3cr3t@cache:6379".to_owned(),
                format!("redis://:{MASK}@cache:6379"),
            ),
            (
                format!("aws_secret_access_key = {aws}\n"),
                format!("aws_secret_access_key = {MASK}\n"),
            ),
            (
                format!("\"SecretAccessKey\": \"{aws}\","),
                format!("\"SecretAccessKey\": \"{MASK}\","),
            ),
            (
                format!("DefaultEndpointsProtocol=https;AccountKey={azure};EndpointSuffix=x"),
                format!("DefaultEndpointsProtocol=https;AccountKey={MASK};EndpointSuffix=x"),
            ),
            (
                format!("Authorization: Bearer {bearer}"),
                format!("Authorization: Bearer {MASK}"),
            ),
        ] {
            let mut masked = text.clone();
            assert_eq!(scanner.mask(&mut masked), 1, "{text}");
            assert_eq!(masked, shown);
        }
    }

    #[test]
    fn an_azure_client_secret_is_found_by_its_middle() {
        let secret = fake("abc8Q~", ALNUM, 34);
        let mut text = format!("client_secret: {secret}");
        assert_eq!(SecretScanner::shared().mask(&mut text), 1);
        assert_eq!(text, format!("client_secret: {MASK}"));
    }

    #[test]
    fn a_pem_key_without_its_end_masks_the_rest() {
        let mut text = ["-----", "BEGIN PRIVATE KEY-----\n", &fake("", ALNUM, 64)].concat();
        assert_eq!(SecretScanner::shared().mask(&mut text), 1);
        assert_eq!(text, format!("-----BEGIN PRIVATE KEY-----{MASK}"));
    }

    #[test]
    fn several_secrets_are_counted_and_masking_twice_changes_nothing() {
        let scanner = SecretScanner::shared();
        let (github, npm) = (fake("ghp_", ALNUM, 36), fake("npm_", ALNUM, 36));
        let mut text = format!("{github}\n{npm} and https://u:p@x.io/\n{github}");
        assert_eq!(scanner.mask(&mut text), 4);
        assert_eq!(
            text,
            format!("ghp_{MASK}\nnpm_{MASK} and https://u:{MASK}@x.io/\nghp_{MASK}")
        );
        let again = text.clone();
        assert_eq!(scanner.mask(&mut text), 0);
        assert_eq!(text, again);
        assert!(!scanner.holds_secret(&text));
    }

    #[test]
    fn text_without_a_secret_is_left_as_it_is() {
        let scanner = SecretScanner::shared();
        for text in [
            "",
            "cargo test -p tmrw-policy",
            "https://docs.rs/regex/latest/regex/ and http://localhost:8080/x",
            "git clone git@github.com:owner/repo.git",
            "postgres://user:$PASSWORD@db/app and https://u:${TOKEN}@x.io",
            "mask-ant-and task-proj-like words, desk-123",
            "sk-short and ghp_short and AKIA1234 and eyJhbGciOiJ",
            "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----",
            "Bearer token authentication and the bearer of news",
            "Ünïcödé text with … and an sk- inside",
            "mytask_ghp_ is not a token",
        ] {
            let mut same = text.to_owned();
            assert_eq!(scanner.mask(&mut same), 0, "{text}");
            assert_eq!(same, text);
        }
    }

    #[test]
    fn a_token_glued_to_a_word_is_not_one() {
        let mut text = format!("x{}", fake("ghp_", ALNUM, 36));
        assert_eq!(SecretScanner::shared().mask(&mut text), 0);
    }
}

//! Secrets in text: the tokens of the main providers (Anthropic, OpenAI, Google, AWS, Azure,
//! GitHub, GitLab, Slack, Stripe, npm, PyPI, Hugging Face…), JWTs, PEM private keys and the
//! password of a URL (#70). Tool results are masked with it before the journal, the screen and
//! the model see them, and a rule that holds one is not written to a settings file.
//!
//! Tool output goes through it whole, so the scan is one pass over the literal each format starts
//! with (or holds, for the few that start with free text); only a hit runs the format's shape,
//! from the hit. Text without a secret allocates nothing.
//!
//! A shape is a small matcher written by hand, each read as the regex it stands for: compiled
//! regexes held 2.3 MB of heap in every process, and as much again in caches once they ran.

use std::ops::Range;
use std::sync::LazyLock;

/// What stands for a masked secret, after its readable start (`sk-ant-…[masked]`).
pub const MASK: &str = "\u{2026}[masked]";

/// The shape of a token, from its first byte: consumes it through a [`Cursor`], or fails.
type Shape = fn(&mut Cursor<'_>) -> Option<()>;

/// A token format: the literals that give it away and the shape of the whole token.
struct Format {
    /// The literals of the format. Where the secret starts with one, it stays as a readable mark.
    anchors: &'static [&'static str],
    /// How many bytes the token starts before its literal.
    back: usize,
    /// The token, from its first byte. What it marks with [`Cursor::secret`], when it does, is the
    /// secret: the rest is the context that tells it (`://user:`, `AccountKey=`).
    shape: Shape,
    /// Whether the token must not follow a letter, a digit or `_`.
    word: bool,
}

impl Format {
    const fn token(anchors: &'static [&'static str], shape: Shape) -> Self {
        Self {
            anchors,
            back: 0,
            shape,
            word: true,
        }
    }

    const fn context(anchors: &'static [&'static str], shape: Shape) -> Self {
        Self {
            anchors,
            back: 0,
            shape,
            word: false,
        }
    }
}

/// No upper bound on a run (`{20,}`).
const MANY: usize = usize::MAX;

const TOKEN: Class = Class::of("A-Za-z0-9_-");
const ALNUM: Class = Class::of("A-Za-z0-9");
const ALNUM_DASH: Class = Class::of("0-9A-Za-z-");
const WORD: Class = Class::of("A-Za-z0-9_");
const LETTERS: Class = Class::of("A-Za-z");
const LOWER: Class = Class::of("a-z");
const DIGIT: Class = Class::of("0-9");
const UPPER_DIGIT: Class = Class::of("A-Z0-9");
const BASE32: Class = Class::of("A-Z2-7");
const BASE64: Class = Class::of("A-Za-z0-9+/");
const BASE64_PAD: Class = Class::of("A-Za-z0-9/+=");
const BASE64_URL: Class = Class::of("A-Za-z0-9+/=_");
const HEX: Class = Class::of("a-fA-F0-9");
const HEX_LOWER: Class = Class::of("a-f0-9");
const PAD: Class = Class::of("=");
const QUOTE: Class = Class::of("\"'");
const ASSIGN: Class = Class::of(":=");
const AZURE_HEAD: Class = Class::of("A-Za-z0-9_~.");
const AZURE_TAIL: Class = Class::of("A-Za-z0-9_~.-");
const SLACK_HOOK: Class = Class::of("A-Za-z0-9+/_-");
const ATLAS: Class = Class::of("A-Za-z0-9_=-");
const BEARER: Class = Class::of("A-Za-z0-9._~+/-");
const KEY_LABEL: Class = Class::of(" A-Z0-9_-");

/// The formats, by the first literal that may find them: a hit tries every format of its literal.
/// Each shape is followed by the regex it matches like.
const FORMATS: &[Format] = &[
    // Anthropic: API, admin and OAuth keys. Before OpenAI's `sk-`.
    // sk-ant-[A-Za-z0-9_-]{20,}
    Format::token(&["sk-ant-"], |c| {
        c.literal("sk-ant-")?;
        c.run(TOKEN, 20, MANY)
    }),
    // OpenAI: project, service account and admin keys, and the user keys before them.
    // sk-(?:(?:proj|svcacct|admin)-[A-Za-z0-9_-]{20,}
    //    |[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20}|[A-Za-z0-9]{48}(?-u:\b))
    Format::token(&["sk-"], |c| {
        c.literal("sk-")?;
        c.first(&[
            |c| {
                c.one_of(&["proj-", "svcacct-", "admin-"])?;
                c.run(TOKEN, 20, MANY)
            },
            |c| {
                c.run(ALNUM, 20, 20)?;
                c.literal("T3BlbkFJ")?;
                c.run(ALNUM, 20, 20)
            },
            |c| {
                c.run(ALNUM, 48, 48)?;
                c.boundary()
            },
        ])
    }),
    // Google: API key, OAuth client secret and access token.
    // AIza[0-9A-Za-z_-]{35}
    Format::token(&["AIza"], |c| {
        c.literal("AIza")?;
        c.run(TOKEN, 35, 35)
    }),
    // GOCSPX-[A-Za-z0-9_-]{28}
    Format::token(&["GOCSPX-"], |c| {
        c.literal("GOCSPX-")?;
        c.run(TOKEN, 28, 28)
    }),
    // ya29\.[0-9A-Za-z_-]{20,}
    Format::token(&["ya29."], |c| {
        c.literal("ya29.")?;
        c.run(TOKEN, 20, MANY)
    }),
    // AWS: access key id, then the secret key and session token by their names.
    // (?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z2-7]{16}(?-u:\b)
    Format::token(&["AKIA", "ASIA", "ABIA", "ACCA", "A3T"], |c| {
        c.first(&[
            |c| {
                c.literal("A3T")?;
                c.run(UPPER_DIGIT, 1, 1)
            },
            |c| c.one_of(&["AKIA", "ASIA", "ABIA", "ACCA"]),
        ])?;
        c.run(BASE32, 16, 16)?;
        c.boundary()
    }),
    // (?:aws_secret_access_key|AWS_SECRET_ACCESS_KEY|SecretAccessKey)["']?\s*[:=]\s*["']?
    // ([A-Za-z0-9/+]{40})
    Format::context(
        &[
            "aws_secret_access_key",
            "AWS_SECRET_ACCESS_KEY",
            "SecretAccessKey",
        ],
        |c| {
            c.one_of(&[
                "aws_secret_access_key",
                "AWS_SECRET_ACCESS_KEY",
                "SecretAccessKey",
            ])?;
            c.assignment()?;
            c.secret(|c| c.run(BASE64, 40, 40))
        },
    ),
    // (?:aws_session_token|AWS_SESSION_TOKEN|SessionToken)["']?\s*[:=]\s*["']?
    // ([A-Za-z0-9/+=]{100,})
    Format::context(
        &["aws_session_token", "AWS_SESSION_TOKEN", "SessionToken"],
        |c| {
            c.one_of(&["aws_session_token", "AWS_SESSION_TOKEN", "SessionToken"])?;
            c.assignment()?;
            c.secret(|c| c.run(BASE64_PAD, 100, MANY))
        },
    ),
    // Azure: storage and service bus keys of a connection string, and the client secret of an
    // app, found by its `Q~` four characters in.
    // (?:AccountKey|SharedAccessKey)=([A-Za-z0-9+/]{40,}={0,2})
    Format::context(&["AccountKey=", "SharedAccessKey="], |c| {
        c.one_of(&["AccountKey=", "SharedAccessKey="])?;
        c.secret(|c| {
            c.run(BASE64, 40, MANY)?;
            c.run(PAD, 0, 2)
        })
    }),
    // [A-Za-z0-9_~.]{3}[0-9]Q~[A-Za-z0-9_~.-]{31,34}
    Format {
        anchors: &["Q~"],
        back: 4,
        shape: |c| {
            c.run(AZURE_HEAD, 3, 3)?;
            c.run(DIGIT, 1, 1)?;
            c.literal("Q~")?;
            c.run(AZURE_TAIL, 31, 34)
        },
        word: true,
    },
    // GitHub.
    // gh[pousr]_[A-Za-z0-9]{36,}
    Format::token(&["ghp_", "gho_", "ghu_", "ghs_", "ghr_"], |c| {
        c.one_of(&["ghp_", "gho_", "ghu_", "ghs_", "ghr_"])?;
        c.run(ALNUM, 36, MANY)
    }),
    // github_pat_[A-Za-z0-9_]{22,}
    Format::token(&["github_pat_"], |c| {
        c.literal("github_pat_")?;
        c.run(WORD, 22, MANY)
    }),
    // GitLab.
    // gl(?:pat|dt|rt|oas|ptt|agent|imt|soat|cbt|ft|ffct)-[A-Za-z0-9_-]{20,}
    Format::token(GITLAB, |c| {
        c.one_of(GITLAB)?;
        c.run(TOKEN, 20, MANY)
    }),
    // Slack: tokens, app tokens and webhooks.
    // xox[abprse](?:\.xox[a-z])?-[0-9A-Za-z-]{10,}
    Format::token(
        &[
            "xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-", "xoxe-", "xoxe.",
        ],
        |c| {
            c.one_of(&["xoxa", "xoxb", "xoxp", "xoxr", "xoxs", "xoxe"])?;
            c.optional(|c| {
                c.literal(".xox")?;
                c.run(LOWER, 1, 1)
            });
            c.literal("-")?;
            c.run(ALNUM_DASH, 10, MANY)
        },
    ),
    // xapp-[0-9]-[A-Za-z0-9-]{20,}
    Format::token(&["xapp-"], |c| {
        c.literal("xapp-")?;
        c.run(DIGIT, 1, 1)?;
        c.literal("-")?;
        c.run(ALNUM_DASH, 20, MANY)
    }),
    // hooks\.slack\.com/(?:services|workflows|triggers)/[A-Za-z0-9+/_-]{40,}
    Format::context(&["hooks.slack.com/"], |c| {
        c.literal("hooks.slack.com/")?;
        c.one_of(&["services/", "workflows/", "triggers/"])?;
        c.run(SLACK_HOOK, 40, MANY)
    }),
    // Stripe: secret and restricted keys, webhook secrets.
    // [sr]k_(?:live|test|prod)_[A-Za-z0-9]{10,99}
    Format::token(STRIPE, |c| {
        c.one_of(STRIPE)?;
        c.run(ALNUM, 10, 99)
    }),
    // whsec_[A-Za-z0-9+/=]{32,}
    Format::token(&["whsec_"], |c| {
        c.literal("whsec_")?;
        c.run(BASE64_PAD, 32, MANY)
    }),
    // Package registries.
    // npm_[A-Za-z0-9]{36}
    Format::token(&["npm_"], |c| {
        c.literal("npm_")?;
        c.run(ALNUM, 36, 36)
    }),
    // pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{50,}
    Format::token(&["pypi-"], |c| {
        c.literal("pypi-AgEIcHlwaS5vcmc")?;
        c.run(TOKEN, 50, MANY)
    }),
    // Hugging Face.
    // hf_[A-Za-z]{34}
    Format::token(&["hf_"], |c| {
        c.literal("hf_")?;
        c.run(LETTERS, 34, 34)
    }),
    // api_org_[A-Za-z]{34}
    Format::token(&["api_org_"], |c| {
        c.literal("api_org_")?;
        c.run(LETTERS, 34, 34)
    }),
    // Other hosts with a token of their own.
    // do[por]_v1_[a-f0-9]{64}
    Format::token(&["dop_v1_", "doo_v1_", "dor_v1_"], |c| {
        c.one_of(&["dop_v1_", "doo_v1_", "dor_v1_"])?;
        c.run(HEX_LOWER, 64, 64)
    }),
    // sb_secret_[A-Za-z0-9_-]{20,}
    Format::token(&["sb_secret_"], |c| {
        c.literal("sb_secret_")?;
        c.run(TOKEN, 20, MANY)
    }),
    // sbp_[a-f0-9]{40}
    Format::token(&["sbp_"], |c| {
        c.literal("sbp_")?;
        c.run(HEX_LOWER, 40, 40)
    }),
    // SG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}
    Format::token(&["SG."], |c| {
        c.literal("SG.")?;
        c.run(TOKEN, 22, 22)?;
        c.literal(".")?;
        c.run(TOKEN, 43, 43)
    }),
    // dapi[a-f0-9]{32}
    Format::token(&["dapi"], |c| {
        c.literal("dapi")?;
        c.run(HEX_LOWER, 32, 32)
    }),
    // shp(?:at|ss|ca|pa)_[a-fA-F0-9]{32}
    Format::token(&["shpat_", "shpss_", "shpca_", "shppa_"], |c| {
        c.one_of(&["shpat_", "shpss_", "shpca_", "shppa_"])?;
        c.run(HEX, 32, 32)
    }),
    // glc_[A-Za-z0-9+/]{32,400}={0,2}
    Format::token(&["glc_"], |c| {
        c.literal("glc_")?;
        c.run(BASE64, 32, 400)?;
        c.run(PAD, 0, 2)
    }),
    // glsa_[A-Za-z0-9]{32}_[A-Fa-f0-9]{8}
    Format::token(&["glsa_"], |c| {
        c.literal("glsa_")?;
        c.run(ALNUM, 32, 32)?;
        c.literal("_")?;
        c.run(HEX, 8, 8)
    }),
    // sntryu_[a-f0-9]{64}
    Format::token(&["sntryu_"], |c| {
        c.literal("sntryu_")?;
        c.run(HEX_LOWER, 64, 64)
    }),
    // sntrys_eyJ[A-Za-z0-9+/=_]{50,}
    Format::token(&["sntrys_"], |c| {
        c.literal("sntrys_eyJ")?;
        c.run(BASE64_URL, 50, MANY)
    }),
    // lin_api_[A-Za-z0-9]{40}
    Format::token(&["lin_api_"], |c| {
        c.literal("lin_api_")?;
        c.run(ALNUM, 40, 40)
    }),
    // PMAK-[a-fA-F0-9]{24}-[a-fA-F0-9]{34}
    Format::token(&["PMAK-"], |c| {
        c.literal("PMAK-")?;
        c.run(HEX, 24, 24)?;
        c.literal("-")?;
        c.run(HEX, 34, 34)
    }),
    // pul-[a-f0-9]{40}
    Format::token(&["pul-"], |c| {
        c.literal("pul-")?;
        c.run(HEX_LOWER, 40, 40)
    }),
    // [A-Za-z0-9]{14}\.atlasv1\.[A-Za-z0-9_=-]{60,70}
    Format {
        anchors: &[".atlasv1."],
        back: 14,
        shape: |c| {
            c.run(ALNUM, 14, 14)?;
            c.literal(".atlasv1.")?;
            c.run(ATLAS, 60, 70)
        },
        word: true,
    },
    // A bearer token in a header, before the JWT it often is.
    // [Bb]earer ([A-Za-z0-9._~+/-]{20,}=*)
    Format::context(&["Bearer ", "bearer "], |c| {
        c.one_of(&["Bearer ", "bearer "])?;
        c.secret(|c| {
            c.run(BEARER, 20, MANY)?;
            c.run(PAD, 0, MANY)
        })
    }),
    // A JWT.
    // eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]*
    Format::token(&["eyJ"], |c| {
        c.literal("eyJ")?;
        c.run(TOKEN, 10, MANY)?;
        c.literal(".")?;
        c.run(TOKEN, 10, MANY)?;
        c.literal(".")?;
        c.run(TOKEN, 0, MANY)
    }),
    // A PEM private key, whole; without its end line (output cut short), the rest of the text.
    // -----BEGIN<label>((?s:.*?)-----END<label>|(?s:.*)),
    // with <label> = [ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----
    Format::context(&["-----BEGIN"], |c| {
        c.literal("-----BEGIN")?;
        c.key_label()?;
        c.secret(Cursor::key_body)
    }),
    // The password of a URL, not a variable, a placeholder or one already masked.
    // ://[^\s/?#@:"'<>]{0,256}:([^\s/?#@"'<>$*%{\u{2026}][^\s/?#@"'<>]{0,255})@
    Format::context(&["://"], |c| {
        c.literal("://")?;
        c.chars(url_user, 0, 256)?;
        c.literal(":")?;
        c.secret(|c| {
            c.chars(password_start, 1, 1)?;
            c.chars(password, 0, 255)
        })?;
        c.literal("@")
    }),
    // A value given to a name that says it is a secret (`password=…`, `"api_key": "…"`), not a
    // variable, a placeholder or a mask. Last: a value that starts like a token of a format
    // above is left to it, which keeps its readable mark.
    // (?:password|…)["']?\s*[:=]\s*["']?([^\s;&,"'$*%{<\u{2026}][^\s;&,"']*)
    Format::context(ASSIGNED, |c| {
        c.one_of(ASSIGNED)?;
        c.assignment()?;
        c.secret(|c| {
            c.chars(assigned_start, 1, 1)?;
            c.chars(assigned, 0, MANY)
        })
    }),
];

/// The names, or ends of names, whose value is a secret: Claude Code's `password`, `passwd`,
/// `secret`, `token`, `api_key`, `access_key`, `private_key` and `credential`, in their usual
/// spellings.
const ASSIGNED: &[&str] = &[
    "password",
    "Password",
    "PASSWORD",
    "passwd",
    "PASSWD",
    "secret",
    "Secret",
    "SECRET",
    "token",
    "Token",
    "TOKEN",
    "credential",
    "Credential",
    "CREDENTIAL",
    "api_key",
    "api-key",
    "apikey",
    "apiKey",
    "ApiKey",
    "API_KEY",
    "APIKEY",
    "access_key",
    "accessKey",
    "AccessKey",
    "ACCESS_KEY",
    "private_key",
    "privateKey",
    "PrivateKey",
    "PRIVATE_KEY",
];

/// The index of the assigned value in [`FORMATS`]: the last.
const ASSIGNED_FORMAT: usize = FORMATS.len() - 1;

/// `[^\s;&,"']`: a character of an assigned value.
fn assigned(character: char) -> bool {
    !character.is_whitespace() && !matches!(character, ';' | '&' | ',' | '"' | '\'')
}

/// `[^\s;&,"'$*%{<\u{2026}]`: the first one, not that of a variable, a placeholder or a mask.
fn assigned_start(character: char) -> bool {
    assigned(character) && !matches!(character, '$' | '*' | '%' | '{' | '<' | '\u{2026}')
}

/// The prefixes of GitLab's tokens: `gl(?:pat|dt|rt|oas|ptt|agent|imt|soat|cbt|ft|ffct)-`.
const GITLAB: &[&str] = &[
    "glpat-", "gldt-", "glrt-", "gloas-", "glptt-", "glagent-", "glimt-", "glsoat-", "glcbt-",
    "glft-", "glffct-",
];

/// The prefixes of Stripe's keys: `[sr]k_(?:live|test|prod)_`.
const STRIPE: &[&str] = &[
    "sk_live_", "sk_test_", "sk_prod_", "rk_live_", "rk_test_", "rk_prod_",
];

/// `[^\s/?#@:"'<>]`: the user of a URL.
fn url_user(character: char) -> bool {
    password(character) && character != ':'
}

/// `[^\s/?#@"'<>]`: the password of a URL.
fn password(character: char) -> bool {
    !character.is_whitespace()
        && !matches!(character, '/' | '?' | '#' | '@' | '"' | '\'' | '<' | '>')
}

/// `[^\s/?#@"'<>$*%{\u{2026}]`: the first character of a password, not that of a variable
/// (`$PASSWORD`, `${TOKEN}`, `%TOKEN%`), a placeholder (`*****`) or a mask.
fn password_start(character: char) -> bool {
    password(character) && !matches!(character, '$' | '*' | '%' | '{' | '\u{2026}')
}

/// A set of ASCII bytes, written like the class of a regex (`A-Za-z0-9_-`).
#[derive(Clone, Copy)]
struct Class(u128);

impl Class {
    /// The bytes of `spec`: single bytes and `a-z` ranges; a `-` first or last is itself.
    const fn of(spec: &str) -> Self {
        let spec = spec.as_bytes();
        let mut set = 0u128;
        let mut i = 0;
        while i < spec.len() {
            let range = i + 2 < spec.len() && spec[i + 1] == b'-';
            let (low, high) = match range {
                true => (spec[i], spec[i + 2]),
                false => (spec[i], spec[i]),
            };
            let mut byte = low;
            while byte <= high {
                set |= 1 << byte;
                byte += 1;
            }
            i += match range {
                true => 3,
                false => 1,
            };
        }
        Self(set)
    }

    fn holds(self, byte: u8) -> bool {
        byte < 128 && self.0 >> byte & 1 == 1
    }
}

/// A match in progress, over the text from where the token would start: what a [`Shape`]
/// consumes. Every step consumes from where the last one stopped; one that fails may leave the
/// cursor further on, and [`Cursor::first`] and [`Cursor::optional`] put it back.
struct Cursor<'t> {
    text: &'t str,
    at: usize,
    secret: Option<Range<usize>>,
}

impl<'t> Cursor<'t> {
    fn new(text: &'t str) -> Self {
        Self {
            text,
            at: 0,
            secret: None,
        }
    }

    /// `literal`.
    fn literal(&mut self, literal: &str) -> Option<()> {
        self.text[self.at..].starts_with(literal).then(|| {
            self.at += literal.len();
        })
    }

    /// `(?:a|b|c)`, of literals none of which starts another.
    fn one_of(&mut self, literals: &[&str]) -> Option<()> {
        literals.iter().find_map(|literal| self.literal(literal))
    }

    /// `class{min,max}`, greedy: as many bytes of `class` as there are, up to `max`.
    fn run(&mut self, class: Class, min: usize, max: usize) -> Option<()> {
        let count = self.count(class, max);
        (count >= min).then(|| {
            self.at += count;
        })
    }

    /// How many bytes of `class` follow, up to `max`.
    fn count(&self, class: Class, max: usize) -> usize {
        self.text.as_bytes()[self.at..]
            .iter()
            .take(max)
            .take_while(|byte| class.holds(**byte))
            .count()
    }

    /// `[…]{min,max}` of a class that holds any character, greedy.
    fn chars(&mut self, class: fn(char) -> bool, min: usize, max: usize) -> Option<()> {
        let mut count = 0;
        let mut length = 0;
        for character in self.text[self.at..].chars().take(max) {
            if !class(character) {
                break;
            }
            count += 1;
            length += character.len_utf8();
        }
        (count >= min).then(|| {
            self.at += length;
        })
    }

    /// `(?-u:\b)` after a word byte: no letter, digit or `_` follows.
    fn boundary(&mut self) -> Option<()> {
        match self.text.as_bytes().get(self.at) {
            Some(&byte) => (!is_word(byte)).then_some(()),
            None => Some(()),
        }
    }

    /// `(?:…)?`, greedy: `part` if it matches here.
    fn optional(&mut self, part: Shape) {
        let from = self.at;
        if part(self).is_none() {
            self.at = from;
        }
    }

    /// `(?:a|b|c)`: the first alternative that matches here.
    fn first(&mut self, alternatives: &[Shape]) -> Option<()> {
        let from = self.at;
        alternatives.iter().find_map(|alternative| {
            self.at = from;
            alternative(self)
        })
    }

    /// `(…)`: what `part` matches is the secret.
    fn secret(&mut self, part: impl FnOnce(&mut Self) -> Option<()>) -> Option<()> {
        let from = self.at;
        part(self)?;
        self.secret = Some(from..self.at);
        Some(())
    }

    /// `["']?\s*[:=]\s*["']?`: a value given to a name.
    fn assignment(&mut self) -> Option<()> {
        self.run(QUOTE, 0, 1)?;
        self.chars(char::is_whitespace, 0, MANY)?;
        self.run(ASSIGN, 1, 1)?;
        self.chars(char::is_whitespace, 0, MANY)?;
        self.run(QUOTE, 0, 1)
    }

    /// `[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----`, the label of a PEM key line. The run
    /// holds the words that follow it, so it gives bytes back from the longest, as a regex does.
    fn key_label(&mut self) -> Option<()> {
        let from = self.at;
        let found = (0..=self.count(KEY_LABEL, 100)).rev().find_map(|run| {
            self.at = from + run;
            self.literal("PRIVATE KEY")?;
            self.one_of(&[" BLOCK-----", "-----"])
        });
        if found.is_none() {
            self.at = from;
        }
        found
    }

    /// `(?s:.*?)-----END<label>|(?s:.*)`: the body of a PEM key through its end line or, cut
    /// short, the rest of the text.
    fn key_body(&mut self) -> Option<()> {
        let (text, from) = (self.text, self.at);
        for (offset, end) in text[from..].match_indices("-----END") {
            self.at = from + offset + end.len();
            if self.key_label().is_some() {
                return Some(());
            }
        }
        self.at = text.len();
        Some(())
    }

    /// Where the token ends, and the secret it holds: what it marked, or all of it.
    fn token(&self) -> (usize, Range<usize>) {
        (self.at, self.secret.clone().unwrap_or(0..self.at))
    }
}

/// A secret found in a text.
struct Found {
    /// The bytes masked.
    secret: Range<usize>,
    /// How many of them stay, as a readable mark.
    mark: usize,
    /// The end of the whole match, where the scan goes on.
    end: usize,
    /// Found by a name it is assigned to (`token=…`), not by the shape of a token.
    assigned: bool,
}

/// A literal of a format, by the two bytes it starts with.
struct Anchor {
    pair: u16,
    literal: &'static str,
    /// The index of the format in [`FORMATS`].
    format: usize,
}

/// The scanner. One per process: [`SecretScanner::shared`].
///
/// It finds the anchors like a leftmost-first Aho-Corasick automaton would, without its tables
/// (230 KB for these literals): a bit per pair of bytes tells which pairs start an anchor, and only
/// a pair that does looks up its anchors.
pub struct SecretScanner {
    /// Bit `pair` is set when an anchor starts with the two bytes of `pair`. In the static of
    /// the scanner, not on the heap.
    pairs: [u64; 1 << 10],
    /// One per anchor of each format, by pair, then in the order of [`FORMATS`] and of its
    /// anchors.
    anchors: Vec<Anchor>,
}

static SHARED: LazyLock<SecretScanner> = LazyLock::new(SecretScanner::new);

impl SecretScanner {
    /// The scanner of the process, built on first use.
    pub fn shared() -> &'static Self {
        &SHARED
    }

    fn new() -> Self {
        let mut anchors = Vec::with_capacity(FORMATS.iter().map(|f| f.anchors.len()).sum());
        for (index, format) in FORMATS.iter().enumerate() {
            for literal in format.anchors {
                let pair = pair(literal.as_bytes()).expect("an anchor holds two bytes at least");
                anchors.push(Anchor {
                    pair,
                    literal,
                    format: index,
                });
            }
        }
        anchors.sort_by_key(|anchor| anchor.pair);
        let mut pairs = [0; 1 << 10];
        for anchor in &anchors {
            pairs[usize::from(anchor.pair >> 6)] |= 1 << (anchor.pair & 63);
        }
        Self { pairs, anchors }
    }

    /// Whether `text` holds a secret.
    pub fn holds_secret(&self, text: &str) -> bool {
        self.next(text, 0).is_some()
    }

    /// Whether `text` holds a token known by its shape; a value known only by the name it is
    /// assigned to (`max_token=5`) does not count.
    pub fn holds_token(&self, text: &str) -> bool {
        let mut from = 0;
        while let Some(found) = self.next(text, from) {
            if !found.assigned {
                return true;
            }
            from = found.end;
        }
        false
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
        while let Some((anchor, found)) = self.anchor(bytes, at) {
            let literal = found.literal;
            for index in self.formats_of(found) {
                let format = &FORMATS[index];
                let Some(start) = anchor.checked_sub(format.back) else {
                    continue;
                };
                if start < from
                    || !text.is_char_boundary(start)
                    || (format.word && start > 0 && is_word(bytes[start - 1]))
                {
                    continue;
                }
                let mut cursor = Cursor::new(&text[start..]);
                if (format.shape)(&mut cursor).is_none() {
                    continue;
                }
                let (end, secret) = cursor.token();
                let secret = start + secret.start..start + secret.end;
                if index == ASSIGNED_FORMAT
                    && self
                        .anchor(bytes, secret.start)
                        .is_some_and(|(at, _)| at == secret.start)
                {
                    continue;
                }
                let mark = match secret.start == anchor {
                    true => literal.len(),
                    false => 0,
                };
                return Some(Found {
                    secret,
                    mark,
                    end: start + end,
                    assigned: index == ASSIGNED_FORMAT,
                });
            }
            at = anchor + 1;
        }
        None
    }

    /// The first anchor at or after `from`, and where it starts: at the leftmost position where one
    /// starts, the first of [`FORMATS`] that does.
    fn anchor(&self, bytes: &[u8], from: usize) -> Option<(usize, &Anchor)> {
        let mut at = from;
        loop {
            at += bytes
                .get(at..)?
                .windows(2)
                .position(|two| self.starts_anchor(u16::from_be_bytes([two[0], two[1]])))?;
            let rest = &bytes[at..];
            if let Some(anchor) = self
                .of_pair(pair(rest)?)
                .find(|anchor| rest.starts_with(anchor.literal.as_bytes()))
            {
                return Some((at, anchor));
            }
            at += 1;
        }
    }

    /// Whether an anchor starts with `pair`.
    fn starts_anchor(&self, pair: u16) -> bool {
        self.pairs[usize::from(pair >> 6)] >> (pair & 63) & 1 == 1
    }

    /// The formats that the literal of `found` finds, in their order.
    fn formats_of(&self, found: &Anchor) -> impl Iterator<Item = usize> + '_ {
        let literal = found.literal;
        self.of_pair(found.pair)
            .filter(move |anchor| anchor.literal == literal)
            .map(|anchor| anchor.format)
    }

    /// The anchors that start with `pair`.
    fn of_pair(&self, pair: u16) -> impl Iterator<Item = &Anchor> {
        let first = self.anchors.partition_point(|anchor| anchor.pair < pair);
        self.anchors[first..]
            .iter()
            .take_while(move |anchor| anchor.pair == pair)
    }
}

/// The first two bytes of `bytes`, as one number.
fn pair(bytes: &[u8]) -> Option<u16> {
    match bytes {
        [first, second, ..] => Some(u16::from_be_bytes([*first, *second])),
        _ => None,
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

    /// The regex of each format, in the order of [`FORMATS`], as #290 compiled them: each shape
    /// must find what its regex finds, and the same secret in it.
    const REGEXES: [&str; 41] = [
        r"sk-ant-[A-Za-z0-9_-]{20,}",
        r"sk-(?:(?:proj|svcacct|admin)-[A-Za-z0-9_-]{20,}|[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20}|[A-Za-z0-9]{48}(?-u:\b))",
        r"AIza[0-9A-Za-z_-]{35}",
        r"GOCSPX-[A-Za-z0-9_-]{28}",
        r"ya29\.[0-9A-Za-z_-]{20,}",
        r"(?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z2-7]{16}(?-u:\b)",
        r#"(?:aws_secret_access_key|AWS_SECRET_ACCESS_KEY|SecretAccessKey)["']?\s*[:=]\s*["']?([A-Za-z0-9/+]{40})"#,
        r#"(?:aws_session_token|AWS_SESSION_TOKEN|SessionToken)["']?\s*[:=]\s*["']?([A-Za-z0-9/+=]{100,})"#,
        r"(?:AccountKey|SharedAccessKey)=([A-Za-z0-9+/]{40,}={0,2})",
        r"[A-Za-z0-9_~.]{3}[0-9]Q~[A-Za-z0-9_~.-]{31,34}",
        r"gh[pousr]_[A-Za-z0-9]{36,}",
        r"github_pat_[A-Za-z0-9_]{22,}",
        r"gl(?:pat|dt|rt|oas|ptt|agent|imt|soat|cbt|ft|ffct)-[A-Za-z0-9_-]{20,}",
        r"xox[abprse](?:\.xox[a-z])?-[0-9A-Za-z-]{10,}",
        r"xapp-[0-9]-[A-Za-z0-9-]{20,}",
        r"hooks\.slack\.com/(?:services|workflows|triggers)/[A-Za-z0-9+/_-]{40,}",
        r"[sr]k_(?:live|test|prod)_[A-Za-z0-9]{10,99}",
        r"whsec_[A-Za-z0-9+/=]{32,}",
        r"npm_[A-Za-z0-9]{36}",
        r"pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{50,}",
        r"hf_[A-Za-z]{34}",
        r"api_org_[A-Za-z]{34}",
        r"do[por]_v1_[a-f0-9]{64}",
        r"sb_secret_[A-Za-z0-9_-]{20,}",
        r"sbp_[a-f0-9]{40}",
        r"SG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43}",
        r"dapi[a-f0-9]{32}",
        r"shp(?:at|ss|ca|pa)_[a-fA-F0-9]{32}",
        r"glc_[A-Za-z0-9+/]{32,400}={0,2}",
        r"glsa_[A-Za-z0-9]{32}_[A-Fa-f0-9]{8}",
        r"sntryu_[a-f0-9]{64}",
        r"sntrys_eyJ[A-Za-z0-9+/=_]{50,}",
        r"lin_api_[A-Za-z0-9]{40}",
        r"PMAK-[a-fA-F0-9]{24}-[a-fA-F0-9]{34}",
        r"pul-[a-f0-9]{40}",
        r"[A-Za-z0-9]{14}\.atlasv1\.[A-Za-z0-9_=-]{60,70}",
        r"[Bb]earer ([A-Za-z0-9._~+/-]{20,}=*)",
        r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]*",
        r"-----BEGIN[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----((?s:.*?)-----END[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----|(?s:.*))",
        r#"://[^\s/?#@:"'<>]{0,256}:([^\s/?#@"'<>$*%{\u{2026}][^\s/?#@"'<>]{0,255})@"#,
        r#"(?:password|Password|PASSWORD|passwd|PASSWD|secret|Secret|SECRET|token|Token|TOKEN|credential|Credential|CREDENTIAL|api_key|api-key|apikey|apiKey|ApiKey|API_KEY|APIKEY|access_key|accessKey|AccessKey|ACCESS_KEY|private_key|privateKey|PrivateKey|PRIVATE_KEY)["']?\s*[:=]\s*["']?([^\s;&,"'$*%{<\u{2026}][^\s;&,"']*)"#,
    ];

    /// A pseudo-random generator, fixed by its seed: the same samples on every run.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % bound as u64) as usize
        }

        fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[self.below(items.len())]
        }
    }

    /// Characters of every class of the formats, and of none.
    const CHARACTERS: &[&str] = &[
        "a", "f", "z", "A", "F", "Q", "T", "Z", "0", "2", "7", "9", "_", "-", ".", "~", "+", "/",
        "=", ":", "\"", "'", " ", "\t", "\n", "@", "#", "?", "<", ">", "$", "*", "%", "{",
        "\u{2026}", "\u{e9}", "\u{a0}",
    ];

    /// Lengths around the bounds of the runs of the formats.
    const LENGTHS: &[usize] = &[
        0, 1, 2, 3, 4, 8, 9, 10, 11, 13, 14, 15, 16, 17, 19, 20, 21, 22, 23, 24, 25, 27, 28, 29,
        30, 31, 32, 33, 34, 35, 36, 37, 39, 40, 41, 42, 43, 44, 47, 48, 49, 50, 51, 59, 60, 61, 63,
        64, 65, 69, 70, 71, 98, 99, 100, 101, 102, 255, 256, 257, 258, 399, 400, 401,
    ];

    /// Literals the shapes look for after their anchor.
    const INNER: &[&str] = &[
        "T3BlbkFJ",
        "proj-",
        "svcacct-",
        "admin-",
        "PRIVATE KEY",
        " BLOCK",
        "-----",
        "-----END",
        "-----END RSA PRIVATE KEY-----",
        "AgEIcHlwaS5vcmc",
        ".atlasv1.",
        "eyJ",
        "services/",
        ".xoxp",
        "Q~",
        "1Q~",
        "_v1_",
        "://",
        "=",
        "==",
        "\" = ",
        ": '",
        ".",
        "_",
        "-",
        "1-",
    ];

    /// A text that starts like a token of `format`, then pieces: runs of one character, runs of
    /// mixed characters and literals of the formats.
    fn sample(rng: &mut Rng, format: &Format) -> String {
        let mut text = String::new();
        if format.back > 0 {
            push_run(rng, &mut text, format.back);
        }
        text.push_str(rng.pick(format.anchors));
        for _ in 0..rng.below(6) {
            match rng.below(4) {
                0 => {
                    let anchors = &FORMATS[rng.below(FORMATS.len())].anchors;
                    text.push_str(rng.pick(anchors));
                }
                1 => text.push_str(rng.pick(INNER)),
                _ => {
                    let length = LENGTHS[rng.below(LENGTHS.len())];
                    push_run(rng, &mut text, length);
                }
            }
        }
        text
    }

    fn push_run(rng: &mut Rng, text: &mut String, length: usize) {
        let single = rng.pick(CHARACTERS);
        let mixed = rng.below(3) == 0;
        for _ in 0..length {
            text.push_str(match mixed {
                true => rng.pick(CHARACTERS),
                false => single,
            });
        }
    }

    /// A token of each format, or of a branch of it, to mutate.
    fn examples() -> Vec<String> {
        let base64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789/+";
        let mut examples: Vec<String> = corpus().into_iter().map(|(token, _)| token).collect();
        examples.extend([
            fake("sk-", ALNUM, 20) + "T3BlbkFJ" + &fake("", ALNUM, 20),
            fake("A3TX", UPPER32, 16),
            format!("aws_secret_access_key = \"{}\"", fake("", base64, 40)),
            format!("AWS_SESSION_TOKEN: {}", fake("", base64, 120)),
            format!("SharedAccessKey={}==", fake("", base64, 44)),
            fake("ab.8Q~", ALNUM, 33),
            fake("xoxe.xoxp-", ALNUM, 12),
            ["hooks.slack.com/", "services/", &fake("", base64, 44)].concat(),
            fake("pypi-AgEIcHlwaS5vcmc", ALNUM, 50),
            fake("api_org_", LETTERS, 34),
            fake("sbp_", HEX, 40),
            fake("glc_", base64, 40) + "=",
            fake("glsa_", ALNUM, 32) + &fake("_", HEX, 8),
            fake("sntryu_", HEX, 64),
            fake("sntrys_eyJ", ALNUM, 50),
            fake("PMAK-", HEX, 24) + &fake("-", HEX, 34),
            fake("pul-", HEX, 40),
            fake("", ALNUM, 14) + &fake(".atlasv1.", ALNUM, 64),
            fake("Bearer ", ALNUM, 24) + "=",
            [
                "-----",
                "BEGIN EC PRIVATE KEY BLOCK-----\n",
                &fake("", ALNUM, 40),
            ]
            .concat(),
            format!("https://user:{}@host/x", fake("p", ALNUM, 12)),
        ]);
        examples
    }

    /// `text` with one to three random edits: a character removed, inserted or replaced, the
    /// end cut or a run appended.
    fn mutate(rng: &mut Rng, text: &str) -> String {
        let mut characters: Vec<String> = text.chars().map(String::from).collect();
        for _ in 0..=rng.below(3) {
            let at = rng.below(characters.len() + 1);
            match rng.below(5) {
                0 if at < characters.len() => {
                    characters.remove(at);
                }
                1 => characters.insert(at, rng.pick(CHARACTERS).to_owned()),
                2 if at < characters.len() => characters[at] = rng.pick(CHARACTERS).to_owned(),
                3 => characters.truncate(at),
                _ => {
                    let (mut run, length) = (String::new(), LENGTHS[rng.below(LENGTHS.len())]);
                    push_run(rng, &mut run, length);
                    characters.push(run);
                }
            }
        }
        characters.concat()
    }

    /// What `regex` finds at the start of `text`, and what `format` does: the end of the token
    /// and its secret.
    fn both(
        format: &Format,
        regex: &regex::Regex,
        text: &str,
    ) -> [Option<(usize, Range<usize>)>; 2] {
        let expected = regex.captures(text).map(|groups| {
            let whole = groups.get(0).expect("whole match");
            let secret = groups.get(1).unwrap_or(whole);
            (whole.end(), secret.range())
        });
        let mut cursor = Cursor::new(text);
        let found = (format.shape)(&mut cursor).map(|()| cursor.token());
        [found, expected]
    }

    #[test]
    fn every_shape_matches_like_the_regex_it_replaces() {
        let regexes: Vec<regex::Regex> = REGEXES
            .iter()
            .map(|pattern| regex::Regex::new(&format!("^(?:{pattern})")).expect("valid pattern"))
            .collect();
        assert_eq!(FORMATS.len(), REGEXES.len());
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for ((format, regex), pattern) in FORMATS.iter().zip(&regexes).zip(REGEXES) {
            for _ in 0..3_000 {
                let text = sample(&mut rng, format);
                let [found, expected] = both(format, regex, &text);
                assert_eq!(found, expected, "{pattern} on {text:?}");
            }
        }
        for example in examples() {
            for _ in 0..200 {
                let text = mutate(&mut rng, &example);
                for ((format, regex), pattern) in FORMATS.iter().zip(&regexes).zip(REGEXES) {
                    let [found, expected] = both(format, regex, &text);
                    assert_eq!(found, expected, "{pattern} on {text:?}");
                }
            }
        }
    }
}

//! The variables a command does not get (#70), as Claude Code 2.1.330 scrubs them: only once
//! `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` is on, or in GitHub Actions unless it is off. Then Bash,
//! Monitor and hooks start without the credentials Claude Code names, the files and folders
//! that hold credentials, the variables whose name says they hold a secret and those whose value
//! is a URL with a password; the URL of a package registry loses its user and password but
//! stays. MCP servers on stdio and the `statusLine` command start the same way. Off, the commands
//! get tmrw's whole environment, as in Claude Code.

use std::ffi::{OsStr, OsString};
use std::sync::LazyLock;

/// The switch: off unless set to `1`, `true`, `yes` or `on`.
const SCRUB: &str = "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB";

/// Credentials Claude Code withholds by name.
const CREDENTIALS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_SESSIONS_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_CUSTOM_HEADERS",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_GHA_CREDS_PATH",
    "AZURE_CLIENT_SECRET",
    "IDENTITY_HEADER",
    "MSI_SECRET",
    "AZURE_CLIENT_CERTIFICATE_PATH",
    "AZURE_CLIENT_CERTIFICATE_PASSWORD",
    "AZURE_PASSWORD",
    "AZURE_FEDERATED_TOKEN_FILE",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
    "CLOUDSDK_AUTH_ACCESS_TOKEN",
    "GOOGLE_OAUTH_ACCESS_TOKEN",
    "HF_TOKEN",
    "HUGGING_FACE_HUB_TOKEN",
    "HUGGINGFACEHUB_API_TOKEN",
    "NODE_AUTH_TOKEN",
    "NUGET_AUTH_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "TWINE_PASSWORD",
    "TWINE_USERNAME",
    "PYPI_TOKEN",
    "PYPI_API_TOKEN",
    "UV_PUBLISH_TOKEN",
    "UV_PUBLISH_PASSWORD",
    "UV_PUBLISH_USERNAME",
    "FLIT_PASSWORD",
    "FLIT_USERNAME",
    "HATCH_INDEX_AUTH",
    "HATCH_INDEX_USER",
    "GEM_HOST_API_KEY",
    "MATURIN_PYPI_TOKEN",
    "MATURIN_PASSWORD",
    "MATURIN_USERNAME",
    "CONAN_LOGIN_USERNAME",
    "CONAN_PASSWORD",
    "ANACONDA_API_TOKEN",
    "BINSTAR_API_TOKEN",
    "VAULT_TOKEN",
    "VAULT_AUTH_TOKEN",
    "VAULT_ROLE_ID",
    "VAULT_SECRET_ID",
    "CONSUL_HTTP_TOKEN",
    "CONSUL_HTTP_AUTH",
    "NOMAD_TOKEN",
    "NOMAD_HTTP_AUTH",
    "CI_REGISTRY_USER",
    "CI_DEPLOY_USER",
    "JF_USER",
    "FASTLANE_SESSION",
    "MATCH_GIT_BASIC_AUTHORIZATION",
    "SONAR_TOKEN",
    "SONARQUBE_SCANNER_PARAMS",
    "SONAR_SCANNER_JSON_PARAMS",
    "SLACK_WEBHOOK_URL",
    "SLACK_WEBHOOK",
    "DISCORD_WEBHOOK",
    "DISCORD_WEBHOOK_URL",
    "TEAMS_WEBHOOK_URL",
    "MS_TEAMS_WEBHOOK_URI",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "CLOUDSDK_AUTH_ACCESS_TOKEN_FILE",
    "CLOUDSDK_AUTH_AUTHORIZATION_TOKEN_FILE",
    "AZURE_AUTH_LOCATION",
    "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
    "ACTIONS_ID_TOKEN_REQUEST_URL",
    "ACTIONS_RUNTIME_TOKEN",
    "ACTIONS_RUNTIME_URL",
    "ALL_INPUTS",
    "VSS_NUGET_EXTERNAL_FEED_ENDPOINTS",
    "ARTIFACTS_CREDENTIALPROVIDER_EXTERNAL_FEED_ENDPOINTS",
    "VSS_NUGET_ACCESSTOKEN",
    "ARTIFACTS_CREDENTIALPROVIDER_ACCESSTOKEN",
    "COMPOSER_AUTH",
    "OVERRIDE_GITHUB_TOKEN",
    "DEFAULT_WORKFLOW_TOKEN",
    "SSH_SIGNING_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
];

/// The URLs of package registries, which may carry a user that is a token
/// (`https://TOKEN@registry/`): the scrub keeps the URL without its user and password.
const REGISTRIES: &[&str] = &[
    "PIP_INDEX_URL",
    "PIP_EXTRA_INDEX_URL",
    "PIP_FIND_LINKS",
    "UV_INDEX_URL",
    "UV_EXTRA_INDEX_URL",
    "UV_DEFAULT_INDEX",
    "UV_INDEX",
    "UV_FIND_LINKS",
    "UV_PUBLISH_URL",
    "TWINE_REPOSITORY_URL",
    "FLIT_INDEX_URL",
    "HATCH_INDEX_REPO",
    "NPM_CONFIG_REGISTRY",
    "YARN_REGISTRY",
    "YARN_NPM_REGISTRY_SERVER",
    "YARN_NPM_PUBLISH_REGISTRY",
    "COREPACK_NPM_REGISTRY",
    "BUN_CONFIG_REGISTRY",
    "GOPROXY",
];

/// Claude Code 2.1.330's message when the scrub is on and bubblewrap is missing.
pub const BWRAP_REQUIRED: &str = "bubblewrap is required for subprocess env scrubbing and \
     isolation. Install with: sudo apt-get install -y bubblewrap, set sandbox.bwrapPath in \
     managed settings, or set CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=0 to disable (loses subprocess \
     isolation).";

/// Files and folders of credentials, and the agents that hand them out, that Claude Code
/// withholds when it scrubs.
const CREDENTIAL_PLACES: &[&str] = &[
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "CLOUDSDK_CONFIG",
    "AZURE_CONFIG_DIR",
    "KUBECONFIG",
    "NETRC",
    "PGPASSFILE",
    "PGSERVICEFILE",
    "DOCKER_CONFIG",
    "GH_CONFIG_DIR",
    "GNUPGHOME",
    "NPM_CONFIG_USERCONFIG",
    "NPM_CONFIG_GLOBALCONFIG",
    "SSH_AUTH_SOCK",
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "SSH_AGENT_PID",
    "TF_CLI_CONFIG_FILE",
    "WGETRC",
    "PIP_CONFIG_FILE",
    "UV_CONFIG_FILE",
    "RCLONE_CONFIG",
    "BOTO_CONFIG",
    "BOTO_PATH",
    "S3CMD_CONFIG",
    "SOPS_AGE_KEY_FILE",
    "ANSIBLE_VAULT_PASSWORD_FILE",
    "ANSIBLE_VAULT_IDENTITY_LIST",
    "ANSIBLE_CONFIG",
    "GOAUTH",
    "SBT_CREDENTIALS",
    "COURSIER_CREDENTIALS",
    "CONSUL_HTTP_TOKEN_FILE",
    "SYSTEM_WGETRC",
    "CLOUDSDK_ROOT_DIR",
    "M2_HOME",
    "MAVEN_HOME",
    "LEIN_HOME",
    "SSLKEYLOGFILE",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "XDG_CONFIG_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
    "HELM_REGISTRY_CONFIG",
    "HELM_REPOSITORY_CONFIG",
    "HELM_CONFIG_HOME",
    "REGISTRY_AUTH_FILE",
    "DOCKER_CERT_PATH",
    "SSL_CLIENT_CERT",
    "GIT_SSL_CERT",
    "GIT_SSL_KEY",
    "PIP_CLIENT_CERT",
    "PGSSLKEY",
    "VAULT_CLIENT_KEY",
    "VAULT_CLIENT_CERT",
    "CONSUL_CLIENT_KEY",
    "CONSUL_CLIENT_CERT",
    "NOMAD_CLIENT_KEY",
    "NOMAD_CLIENT_CERT",
    "PGSSLCERT",
    "PGSYSCONFDIR",
    "CURL_HOME",
    "CARGO_HOME",
    "COMPOSER_HOME",
    "GRADLE_USER_HOME",
    "BUNDLE_CONFIG",
    "BUNDLE_USER_CONFIG",
    "BUNDLE_USER_HOME",
    "BUNDLE_APP_CONFIG",
    "POETRY_CONFIG_DIR",
    "COURSIER_CONFIG_DIR",
    "HEX_HOME",
    "HF_HOME",
    "HF_TOKEN_PATH",
    "HF_STORED_TOKENS_PATH",
    "CONDARC",
    "BUN_CONFIG_FILE",
    "GOENV",
    "NPM_CONFIG_PREFIX",
    "CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE",
    "CLAUDE_CONFIG_DIR",
    "ANTHROPIC_CONFIG_DIR",
    "ANTHROPIC_PROFILE",
    "CLAUDE_CODE_FEDERATION_CACHE_DIR",
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
];

/// Words that, as a whole part of a name (`DB_PASSWORD`, `TOKEN_2`), say it holds a secret.
const SECRET_PARTS: &[&str] = &[
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "KEY",
    "AUTH",
    "COOKIE",
    "PAT",
    "DSN",
    "WEBHOOK",
    "CREDENTIAL",
    "CREDENTIALS",
    "CREDS",
    "APIKEY",
    "ACCESSKEY",
    "SECRETKEY",
    "ACCOUNTKEY",
    "PRIVATEKEY",
    "AUTHKEY",
    "SSHKEY",
    "SIGNINGKEY",
    "MASTERKEY",
    "DEPLOYKEY",
    "ENCRYPTIONKEY",
    "PGPASSWORD",
    "SSHPASS",
    "KEYS",
    "SECRETS",
    "PASSWORDS",
];

/// Words that say so after the first part only (`DB_PASS`, not `PASS`).
const LATER_SECRET_PARTS: &[&str] = &["PWD", "PASS", "JWT"];

/// Endings of a part that say so on their own (`GHTOKEN`, `MYSECRET`).
const SECRET_ENDINGS: &[&str] = &["TOKEN", "SECRET", "PASSWORD", "PASSWD", "PASSPHRASE"];

/// Names of Claude Code's own settings that look like secrets and are not.
const NOT_SECRETS: &[&str] = &[
    "CLAUDE_CODE_CLIENT_KEY",
    "CLAUDE_CODE_API_KEY_HELPER_TTL_MS",
    "CLAUDE_CODE_PROXY_AUTH_HELPER_TTL_MS",
    "CLAUDE_CODE_ENABLE_PROXY_AUTH_HELPER",
    "CLAUDE_CODE_AUTH_FAIL_EXIT_MS",
    "CLAUDE_CODE_ENABLE_TOKEN_USAGE_ATTACHMENT",
    "CLAUDE_CODE_IDLE_TOKEN_THRESHOLD",
    "CLAUDE_CODE_RESUME_TOKEN_THRESHOLD",
    "CLAUDE_CODE_ARG_KEY_SHAPE",
];

/// The variables commands start without.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvScrub {
    on: bool,
    removed: Vec<OsString>,
    /// Registry URLs kept without their user and password.
    rewritten: Vec<(OsString, String)>,
}

static PROCESS: LazyLock<EnvScrub> = LazyLock::new(|| EnvScrub::of(std::env::vars_os()));

impl EnvScrub {
    /// The scrub of tmrw's own environment, read once.
    pub fn process() -> &'static Self {
        &PROCESS
    }

    /// The scrub of an environment: empty unless it turns the scrub on.
    pub fn of(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        let vars: Vec<(OsString, OsString)> = vars.into_iter().collect();
        let value = |name: &str| {
            vars.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.to_string_lossy().trim().to_ascii_lowercase())
        };
        let scrub = value(SCRUB);
        let on = |value: &Option<String>| {
            value
                .as_deref()
                .is_some_and(|value| matches!(value, "1" | "true" | "yes" | "on"))
        };
        let off = scrub
            .as_deref()
            .is_some_and(|value| matches!(value, "0" | "false" | "no" | "off"));
        if !(on(&scrub) || on(&value("GITHUB_ACTIONS")) && !off) {
            return Self::default();
        }
        let mut scrub = Self {
            on: true,
            ..Self::default()
        };
        for (name, value) in vars {
            if registry(&name) {
                let stripped = without_users(&value.to_string_lossy());
                if stripped.as_str() != value {
                    scrub.rewritten.push((name, stripped));
                }
            } else if withheld(&name, &value) {
                scrub.removed.push(name);
            }
        }
        scrub
    }

    /// Whether the scrub is on.
    pub fn on(&self) -> bool {
        self.on
    }

    /// What the scrub asks of tmrw itself before a session starts, as Claude Code does: bubblewrap
    /// must be installed, and tmrw becomes non-dumpable, so that a command of the same user can
    /// read neither its environment nor its memory through `/proc`. The error stops the session;
    /// the warning says the process could not be made non-dumpable.
    pub fn isolate_process(&self) -> Result<Option<String>, String> {
        if !self.on {
            return Ok(None);
        }
        if cfg!(target_os = "linux") && crate::find_in_path("bwrap").is_none() {
            return Err(BWRAP_REQUIRED.to_owned());
        }
        Ok(non_dumpable().err())
    }

    /// The names to remove from a command's environment.
    pub fn removed(&self) -> impl Iterator<Item = &OsStr> {
        self.removed.iter().map(OsString::as_os_str)
    }

    /// Starts `command` without the withheld variables.
    pub fn apply(&self, command: &mut tokio::process::Command) {
        for name in &self.removed {
            command.env_remove(name);
        }
        for (name, value) in &self.rewritten {
            command.env(name, value);
        }
    }
}

/// `prctl(PR_SET_DUMPABLE, 0)`; the reason when it fails.
#[cfg(target_os = "linux")]
fn non_dumpable() -> Result<(), String> {
    nix::sys::prctl::set_dumpable(false)
        .map_err(|error| format!("prctl(PR_SET_DUMPABLE,0) returned nonzero: {error}"))
}

#[cfg(not(target_os = "linux"))]
fn non_dumpable() -> Result<(), String> {
    Ok(())
}

/// Whether `name` holds the URL of a package registry: one of [`REGISTRIES`],
/// `CARGO_REGISTRIES_<NAME>_INDEX`, `POETRY_REPOSITORIES_<NAME>_URL` or
/// `NPM_CONFIG_@<scope>:REGISTRY`.
fn registry(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let upper = name.to_ascii_uppercase().replace('-', "_");
    let bare = upper.strip_prefix("INPUT_").unwrap_or(&upper);
    let between = |prefix: &str, suffix: &str| {
        bare.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .is_some_and(|middle| !middle.is_empty())
    };
    REGISTRIES.contains(&bare)
        || between("CARGO_REGISTRIES_", "_INDEX")
        || between("POETRY_REPOSITORIES_", "_URL")
        || between("NPM_CONFIG_@", ":REGISTRY")
}

/// `value` with the user and password of each URL left out, where there is a password or the
/// scheme is HTTP: `https://token@host/simple` becomes `https://host/simple`. A list of URLs
/// (`GOPROXY`, `PIP_EXTRA_INDEX_URL`) keeps its separators.
fn without_users(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find("://") {
        let scheme_start = rest[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
            .map_or(0, |i| i + 1);
        let scheme = rest[scheme_start..at].to_ascii_lowercase();
        out.push_str(&rest[..at + 3]);
        let after = &rest[at + 3..];
        let end = after
            .find(['/', '?', '#', ' ', '\t', '\n', ',', '|'])
            .unwrap_or(after.len());
        let authority = &after[..end];
        match authority.rsplit_once('@') {
            Some((userinfo, host))
                if userinfo.contains(':')
                    || scheme == "http"
                    || scheme == "https"
                    || scheme.ends_with("+http")
                    || scheme.ends_with("+https") =>
            {
                out.push_str(host)
            }
            _ => out.push_str(authority),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Whether a scrub withholds the variable `name` set to `value`.
fn withheld(name: &OsStr, value: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let upper = name.to_ascii_uppercase().replace('-', "_");
    let bare = upper.strip_prefix("INPUT_").unwrap_or(&upper);
    if CREDENTIALS.contains(&bare) || CREDENTIAL_PLACES.contains(&bare) {
        return true;
    }
    if is_proxy(&upper) || is_git_config(&upper) || exempt(&upper) {
        return false;
    }
    secret_name(name)
        || bundler_credential(bare)
        || registry_username(bare)
        || url_with_password(&value.to_string_lossy())
}

/// A proxy keeps its variable: the sandbox sets its own.
fn is_proxy(upper: &str) -> bool {
    upper.ends_with("_PROXY") || upper.ends_with("_NOPROXY")
}

fn is_git_config(upper: &str) -> bool {
    upper == "GIT_CONFIG_COUNT"
        || upper == "GIT_CONFIG_PARAMETERS"
        || ["GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_"]
            .iter()
            .any(|prefix| {
                upper
                    .strip_prefix(prefix)
                    .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
            })
}

fn exempt(upper: &str) -> bool {
    upper == SCRUB
        || NOT_SECRETS.contains(&upper)
        || upper
            .strip_prefix("CLAUDE_CODE_SKIP_")
            .is_some_and(|rest| rest.ends_with("_AUTH"))
}

/// Whether the name says it holds a secret: `DB_PASSWORD`, `apiKey`, `GHTOKEN`, `DB_CONN_STR`.
fn secret_name(name: &str) -> bool {
    let name = name
        .strip_prefix("AUTH0_")
        .or_else(|| name.strip_prefix("auth0_"))
        .unwrap_or(name);
    let snake = snake_case(name);
    let parts: Vec<&str> = snake
        .split('_')
        .map(|part| part.trim_end_matches(|c: char| c.is_ascii_digit()))
        .collect();
    let joined: String = parts.concat();
    parts.iter().enumerate().any(|(index, part)| {
        SECRET_PARTS.contains(part)
            || (index > 0 && LATER_SECRET_PARTS.contains(part))
            || SECRET_ENDINGS.iter().any(|ending| part.ends_with(ending))
    }) || ["CONNSTR", "CONNECTSTR", "CONNECTIONSTR"]
        .iter()
        .any(|connection| joined.contains(connection))
}

/// `name` in upper case, its words cut at `_`, `-` and a lower-to-upper change (`apiKey`).
fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if c.is_ascii_uppercase()
            && previous.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
        {
            out.push('_');
        }
        out.push(match c {
            '-' => '_',
            c => c.to_ascii_uppercase(),
        });
        previous = Some(c);
    }
    out
}

/// Bundler's credentials of a host: `BUNDLE_GEMS__EXAMPLE__COM`.
fn bundler_credential(bare: &str) -> bool {
    const SETTINGS: [&str; 10] = [
        "BUILD", "LOCAL", "MIRROR", "PATH", "WITH", "WITHOUT", "CACHE", "DISABLE", "IGNORE", "ONLY",
    ];
    bare.strip_prefix("BUNDLE_").is_some_and(|rest| {
        rest.contains("__")
            && !SETTINGS.iter().any(|setting| {
                rest.strip_prefix(setting)
                    .is_some_and(|r| r.starts_with("__"))
            })
    })
}

/// The user name of a package registry: `UV_INDEX_PRIVATE_USERNAME`, `POETRY_HTTP_BASIC_PRIVATE_USERNAME`,
/// `TWINE_USERNAME`; the registry pairs it with a password it keeps apart.
fn registry_username(bare: &str) -> bool {
    bare.ends_with("_USERNAME")
        && [
            "UV_INDEX_",
            "POETRY_HTTP_BASIC_",
            "UV_PUBLISH",
            "TWINE",
            "PDM_REPOSITORY_",
        ]
        .iter()
        .any(|prefix| bare.starts_with(prefix))
}

/// Whether `value` holds a URL with a password: `postgres://user:pass@host`.
fn url_with_password(value: &str) -> bool {
    value.match_indices("://").any(|(at, _)| {
        let authority = value[at + 3..]
            .split(['/', '?', '#', ' ', '\t', '\n'])
            .next()
            .unwrap_or_default();
        authority.rsplit_once('@').is_some_and(|(userinfo, _)| {
            userinfo
                .split_once(':')
                .is_some_and(|(_, password)| !password.is_empty())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub(vars: &[(&str, &str)]) -> Vec<String> {
        let mut removed: Vec<String> = EnvScrub::of(
            vars.iter()
                .map(|(name, value)| (OsString::from(name), OsString::from(value))),
        )
        .removed()
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
        removed.sort();
        removed
    }

    fn environment(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut vars = vec![
            ("PATH", "/usr/bin"),
            ("HOME", "/home/me"),
            ("PWD", "/home/me/project"),
            ("OLDPWD", "/home/me"),
            ("LANG", "C.UTF-8"),
            ("TERM", "xterm"),
            ("ANTHROPIC_API_KEY", "x"),
            ("GH_TOKEN", "x"),
            ("INPUT_GITHUB_TOKEN", "x"),
            ("AWS_SECRET_ACCESS_KEY", "x"),
            ("SSH_AUTH_SOCK", "/run/agent"),
            ("KUBECONFIG", "/home/me/.kube/config"),
            ("DB_PASSWORD", "x"),
            ("stripeApiKey", "x"),
            ("MYTOKEN", "x"),
            ("REDIS_PASS", "x"),
            ("DB_CONNECTION_STRING", "x"),
            ("DATABASE_URL", "postgres://app:pw@db/app"),
            ("SITE_URL", "https://example.com/x"),
            ("BUNDLE_GEMS__EXAMPLE__COM", "u:p"),
            ("BUNDLE_PATH__SYSTEM", "true"),
            ("HTTPS_PROXY", "http://u:p@proxy:3128"),
            ("GIT_CONFIG_KEY_0", "user.signingkey"),
            ("CLAUDE_CODE_API_KEY_HELPER_TTL_MS", "1000"),
            ("KEYBOARD_LAYOUT", "fr"),
            ("PATCH_LEVEL", "1"),
        ];
        vars.extend_from_slice(extra);
        vars
    }

    #[test]
    fn without_the_switch_commands_get_everything() {
        assert!(scrub(&environment(&[])).is_empty());
        assert!(scrub(&environment(&[(SCRUB, "0"), ("GITHUB_ACTIONS", "true")])).is_empty());
    }

    #[test]
    fn the_switch_withholds_credentials_by_name_place_and_value() {
        let expected = [
            "ANTHROPIC_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "BUNDLE_GEMS__EXAMPLE__COM",
            "DATABASE_URL",
            "DB_CONNECTION_STRING",
            "DB_PASSWORD",
            "GH_TOKEN",
            "INPUT_GITHUB_TOKEN",
            "KUBECONFIG",
            "MYTOKEN",
            "REDIS_PASS",
            "SSH_AUTH_SOCK",
            "stripeApiKey",
        ];
        assert_eq!(scrub(&environment(&[(SCRUB, "1")])), expected);
        assert_eq!(scrub(&environment(&[("GITHUB_ACTIONS", "true")])), expected);
        assert_eq!(scrub(&environment(&[(SCRUB, " Yes ")])), expected);
    }

    #[tokio::test]
    async fn a_command_starts_without_what_is_withheld() {
        let scrub = EnvScrub::of([
            (OsString::from(SCRUB), OsString::from("1")),
            (OsString::from("DEPLOY_TOKEN"), OsString::from("x")),
        ]);
        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .args(["-c", "echo \"${DEPLOY_TOKEN:-none} $KEPT\""])
            .env("DEPLOY_TOKEN", "x")
            .env("KEPT", "kept");
        scrub.apply(&mut command);
        let output = command.output().await.unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "none kept\n");
    }
}

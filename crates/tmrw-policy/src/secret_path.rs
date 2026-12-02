//! Whether a path looks like it holds secrets, by its name or its place: the test Claude Code
//! 2.1.330 runs before it hands a file on (`takenByPathRefusal`), which tmrw also runs before a
//! file is read (#70). A copy left by an editor or a sync tool (`id_rsa.bak`, `.env~`,
//! `.#.netrc`) counts as the file. tmrw adds the stores Claude Code does not name: `auth.json`
//! (tmrw, Codex, opencode), its `accounts.json`, the keyrings and `pass`.

use std::path::{Component, Path};
use std::sync::LazyLock;

use regex::Regex;

/// Directories whose whole content is a secret store, wherever they are.
const STORE_DIRECTORIES: [&str; 7] = [
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".kube",
    ".docker",
    ".password-store",
];

/// Runs of directories and files that are a secret store, wherever they appear in a path.
const STORE_RUNS: [&[&str]; 25] = [
    &[".local", "share", "keyrings"],
    &["tmrw", "accounts.json"],
    &[".config", "git"],
    &[".config", "gh"],
    &[".config", "glab-cli"],
    &[".config", "gcloud"],
    &[".config", "powershell", "profile.ps1"],
    &[".cargo", "credentials"],
    &[".cargo", "credentials.toml"],
    &[".gem", "credentials"],
    &[".m2", "settings.xml"],
    &[".gradle", "gradle.properties"],
    &[".claude", "settings.json"],
    &[".claude", "settings.local.json"],
    &[".claude", "state"],
    &["git", "credentials"],
    &["gh", "hosts.yml"],
    &["gcloud", "credentials.db"],
    &["gcloud", "access_tokens.db"],
    &["library", "keychains"],
    &["appdata", "roaming", "gcloud"],
    &["appdata", "roaming", "gh"],
    &["appdata", "roaming", "gnupg"],
    &["appdata", "local", "microsoft", "credentials"],
    &["appdata", "roaming", "microsoft", "credentials"],
];

/// File names that hold credentials, or run code with the person's rights and so often hold some.
const NAMES: [&str; 70] = [
    "auth.json",
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".gitconfig",
    ".credentials.json",
    ".device-keys.json",
    ".claude.json",
    ".envrc",
    ".mcp.json",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pypirc",
    ".pgpass",
    ".my.cnf",
    ".mylogin.cnf",
    ".terraformrc",
    "terraform.rc",
    "credentials.tfrc.json",
    ".boto",
    ".s3cfg",
    "kubeconfig",
    "kubeconfig.yaml",
    "kubeconfig.yml",
    "kubeconfig.json",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".bash_aliases",
    ".profile",
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".zlogout",
    "config.fish",
    "microsoft.powershell_profile.ps1",
    ".bash_history",
    ".zsh_history",
    "fish_history",
    ".python_history",
    ".node_repl_history",
    ".psql_history",
    ".mysql_history",
    "deploy_key",
    "credentials.json",
    "application_default_credentials.json",
    "fish_variables",
    "htpasswd",
    ".htdigest",
    ".msmtprc",
    ".fetchmailrc",
    ".sentryclirc",
    ".dev.vars",
    ".secrets",
    ".vault-token",
    ".dockercfg",
    ".clasprc.json",
    ".transifexrc",
    ".databrickscfg",
    ".ftpconfig",
    ".remote-sync.json",
    ".wakatime.cfg",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "shadow",
];

/// The last part of a name that marks a file meant to be shared: `.env.example` holds none.
const SHARED: [&str; 4] = ["example", "sample", "template", "dist"];

/// The names of a file that are secret by their shape.
static SHAPES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?:\.(?:pem|key|p12|pfx|keystore|jks)|_(?:rsa|dsa|ecdsa|ed25519)(?:_sk(?:_rk(?:_.*)?)?)?
           |secrets?\.(?:ya?ml|json|toml))$
        |^(?:service[-_]account(?:[-_]?key)?\.json|serviceaccountkey\.json
           |client_secret_.+\.apps\.googleusercontent\.com\.json
           |ssh_host_(?:rsa|dsa|ecdsa|ed25519)_key|fishd\.[0-9a-f]{12})$
        |^(?:\.claude\.json|\.config\.json|\.credentials\.json|\.device-keys\.json)\.",
    )
    .expect("valid pattern")
});

/// A name whose stem says what it is, unless the stem is a shared copy: `prod.tfstate`,
/// `vault.kdbx`, `vpn.ovpn`, `main.tfvars`, `.dev.vars.local`, `.vault_pass`.
static STEMMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.*)\.(?:tfstate(?:\.\d+)?|kdbx|ovpn|tfvars(?:\.json)?)$|^(\.(?:dev\.vars\.|vault_pass).*)$")
        .expect("valid pattern")
});

/// What an editor, a download or a sync tool adds to a name.
static COPY_MARK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\.sw[a-p]|\.un~|\.rej|\.save\.\d+|\.save|\.tmp|\.temp|\.bak|\.old|\.orig|\.backup|\.~\d+~|~|\.part(?:ial)?|\.(?:cr)?download| copy| - copy| \d+| ?\(\d+\)|\.sync-conflict-[\w-]+)$",
    )
    .expect("valid pattern")
});

/// Whether `path`, absolute, looks like it holds secrets.
pub(crate) fn looks_secret(path: &Path) -> bool {
    let parts = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let Some((last, folders)) = parts.split_last() else {
        return false;
    };
    let readings = readings(last);
    let in_store = folders
        .iter()
        .chain(&readings)
        .any(|part| STORE_DIRECTORIES.contains(&part.as_str()));
    in_store
        || readings.iter().any(|name| secret_name(name))
        || readings.iter().any(|name| {
            let mut run = folders.to_vec();
            run.push(name.clone());
            STORE_RUNS.iter().any(|store| holds_run(&run, store))
        })
        || git_config(folders, &readings)
}

/// The allow rule that names `path`, absolute, and nothing else: `Read(//home/me/app/.env)`.
/// `None` when the path holds what a rule would read as a pattern.
pub(crate) fn consent_rule(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if !text.starts_with('/') || text.contains(LITERAL_BREAKERS) {
        return None;
    }
    Some(format!("Read(/{text})"))
}

/// What makes a rule's path a pattern, or ends the rule, rather than name one file.
pub(crate) const LITERAL_BREAKERS: [char; 10] = ['*', '?', '[', ']', '{', '}', '(', ')', '\\', '!'];

/// The name, then the names it is a copy of.
fn readings(name: &str) -> Vec<String> {
    let mut readings = vec![name.to_owned()];
    let mut current = name.to_owned();
    loop {
        let bare = current
            .strip_prefix(".#")
            .map(str::to_owned)
            .or_else(|| {
                current
                    .strip_prefix('#')
                    .and_then(|rest| rest.strip_suffix('#'))
                    .map(str::to_owned)
            })
            .or_else(|| {
                let found = COPY_MARK.find(&current)?;
                (found.start() > 0).then(|| current[..found.start()].to_owned())
            });
        match bare {
            Some(bare) if !bare.is_empty() && bare != current => {
                readings.push(bare.clone());
                current = bare;
            }
            _ => return readings,
        }
    }
}

fn secret_name(name: &str) -> bool {
    NAMES.contains(&name) || SHAPES.is_match(name) || env_file(name) || stemmed(name)
}

/// `.env`, `.env.local`, `prod.env`, but not `.env.example` nor `sample.env`.
fn env_file(name: &str) -> bool {
    if name == ".env" {
        return true;
    }
    if let Some(rest) = name.strip_prefix(".env.") {
        return !SHARED.contains(&rest);
    }
    name.strip_suffix(".env")
        .is_some_and(|stem| !shared_stem(stem))
}

fn stemmed(name: &str) -> bool {
    STEMMED
        .captures(name)
        .is_some_and(|found| match found.get(1) {
            Some(stem) => !shared_stem(stem.as_str()),
            None => !shared_stem(name),
        })
}

fn shared_stem(stem: &str) -> bool {
    SHARED.contains(&stem.rsplit('.').next().unwrap_or(stem))
}

/// Whether `store` appears in `parts` as consecutive parts.
fn holds_run(parts: &[String], store: &[&str]) -> bool {
    parts
        .windows(store.len())
        .any(|window| window.iter().zip(store).all(|(part, name)| part == name))
}

/// `config` under a `.git` folder: git's config holds credentials and runs commands.
fn git_config(folders: &[String], readings: &[String]) -> bool {
    readings
        .iter()
        .any(|name| name == "config" || name.starts_with("config."))
        && folders.iter().any(|folder| folder.ends_with(".git"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(path: &str) -> bool {
        looks_secret(Path::new(path))
    }

    #[test]
    fn the_stores_and_credential_files_look_secret() {
        for path in [
            "/home/me/.ssh/id_ed25519",
            "/home/me/.ssh/config",
            "/home/me/.aws/credentials",
            "/home/me/.gnupg/private-keys-v1.d/x.key",
            "/home/me/.kube/config",
            "/home/me/.docker/config.json",
            "/home/me/.claude/.credentials.json",
            "/home/me/.codex/auth.json",
            "/home/me/.config/gh/hosts.yml",
            "/home/me/.config/gcloud/application_default_credentials.json",
            "/home/me/.cargo/credentials.toml",
            "/home/me/.local/share/keyrings/login.keyring",
            "/home/me/Library/Keychains/login.keychain-db",
            "/home/me/.netrc",
            "/home/me/.git-credentials",
            "/home/me/.pgpass",
            "/home/me/.bash_history",
            "/work/app/.env",
            "/work/app/.env.local",
            "/work/app/config/prod.env",
            "/work/app/.envrc",
            "/work/app/certs/server.pem",
            "/work/app/certs/server.KEY",
            "/work/app/deploy/id_rsa",
            "/work/app/deploy/id_rsa.bak",
            "/work/app/.env~",
            "/work/app/.#.env",
            "/work/app/config/secrets.yml",
            "/work/app/service-account-key.json",
            "/work/app/infra/terraform.tfstate",
            "/work/app/infra/prod.tfvars",
            "/work/app/.vault_pass",
            "/work/app/.git/config",
            "/work/app/vault.kdbx",
        ] {
            assert!(secret(path), "{path}");
        }
    }

    #[test]
    fn the_consent_rule_names_the_file_alone() {
        assert_eq!(
            consent_rule(Path::new("/work/app/.env")).as_deref(),
            Some("Read(//work/app/.env)")
        );
        assert_eq!(consent_rule(Path::new("/work/[x]/.env")), None);
    }

    #[test]
    fn ordinary_and_shared_files_do_not() {
        for path in [
            "/work/app/src/main.rs",
            "/work/app/.env.example",
            "/work/app/.env.sample",
            "/work/app/sample.env",
            "/work/app/example.tfvars",
            "/work/app/README.md",
            "/work/app/src/keyboard.rs",
            "/work/app/src/secret_santa.rs",
            "/work/app/.environment",
            "/work/app/config/settings.json",
            "/work/app/.git/HEAD",
            "/work/app/docs/ssh.md",
            "/",
        ] {
            assert!(!secret(path), "{path}");
        }
    }
}

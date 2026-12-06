//! The bootstrap of a host by `tmrw remote add` and Système > Hôtes: its state read over SSH, the
//! signed binary of its architecture, the service, the automatic updates on this machine's channel
//! and the accounts chosen here. Every step runs again without harm: a host already set up is only
//! updated when a newer release exists. Secrets travel on the stdin of SSH, never in a command line.

use std::io::Write;
use std::path::PathBuf;

use crate::remote::REMOTE_BIN;

/// A shell on the host. Over SSH in use, a double in the tests.
pub(crate) trait Shell {
    /// Runs `script` with `sh` on the host, `input` on its stdin; its stdout when it succeeds.
    async fn run(&self, script: &str, input: &[u8]) -> Result<String, String>;
}

/// The signed releases, downloaded and checked here before they leave for the host.
pub(crate) trait Releases {
    /// The version the release of `channel` carries.
    async fn version(&self, channel: &str) -> Result<String, String>;
    /// The release of `channel` for `arch`, its minisign signature checked: version and binary.
    async fn binary(&self, channel: &str, arch: &str) -> Result<(String, Vec<u8>), String>;
}

/// What the host has before the bootstrap.
#[derive(Debug, PartialEq, Eq)]
struct HostState {
    arch: String,
    version: Option<String>,
    service: bool,
}

impl HostState {
    /// One SSH call: the architecture, the `--version` line of the binary, whether the unit exists.
    const PROBE: &str = "uname -m; if [ -x .local/bin/tmrw ]; then .local/bin/tmrw --version 2>/dev/null | head -n 1; fi; echo; if [ -f \"${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/tmrw.service\" ]; then echo service; fi";

    fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines().map(str::trim);
        let arch = lines
            .next()
            .filter(|arch| !arch.is_empty())
            .ok_or("the host did not say its architecture")?
            .to_owned();
        let version = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .map(str::to_owned);
        let service = lines.any(|line| line == "service");
        Ok(Self {
            arch,
            version,
            service,
        })
    }
}

/// The build this machine runs, the only binary `--dev` may copy.
pub(crate) struct LocalBuild {
    version: String,
    arch: String,
    exe: PathBuf,
}

impl LocalBuild {
    pub(crate) fn current() -> Result<Self, String> {
        Ok(Self {
            version: env!("TMRW_VERSION").to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            exe: std::env::current_exe().map_err(|error| error.to_string())?,
        })
    }

    pub(crate) fn dev(&self) -> bool {
        crate::update::is_dev(&self.version)
    }
}

/// An account of this machine to send, its token file read here. Its content never reaches a
/// command line nor a log.
pub(crate) struct Transfer {
    provider: String,
    name: String,
    source: &'static str,
    file: &'static str,
    tokens: Vec<u8>,
    /// A delegated login: the store an earlier bootstrap sent under another file name goes.
    delegated: bool,
}

impl Transfer {
    /// A subscription login (Claude, ChatGPT, Google) leaves as a delegation: its access token
    /// and the name of this machine, which keeps the refresh token and pushes fresh access tokens
    /// to the host.
    pub(crate) fn delegation(
        account: &tmrw_provider::Account,
        token: tmrw_provider::AccessToken,
        holder: &str,
    ) -> Result<Self, String> {
        let mut transfer = Self::named(account)?;
        transfer.source = tmrw_provider::Source::Tmrw.label();
        transfer.file = "auth.json";
        transfer.tokens =
            tmrw_provider::Delegation::new(account.provider.as_str(), token, holder).to_bytes();
        transfer.delegated = true;
        Ok(transfer)
    }

    /// Whether `account` leaves as a delegation rather than a copy.
    pub(crate) fn delegates(account: &tmrw_provider::Account) -> bool {
        [
            tmrw_provider::ANTHROPIC,
            tmrw_provider::OPENAI,
            tmrw_provider::GEMINI,
        ]
        .contains(&account.provider.as_str())
            && account.method == tmrw_provider::Method::Oauth
            && account.delegation().is_none()
    }

    fn named(account: &tmrw_provider::Account) -> Result<Self, String> {
        if !tmrw_provider::is_valid_name(&account.name)
            || !tmrw_provider::is_valid_name(&account.provider)
        {
            return Err(format!("{} is not a name to send", account.name));
        }
        Ok(Self {
            provider: account.provider.clone(),
            name: account.name.clone(),
            source: account.source.label(),
            file: "auth.json",
            tokens: Vec::new(),
            delegated: false,
        })
    }

    /// A copy of the token file: an API key, or a login of another provider.
    pub(crate) fn of(account: &tmrw_provider::Account) -> Result<Self, String> {
        use tmrw_provider::Source;
        let mut transfer = Self::named(account)?;
        transfer.file = match account.source {
            Source::ClaudeCode => ".credentials.json",
            Source::GeminiCli => "oauth_creds.json",
            Source::Tmrw | Source::Fork | Source::Codex => "auth.json",
        };
        transfer.tokens = std::fs::read(&account.path)
            .map_err(|error| format!("cannot read the tokens of {}: {error}", account.name))?;
        Ok(transfer)
    }

    /// `provider/name`, as the web names the account.
    pub(crate) fn id(&self) -> String {
        format!("{}/{}", self.provider, self.name)
    }

    /// Writes the tokens (stdin) in a folder of the host's own, 0600, and registers them there.
    fn script(&self) -> String {
        let folder = format!(
            "\"${{XDG_DATA_HOME:-$HOME/.local/share}}/tmrw/sent-accounts/{}-{}\"",
            self.provider, self.name
        );
        // The login an earlier bootstrap sent goes with the delegation that replaces it.
        let previous = match self.delegated {
            true => format!(" && rm -f {folder}/.credentials.json {folder}/oauth_creds.json"),
            false => String::new(),
        };
        format!(
            "umask 077 && mkdir -p {folder} && cat > {folder}/{file}{previous} && {REMOTE_BIN} auth import --provider {provider} --source {source} --path {folder}/{file} --account {name}",
            file = self.file,
            provider = self.provider,
            source = self.source,
            name = self.name,
        )
    }
}

/// The choices of one bootstrap.
pub(crate) struct Plan {
    /// The channel of the release and of the automatic updates.
    pub channel: String,
    /// Copy this machine's `-dev+…` build instead of a release.
    pub dev: bool,
    pub accounts: Vec<Transfer>,
}

/// What the bootstrap did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub arch: String,
    /// The version on the host now.
    pub version: String,
    /// The accounts that could not be registered, with the reason.
    pub failed_accounts: Vec<(String, String)>,
}

/// One bootstrap of one host.
pub(crate) struct Bootstrap<'a, S, R> {
    shell: &'a S,
    releases: &'a R,
    local: &'a LocalBuild,
}

impl<'a, S: Shell, R: Releases> Bootstrap<'a, S, R> {
    pub(crate) fn new(shell: &'a S, releases: &'a R, local: &'a LocalBuild) -> Self {
        Self {
            shell,
            releases,
            local,
        }
    }

    pub(crate) async fn run(
        &self,
        plan: &Plan,
        out: &mut (dyn Write + Send),
    ) -> Result<Report, String> {
        if !plan
            .channel
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".+-".contains(c))
        {
            return Err(format!("{} is not a channel", plan.channel));
        }
        let state = HostState::parse(&self.shell.run(HostState::PROBE, &[]).await?)?;
        let _ = writeln!(
            out,
            "host: {}, tmrw {}, service {}",
            state.arch,
            state.version.as_deref().unwrap_or("absent"),
            if state.service { "installed" } else { "absent" }
        );
        let (version, replaced) = self.binary(&state, plan, out).await?;
        self.service(&state, replaced, out).await?;
        self.updates(plan, out).await?;
        let mut failed_accounts = Vec::new();
        for account in &plan.accounts {
            match self.shell.run(&account.script(), &account.tokens).await {
                Ok(_) => {
                    let _ = writeln!(out, "account {} sent", account.id());
                }
                Err(error) => failed_accounts.push((account.id(), error)),
            }
        }
        Ok(Report {
            arch: state.arch,
            version,
            failed_accounts,
        })
    }

    /// The binary in place: the version on the host, and whether it changed.
    async fn binary(
        &self,
        state: &HostState,
        plan: &Plan,
        out: &mut (dyn Write + Send),
    ) -> Result<(String, bool), String> {
        let (version, bytes) = if plan.dev {
            if !self.local.dev() {
                return Err(format!(
                    "--dev copies a local -dev build, this one is {}",
                    self.local.version
                ));
            }
            if state.arch != self.local.arch {
                return Err(format!(
                    "the host is {}, this build is {}: --dev cannot copy it",
                    state.arch, self.local.arch
                ));
            }
            if state.version.as_deref() == Some(self.local.version.as_str()) {
                let _ = writeln!(out, "tmrw {} is already there", self.local.version);
                return Ok((self.local.version.clone(), false));
            }
            let bytes = std::fs::read(&self.local.exe).map_err(|error| error.to_string())?;
            (self.local.version.clone(), bytes)
        } else {
            let newest = self.releases.version(&plan.channel).await?;
            if let Some(current) = &state.version
                && !crate::update::replaces(&newest, current)
            {
                let _ = writeln!(out, "tmrw {current} is up to date");
                return Ok((current.clone(), false));
            }
            self.releases.binary(&plan.channel, &state.arch).await?
        };
        let sum = sha256(&bytes);
        let staged = format!("{REMOTE_BIN}.new");
        let script = format!(
            "mkdir -p .local/bin && cat > {staged} && echo '{sum}  {staged}' | sha256sum -c --status && chmod 755 {staged} && mv -f {staged} {REMOTE_BIN}"
        );
        self.shell
            .run(&script, &bytes)
            .await
            .map_err(|error| format!("cannot put the binary in place: {error}"))?;
        let _ = writeln!(out, "tmrw {version} installed");
        Ok((version, true))
    }

    async fn service(
        &self,
        state: &HostState,
        replaced: bool,
        out: &mut (dyn Write + Send),
    ) -> Result<(), String> {
        let script = match (state.service, replaced) {
            (false, _) => format!("{REMOTE_BIN} daemon install"),
            (true, true) => "systemctl --user restart tmrw.service".to_owned(),
            (true, false) => return Ok(()),
        };
        self.shell
            .run(&script, &[])
            .await
            .map_err(|error| format!("the service did not start: {error}"))?;
        let _ = writeln!(
            out,
            "{}",
            if state.service {
                "service restarted"
            } else {
                "service installed"
            }
        );
        Ok(())
    }

    /// The updates follow the channel; a `--dev` build keeps them off, a release would replace it.
    async fn updates(&self, plan: &Plan, out: &mut (dyn Write + Send)) -> Result<(), String> {
        let script = format!(
            "{REMOTE_BIN} config set autoUpdates {} >/dev/null && {REMOTE_BIN} config set autoUpdatesChannel {} >/dev/null",
            !plan.dev, plan.channel
        );
        self.shell
            .run(&script, &[])
            .await
            .map_err(|error| format!("cannot set the updates: {error}"))?;
        let _ = match plan.dev {
            true => writeln!(out, "automatic updates off (dev build)"),
            false => writeln!(out, "automatic updates on, channel {}", plan.channel),
        };
        Ok(())
    }
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Answers each script by the first rule whose marker it contains, and records the calls.
    struct FakeShell {
        rules: Vec<(&'static str, Result<String, String>)>,
        calls: Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl FakeShell {
        fn new(probe: &str) -> Self {
            Self {
                rules: vec![("uname -m", Ok(probe.to_owned()))],
                calls: Mutex::new(Vec::new()),
            }
        }

        fn scripts(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(script, _)| script.clone())
                .collect()
        }
    }

    impl Shell for FakeShell {
        async fn run(&self, script: &str, input: &[u8]) -> Result<String, String> {
            self.calls
                .lock()
                .unwrap()
                .push((script.to_owned(), input.to_vec()));
            self.rules
                .iter()
                .find(|(marker, _)| script.contains(marker))
                .map_or_else(|| Ok(String::new()), |(_, answer)| answer.clone())
        }
    }

    struct FakeReleases {
        version: &'static str,
        downloads: Mutex<Vec<String>>,
    }

    impl Releases for FakeReleases {
        async fn version(&self, _: &str) -> Result<String, String> {
            Ok(self.version.to_owned())
        }

        async fn binary(&self, _: &str, arch: &str) -> Result<(String, Vec<u8>), String> {
            self.downloads.lock().unwrap().push(arch.to_owned());
            Ok((self.version.to_owned(), b"signed".to_vec()))
        }
    }

    fn releases(version: &'static str) -> FakeReleases {
        FakeReleases {
            version,
            downloads: Mutex::new(Vec::new()),
        }
    }

    fn local(version: &str) -> LocalBuild {
        LocalBuild {
            version: version.to_owned(),
            arch: "x86_64".to_owned(),
            exe: PathBuf::from("/nonexistent"),
        }
    }

    fn plan(dev: bool, accounts: Vec<Transfer>) -> Plan {
        Plan {
            channel: "latest".to_owned(),
            dev,
            accounts,
        }
    }

    #[test]
    fn the_probe_reads_arch_version_and_service() {
        let state =
            HostState::parse("aarch64\ntmrw 0.2.0-nightly.3 (commit abc, built x)\nservice\n")
                .unwrap();
        assert_eq!(
            state,
            HostState {
                arch: "aarch64".into(),
                version: Some("0.2.0-nightly.3".into()),
                service: true
            }
        );
        let bare = HostState::parse("x86_64\n\n").unwrap();
        assert_eq!(bare.version, None);
        assert!(!bare.service);
    }

    #[tokio::test]
    async fn a_bare_host_gets_the_release_of_its_arch_the_service_updates_and_accounts() {
        let shell = FakeShell::new("aarch64\n\n");
        let releases = releases("0.2.0");
        let local = local("0.2.0");
        let account = Transfer {
            provider: "anthropic".into(),
            name: "work".into(),
            source: "claude-code",
            file: ".credentials.json",
            tokens: b"SECRET-REFRESH".to_vec(),
            delegated: false,
        };
        let report = Bootstrap::new(&shell, &releases, &local)
            .run(&plan(false, vec![account]), &mut Vec::new())
            .await
            .unwrap();
        assert_eq!(report.arch, "aarch64");
        assert_eq!(report.version, "0.2.0");
        assert!(report.failed_accounts.is_empty());
        assert_eq!(*releases.downloads.lock().unwrap(), ["aarch64"]);
        let calls = shell.calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|(script, input)| script.contains("sha256sum -c") && input == b"signed")
        );
        assert!(
            calls
                .iter()
                .any(|(script, _)| script.ends_with("daemon install"))
        );
        assert!(
            calls
                .iter()
                .any(|(script, _)| script.contains("autoUpdates true")
                    && script.contains("autoUpdatesChannel latest"))
        );
        let sent = calls
            .iter()
            .find(|(script, _)| script.contains("auth import"))
            .unwrap();
        assert_eq!(sent.1, b"SECRET-REFRESH");
        assert!(sent.0.contains("--source claude-code") && sent.0.contains("--account work"));
        assert!(calls.iter().all(|(script, _)| !script.contains("SECRET")));
    }

    #[tokio::test]
    async fn a_claude_login_leaves_as_a_delegation_without_its_refresh_token() {
        let shell = FakeShell::new("x86_64\ntmrw 0.2.0 (commit a, built b)\nservice\n");
        let account = tmrw_provider::Account {
            provider: tmrw_provider::ANTHROPIC.into(),
            name: "work".into(),
            method: tmrw_provider::Method::Oauth,
            source: tmrw_provider::Source::ClaudeCode,
            path: PathBuf::from("/nonexistent/.credentials.json"),
            quota: None,
        };
        assert!(Transfer::delegates(&account));
        for provider in [tmrw_provider::OPENAI, tmrw_provider::GEMINI] {
            let other = tmrw_provider::Account {
                provider: provider.into(),
                ..account.clone()
            };
            assert!(
                Transfer::delegates(&other),
                "{provider} logins are delegated too"
            );
        }
        let token = tmrw_provider::AccessToken {
            access: tmrw_provider::Secret::new("SECRET-ACCESS"),
            expires: 42,
            account_id: None,
        };
        let transfer = Transfer::delegation(&account, token, "poste").unwrap();
        Bootstrap::new(&shell, &releases("0.2.0"), &local("0.2.0"))
            .run(&plan(false, vec![transfer]), &mut Vec::new())
            .await
            .unwrap();
        let calls = shell.calls.lock().unwrap();
        let sent = calls
            .iter()
            .find(|(script, _)| script.contains("auth import"))
            .unwrap();
        let file: serde_json::Value = serde_json::from_slice(&sent.1).unwrap();
        assert_eq!(file["anthropic"]["type"], "delegated");
        assert_eq!(file["anthropic"]["holder"], "poste");
        assert!(file["anthropic"].get("refresh").is_none());
        assert!(sent.0.contains("--source tmrw") && sent.0.contains("/auth.json --account work"));
        // The login W4 sent before is replaced, not left behind.
        assert!(sent.0.contains("rm -f") && sent.0.contains(".credentials.json"));
        assert!(calls.iter().all(|(script, _)| !script.contains("SECRET")));
    }

    #[tokio::test]
    async fn an_up_to_date_host_is_left_as_it_is() {
        let shell = FakeShell::new("x86_64\ntmrw 0.2.0 (commit a, built b)\nservice\n");
        let releases = releases("0.2.0");
        let local = local("0.2.0");
        let report = Bootstrap::new(&shell, &releases, &local)
            .run(&plan(false, Vec::new()), &mut Vec::new())
            .await
            .unwrap();
        assert_eq!(report.version, "0.2.0");
        assert!(releases.downloads.lock().unwrap().is_empty());
        let scripts = shell.scripts();
        assert!(
            !scripts
                .iter()
                .any(|script| script.contains("daemon install") || script.contains("restart"))
        );
    }

    #[tokio::test]
    async fn a_newer_release_replaces_the_binary_and_restarts_the_service() {
        let shell = FakeShell::new("x86_64\ntmrw 0.1.0 (commit a, built b)\nservice\n");
        let releases = releases("0.2.0");
        let local = local("0.2.0");
        Bootstrap::new(&shell, &releases, &local)
            .run(&plan(false, Vec::new()), &mut Vec::new())
            .await
            .unwrap();
        let scripts = shell.scripts();
        assert!(
            scripts
                .iter()
                .any(|script| script.contains("restart tmrw.service"))
        );
        assert!(
            !scripts
                .iter()
                .any(|script| script.contains("daemon install"))
        );
    }

    #[tokio::test]
    async fn dev_needs_a_dev_build_of_the_same_arch() {
        let releases = releases("0.2.0");
        let shell = FakeShell::new("x86_64\n\n");
        let error = Bootstrap::new(&shell, &releases, &local("0.2.0"))
            .run(&plan(true, Vec::new()), &mut Vec::new())
            .await
            .unwrap_err();
        assert!(error.contains("-dev build"));
        let shell = FakeShell::new("aarch64\n\n");
        let error = Bootstrap::new(&shell, &releases, &local("0.3.0-dev+abc"))
            .run(&plan(true, Vec::new()), &mut Vec::new())
            .await
            .unwrap_err();
        assert!(error.contains("aarch64"));
    }

    #[tokio::test]
    async fn a_failed_account_is_reported_not_fatal() {
        let mut shell = FakeShell::new("x86_64\ntmrw 0.2.0 (commit a, built b)\nservice\n");
        shell.rules.push(("auth import", Err("exists".to_owned())));
        let account = Transfer {
            provider: "openai".into(),
            name: "perso".into(),
            source: "codex",
            file: "auth.json",
            tokens: b"x".to_vec(),
            delegated: false,
        };
        let report = Bootstrap::new(&shell, &releases("0.2.0"), &local("0.2.0"))
            .run(&plan(false, vec![account]), &mut Vec::new())
            .await
            .unwrap();
        assert_eq!(
            report.failed_accounts,
            [("openai/perso".to_owned(), "exists".to_owned())]
        );
    }
}

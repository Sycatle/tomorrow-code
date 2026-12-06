//! `tmrw install`, `tmrw update` and `tmrw uninstall`: signed releases of the repository. The
//! installed daemon also takes them by itself (`daemon::updater`), unless `autoUpdates` is `false`
//! or `DISABLE_AUTOUPDATER` is set; nothing is fetched at the start of a session.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use tmrw_config::{Dirs, Schema, SettingsStore};

const REPOSITORY: &str = "tomorrow-dev/tomorrow-code";
/// The key the releases are signed with (`release/release.sh`); empty until it is generated.
const PUBLIC_KEY: &str = include_str!("../minisign.pub");

/// What a release is asked for: a channel or one version.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Wanted {
    Latest,
    Stable,
    Version(String),
}

impl Wanted {
    fn parse(text: &str) -> Self {
        match text {
            "latest" => Self::Latest,
            "stable" => Self::Stable,
            version => Self::Version(version.trim_start_matches('v').to_owned()),
        }
    }
}

/// A SemVer version, ordered as the releases are: `X.Y.Z-nightly.N` before `X.Y.Z`, the old
/// `nightly.<date>` before any `nightly.N` of the same base. A local `-dev+<sha>` build is only
/// replaced by a release whose commit contains `<sha>`: never by an older one, nor when that is unknown.
#[derive(Debug, PartialEq, Eq)]
struct Version {
    core: [u64; 3],
    pre: Vec<String>,
    build: String,
}

impl Version {
    fn parse(text: &str) -> Self {
        let text = text.trim_start_matches('v');
        let (text, build) = text.split_once('+').unwrap_or((text, ""));
        let (core, pre) = text.split_once('-').unwrap_or((text, ""));
        let mut parts = core.split('.').map(|part| part.parse().unwrap_or(0));
        Self {
            core: [(); 3].map(|()| parts.next().unwrap_or(0)),
            pre: pre
                .split('.')
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect(),
            build: build.to_owned(),
        }
    }

    /// The commit a clean `-dev+<sha>` build was made from; none for a release or a dirty build.
    fn dev_commit(&self) -> Option<&str> {
        (self.dev() && !self.build.is_empty() && !self.build.contains('.')).then_some(&self.build)
    }

    fn dev(&self) -> bool {
        self.pre.first().is_some_and(|tag| tag == "dev")
    }

    /// The old nightlies were numbered by date (`nightly.202612051353`), the new ones count from 1.
    fn dated(&self) -> bool {
        self.pre.len() == 2 && self.pre[0] == "nightly" && self.pre[1].len() >= 8
    }

    /// Whether this release should replace the binary of version `current`. For a dev build,
    /// `contains` tells whether the release's commit contains the build's commit (`None`: unknown).
    fn replaces(&self, current: &str, contains: Option<bool>) -> bool {
        let current = Self::parse(current);
        if current.dev() {
            return current.dev_commit().is_some() && contains == Some(true);
        }
        self.cmp(&current) == std::cmp::Ordering::Greater
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        self.core.cmp(&other.core).then_with(|| {
            match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => return Ordering::Equal,
                (true, false) => return Ordering::Greater,
                (false, true) => return Ordering::Less,
                (false, false) => {}
            }
            match (self.dated(), other.dated()) {
                (true, false) if other.pre[0] == "nightly" => return Ordering::Less,
                (false, true) if self.pre[0] == "nightly" => return Ordering::Greater,
                _ => {}
            }
            for (left, right) in self.pre.iter().zip(&other.pre) {
                let order = match (left.parse::<u64>(), right.parse::<u64>()) {
                    (Ok(left), Ok(right)) => left.cmp(&right),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => left.cmp(right),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
            self.pre.len().cmp(&other.pre.len())
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    /// The commit released (`release.sh` passes `--target <sha>`).
    #[serde(default)]
    target_commitish: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    url: String,
}

impl Release {
    fn version(&self) -> &str {
        self.tag_name.trim_start_matches('v')
    }

    fn asset(&self, name: &str) -> Result<&Asset, String> {
        self.assets
            .iter()
            .find(|asset| asset.name == name)
            .ok_or_else(|| format!("release {} has no asset {name}", self.tag_name))
    }
}

/// The GitHub releases of the repository, read with the token of `gh` while it is private.
struct Releases {
    client: reqwest::Client,
    token: Option<String>,
}

impl Releases {
    fn new() -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("tmrw/", env!("TMRW_VERSION")))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            client,
            token: token(),
        })
    }

    async fn get(&self, url: &str, accept: &str) -> Result<reqwest::Response, String> {
        let mut request = self.client.get(url).header("Accept", accept);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| error.to_string())
    }

    async fn release(&self, wanted: &Wanted) -> Result<Release, String> {
        let api = format!("https://api.github.com/repos/{REPOSITORY}/releases");
        let url = match wanted {
            Wanted::Version(version) => format!("{api}/tags/v{version}"),
            Wanted::Latest | Wanted::Stable => api,
        };
        let value = self
            .get(&url, "application/vnd.github+json")
            .await?
            .json::<serde_json::Value>()
            .await
            .map_err(|error| error.to_string())?;
        let releases: Vec<Release> = match wanted {
            Wanted::Version(_) => serde_json::from_value(value).map(|one| vec![one]),
            _ => serde_json::from_value(value),
        }
        .map_err(|error| error.to_string())?;
        releases
            .into_iter()
            .find(|release| *wanted != Wanted::Stable || !release.prerelease)
            .ok_or_else(|| "no release found".to_owned())
    }

    /// Whether the commit of `release` contains `commit`, from the GitHub comparison of both; `None`
    /// when it cannot be told.
    async fn contains(&self, release: &Release, commit: &str) -> Option<bool> {
        if release.target_commitish.len() < 40 {
            return None;
        }
        let url = format!(
            "https://api.github.com/repos/{REPOSITORY}/compare/{commit}...{}",
            release.target_commitish
        );
        let value: serde_json::Value = self
            .get(&url, "application/vnd.github+json")
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        match value.get("status")?.as_str()? {
            "ahead" | "identical" => Some(true),
            "behind" | "diverged" => Some(false),
            _ => None,
        }
    }

    /// The binary of `release` for this machine, once its signature is checked.
    async fn verified(&self, release: &Release) -> Result<Vec<u8>, String> {
        self.verified_for(release, std::env::consts::ARCH).await
    }

    /// The binary of `release` for a machine of `arch`, once its signature is checked.
    async fn verified_for(&self, release: &Release, arch: &str) -> Result<Vec<u8>, String> {
        let name = asset_name(arch);
        let bytes = self.bytes(release.asset(&name)?).await?;
        let signature = self
            .bytes(release.asset(&format!("{name}.minisig"))?)
            .await?;
        verify(&bytes, &String::from_utf8_lossy(&signature))?;
        Ok(bytes)
    }

    async fn bytes(&self, asset: &Asset) -> Result<Vec<u8>, String> {
        let response = self.get(&asset.url, "application/octet-stream").await?;
        response
            .bytes()
            .await
            .map(|bytes| bytes.to_vec())
            .map_err(|error| error.to_string())
    }
}

fn token() -> Option<String> {
    let env = ["GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    env.or_else(|| {
        let output = std::process::Command::new("gh")
            .args(["auth", "token"])
            .output()
            .ok()?;
        let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
        (output.status.success() && !text.is_empty()).then_some(text)
    })
}

/// `tmrw-<arch>-unknown-linux-musl`, the name of the binary asset of a release.
fn asset_name(arch: &str) -> String {
    format!("tmrw-{arch}-unknown-linux-musl")
}

/// Checks `signature` (the text of a `.minisig`) over `bytes` against the embedded key.
fn verify(bytes: &[u8], signature: &str) -> Result<(), String> {
    let key = PublicKey::decode(PUBLIC_KEY.trim())
        .map_err(|error| format!("no usable public key is embedded in this binary: {error}"))?;
    let signature = Signature::decode(signature).map_err(|error| error.to_string())?;
    key.verify(bytes, &signature, false)
        .map_err(|error| format!("bad signature: {error}"))
}

/// The binary written beside `target` and renamed over it, so that it is whole or absent.
pub(crate) fn replace(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let folder = target.parent().ok_or("the target has no folder")?;
    fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|error| error.to_string())?;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    fs::set_permissions(file.path(), fs::Permissions::from_mode(0o755))
        .map_err(|error| error.to_string())?;
    file.persist(target)
        .map_err(|error| error.error.to_string())?;
    Ok(())
}

fn channel(dirs: &Dirs) -> Wanted {
    Wanted::parse(&channel_name(dirs))
}

/// The `autoUpdatesChannel` setting of this machine: `latest`, `stable` or a version.
pub(crate) fn channel_name(dirs: &Dirs) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    let store = SettingsStore::open(Schema::builtin(), &cwd, dirs.config());
    let effective = store.get("autoUpdatesChannel", None).ok();
    effective
        .as_ref()
        .and_then(|effective| effective.value()?.as_str().map(str::to_owned))
        .unwrap_or_else(|| "latest".to_owned())
}

/// Whether `version` is a local `-dev+<sha>` build.
pub(crate) fn is_dev(version: &str) -> bool {
    Version::parse(version).dev()
}

/// Whether the release `release` should replace a binary of version `current`, a dev build being
/// kept since whether the release contains it is not known here.
pub(crate) fn replaces(release: &str, current: &str) -> bool {
    Version::parse(release).replaces(current, None)
}

/// The signed releases of the repository, for a machine of any architecture (`tmrw remote add`).
pub(crate) struct SignedReleases;

impl crate::bootstrap::Releases for SignedReleases {
    async fn version(&self, channel: &str) -> Result<String, String> {
        let release = Releases::new()?.release(&Wanted::parse(channel)).await?;
        Ok(release.version().to_owned())
    }

    async fn binary(&self, channel: &str, arch: &str) -> Result<(String, Vec<u8>), String> {
        let releases = Releases::new()?;
        let release = releases.release(&Wanted::parse(channel)).await?;
        let bytes = releases.verified_for(&release, arch).await?;
        Ok((release.version().to_owned(), bytes))
    }
}

/// Whether the installed daemon takes the releases by itself: `autoUpdates` (on by default), and
/// `DISABLE_AUTOUPDATER` as in Claude Code.
pub(crate) fn automatic(dirs: &Dirs) -> bool {
    if std::env::var("DISABLE_AUTOUPDATER").is_ok_and(|value| !value.is_empty() && value != "0") {
        return false;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let store = SettingsStore::open(Schema::builtin(), &cwd, dirs.config());
    let effective = store.get("autoUpdates", None).ok();
    effective
        .as_ref()
        .and_then(|effective| effective.value()?.as_bool())
        .unwrap_or(true)
}

/// A release newer than this binary, downloaded and verified, not yet in place.
pub(crate) struct Downloaded {
    pub version: String,
    pub bytes: Vec<u8>,
}

/// The release of the channel when it is neither this binary's version nor one of `rejected`.
pub(crate) async fn newer(dirs: &Dirs, rejected: &[String]) -> Result<Option<Downloaded>, String> {
    let releases = Releases::new()?;
    let release = releases.release(&channel(dirs)).await?;
    let version = release.version().to_owned();
    let current = env!("TMRW_VERSION");
    let contains = match Version::parse(current).dev_commit() {
        Some(commit) => releases.contains(&release, commit).await,
        None => None,
    };
    if !Version::parse(&version).replaces(current, contains) || rejected.contains(&version) {
        return Ok(None);
    }
    let bytes = releases.verified(&release).await?;
    Ok(Some(Downloaded { version, bytes }))
}

fn install_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/bin/tmrw"))
}

async fn fetch(
    wanted: &Wanted,
    target: &Path,
    current: Option<&str>,
    out: &mut impl Write,
) -> Result<(), String> {
    let releases = Releases::new()?;
    let release = releases.release(wanted).await?;
    if let Some(current) = current {
        let contains = match Version::parse(current).dev_commit() {
            Some(commit) => releases.contains(&release, commit).await,
            None => None,
        };
        if !Version::parse(release.version()).replaces(current, contains) {
            let _ = writeln!(out, "tmrw {} is up to date", release.version());
            return Ok(());
        }
    }
    let bytes = releases.verified(&release).await?;
    replace(target, &bytes)?;
    let _ = writeln!(
        out,
        "tmrw {} installed in {}",
        release.version(),
        target.display()
    );
    Ok(())
}

fn finish(result: Result<(), String>, err: &mut impl Write) -> i32 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(err, "Error: {error}");
            1
        }
    }
}

/// `tmrw install [channel|version]`: puts a verified release in `~/.local/bin/tmrw`.
pub async fn install(
    target: Option<&str>,
    dirs: &Dirs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let wanted = target.map_or_else(|| channel(dirs), Wanted::parse);
    let result = match install_path() {
        Some(path) => fetch(&wanted, &path, None, out).await,
        None => Err("HOME is not set".to_owned()),
    };
    finish(result, err)
}

/// `tmrw update`: replaces the running binary by the newest release of the channel.
pub async fn update(dirs: &Dirs, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let result = match std::env::current_exe() {
        Ok(path) => fetch(&channel(dirs), &path, Some(env!("TMRW_VERSION")), out).await,
        Err(error) => Err(error.to_string()),
    };
    finish(result, err)
}

/// `tmrw uninstall [--purge]`: removes `~/.local/bin/tmrw`, and with `purge` the folders of tmrw.
pub fn uninstall(purge: bool, dirs: &Dirs, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let mut paths = install_path().into_iter().collect::<Vec<_>>();
    if purge {
        paths.extend([dirs.data(), dirs.state(), dirs.config()].map(Path::to_path_buf));
    }
    let mut code = 0;
    for path in paths {
        let removed = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match removed {
            Ok(()) => {
                let _ = writeln!(out, "removed {}", path.display());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                let _ = writeln!(err, "Error: {}: {error}", path.display());
                code = 1;
            }
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::Version;

    fn replaces(release: &str, current: &str) -> bool {
        Version::parse(release).replaces(current, None)
    }

    #[test]
    fn version_orders_nightly_counters_numerically() {
        assert!(replaces("0.2.0-nightly.10", "0.2.0-nightly.9"));
        assert!(!replaces("0.2.0-nightly.9", "0.2.0-nightly.10"));
        assert!(!replaces("0.2.0-nightly.3", "0.2.0-nightly.3"));
        assert!(replaces("0.2.0", "0.2.0-nightly.12"));
        assert!(replaces("0.3.0-nightly.1", "0.2.0"));
        assert!(!replaces("0.2.0-nightly.1", "0.2.0"));
    }

    #[test]
    fn version_dev_build_is_replaced_only_by_a_release_containing_it() {
        let nightly = Version::parse("0.1.0-nightly.202612051837");
        assert!(!nightly.replaces("0.1.0-dev+f5a10e94", Some(false)));
        assert!(!nightly.replaces("0.1.0-dev+f5a10e94", None));
        assert!(nightly.replaces("0.1.0-dev+f5a10e94", Some(true)));
        let counter = Version::parse("0.1.0-nightly.3");
        assert!(!counter.replaces("0.1.0-dev+f5a10e94", Some(false)));
        assert!(counter.replaces("0.1.0-dev+f5a10e94", Some(true)));
        assert!(!counter.replaces("0.2.0-dev+abc1234.dirty", Some(true)));
        assert!(!replaces("0.1.0", "0.1.0-dev+abc1234"));
        assert_eq!(
            Version::parse("0.1.0-dev+f5a10e94").dev_commit(),
            Some("f5a10e94")
        );
    }

    #[test]
    fn version_dated_nightly_is_older_than_counter() {
        assert!(replaces("0.1.0-nightly.1", "0.1.0-nightly.202612051837"));
        assert!(replaces("0.2.0-nightly.1", "0.1.0-nightly.202612051837"));
        assert!(!replaces("0.1.0-nightly.202612051837", "0.1.0-nightly.2"));
        assert!(replaces(
            "v0.1.0-nightly.202612051837",
            "0.1.0-nightly.202612051353"
        ));
    }
}

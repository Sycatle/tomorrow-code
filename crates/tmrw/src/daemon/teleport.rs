//! The package of a session for teleportation: its journal records, a git bundle of the commits
//! the target lacks, and the work not committed (the diff and the untracked files that git does
//! not ignore). Ignored files (.env, target, node_modules) never leave. Secrets are masked in
//! the whole package. Nothing is pushed to origin.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use tmrw_policy::SecretScanner;
use tmrw_store::{Journal, SessionPackage};
use tokio::io::AsyncWriteExt;

use super::protocol::{INVALID_REQUEST, REFUSED, RpcError};

fn refused(message: impl Into<String>) -> RpcError {
    RpcError::new(REFUSED, message)
}

/// Runs git in `dir`, feeding `input` to its stdin; its raw stdout.
async fn git(dir: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>, RpcError> {
    let mut child = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| refused(format!("cannot run git: {error}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A git that stops reading closes the pipe; its status says why.
        let _ = stdin.write_all(input).await;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|error| refused(error.to_string()))?;
    match output.status.success() {
        true => Ok(output.stdout),
        false => Err(refused(format!(
            "git {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

async fn text(dir: &Path, args: &[&str]) -> Result<String, RpcError> {
    let out = git(dir, args, &[]).await?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

fn open(journal: Option<&Path>) -> Result<Journal, RpcError> {
    let path = journal.ok_or_else(|| refused("the daemon has no journal"))?;
    Journal::open(path).map_err(|error| refused(error.to_string()))
}

fn mask(text: &str) -> String {
    let mut masked = text.to_owned();
    SecretScanner::shared().mask(&mut masked);
    masked
}

/// The diff with the secrets of its added lines masked; the hunks keep their line counts.
fn mask_diff(diff: &[u8]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(diff) else {
        return diff.to_vec();
    };
    let mut binary = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if line.starts_with("diff --git") {
            binary = false;
        } else if line.starts_with("GIT binary patch") {
            binary = true;
        }
        match line
            .strip_prefix('+')
            .filter(|_| !binary && !line.starts_with("+++"))
        {
            Some(added) => {
                out.push('+');
                out.push_str(&mask(added));
            }
            None => out.push_str(line),
        }
    }
    out.into_bytes()
}

/// The sessions that left for another host, `teleported.json` beside the journal: they stay in
/// the journal, read-only, and say where they went.
pub struct Departures(PathBuf);

impl Departures {
    pub fn beside(journal: &Path) -> Self {
        Self(journal.with_file_name("teleported.json"))
    }

    fn load(&self) -> serde_json::Map<String, Value> {
        std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self, map: &serde_json::Map<String, Value>) -> std::io::Result<()> {
        std::fs::write(&self.0, Value::Object(map.clone()).to_string())
    }

    /// The host `session` went to, if it is away.
    pub fn host(&self, session: &str) -> Option<String> {
        self.load().get(session)?.as_str().map(str::to_owned)
    }

    fn set(&self, session: &str, host: Option<&str>) -> std::io::Result<()> {
        let mut map = self.load();
        match host {
            Some(host) => map.insert(session.to_owned(), json!(host)),
            None => map.remove(session),
        };
        self.save(&map)
    }
}

/// `teleport.freeze`: the session `session` is read-only here, gone to `host`.
pub(super) fn freeze(journal: Option<&Path>, params: &Value) -> Result<Value, RpcError> {
    let path = journal.ok_or_else(|| refused("the daemon has no journal"))?;
    let (Some(session), Some(host)) = (params["session"].as_str(), params["host"].as_str()) else {
        return Err(RpcError::new(
            INVALID_REQUEST,
            "teleport.freeze needs a session and a host",
        ));
    };
    Departures::beside(path)
        .set(session, Some(host))
        .map_err(|error| refused(error.to_string()))?;
    Ok(json!({}))
}

/// `teleport.export`: the package of the session `session`; `have` lists the commits the target
/// already holds.
pub(super) async fn export(journal: Option<&Path>, params: &Value) -> Result<Value, RpcError> {
    let id = params["session"]
        .as_str()
        .ok_or_else(|| RpcError::new(INVALID_REQUEST, "teleport.export needs a session"))?;
    let mut package = open(journal)?
        .export_package(id)
        .map_err(|error| refused(error.to_string()))?
        .ok_or_else(|| refused(format!("unknown session {id}")))?;
    package.mask(|text| SecretScanner::shared().mask(text));
    let cwd = PathBuf::from(package.cwd().unwrap_or_default());
    let code = export_code(&cwd, &params["have"]).await?;
    Ok(json!({ "journal": package.to_json(), "code": code }))
}

/// `teleport.code_export`: the code of the working directory `cwd` alone, for a node that has no
/// session of its own yet.
pub(super) async fn export_code(cwd: &Path, have_params: &Value) -> Result<Value, RpcError> {
    let top = PathBuf::from(text(&cwd, &["rev-parse", "--show-toplevel"]).await?);
    let head = text(&top, &["rev-parse", "HEAD"]).await?;
    let branch = text(&top, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .ok()
        .filter(|name| name != "HEAD");
    let origin = text(&top, &["config", "--get", "remote.origin.url"])
        .await
        .unwrap_or_default();

    let mut have = Vec::new();
    for commit in have_params
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let spec = format!("{commit}^{{commit}}");
        if text(&top, &["rev-parse", "--verify", "-q", &spec])
            .await
            .is_ok()
        {
            have.push(format!("^{commit}"));
        }
    }
    let target_has_head = have.iter().any(|exclusion| exclusion[1..] == head);
    let bundle = match target_has_head {
        true => Vec::new(),
        false => {
            let dir = tempfile::tempdir().map_err(|error| refused(error.to_string()))?;
            let file = dir.path().join("code.bundle");
            let file_arg = file.to_string_lossy().into_owned();
            let mut args = vec!["bundle", "create", &file_arg, "HEAD"];
            args.extend(have.iter().map(String::as_str));
            git(&top, &args, &[]).await?;
            std::fs::read(&file).map_err(|error| refused(error.to_string()))?
        }
    };
    let diff = mask_diff(&git(&top, &["diff", "HEAD", "--binary"], &[]).await?);
    let listed = git(
        &top,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        &[],
    )
    .await?;
    let mut untracked = Vec::new();
    for name in listed
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        let name = String::from_utf8_lossy(name).into_owned();
        let path = top.join(&name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let data = std::fs::read(&path).map_err(|error| refused(error.to_string()))?;
        let data = match std::str::from_utf8(&data) {
            Ok(content) => mask(content).into_bytes(),
            Err(_) => data,
        };
        untracked.push(json!({"path": name, "data": BASE64.encode(data)}));
    }
    Ok(json!({
        "origin": origin,
        "branch": branch,
        "head": head,
        "subdir": cwd.strip_prefix(&top).unwrap_or(Path::new("")),
        "top": top,
        "bundle": BASE64.encode(bundle),
        "diff": BASE64.encode(diff),
        "untracked": untracked,
    }))
}

/// A folder name for the origin of a repository, or for its path when it has none.
fn repository_key(origin: &str, top: &str) -> String {
    let source = if origin.is_empty() { top } else { origin };
    let key: String = source
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    key.trim_matches('-').to_owned()
}

fn decode(value: &Value) -> Result<Vec<u8>, RpcError> {
    BASE64
        .decode(value.as_str().unwrap_or_default())
        .map_err(|error| RpcError::new(INVALID_REQUEST, error.to_string()))
}

/// `teleport.import`: the `package` the export of another daemon made. The code is cloned under
/// `repos/<key of the origin>`, a worktree and its branch are made, the uncommitted work is laid
/// over, and the session is written with its working directory moved there.
pub(super) async fn import(journal: Option<&Path>, params: &Value) -> Result<Value, RpcError> {
    let invalid = |message: String| RpcError::new(INVALID_REQUEST, message);
    let exported = &params["package"];
    let mut package = SessionPackage::from_json(exported["journal"].as_str().unwrap_or_default())
        .map_err(invalid)?;
    let journal_path = journal.ok_or_else(|| refused("the daemon has no journal"))?;
    let store = open(journal)?;
    if store
        .has_session(package.root())
        .map_err(|error| refused(error.to_string()))?
    {
        // The session comes back to a host it left: its frozen copy gives way.
        let away = Departures::beside(journal_path)
            .host(package.root())
            .is_some();
        if !away {
            return Err(refused(format!(
                "session {} is already here",
                package.root()
            )));
        }
        store
            .delete_session(package.root())
            .map_err(|error| refused(error.to_string()))?;
    }
    let data = journal_path.parent().unwrap_or(Path::new("."));
    let session = package.root().to_owned();
    let (cwd, branch, repo) = import_code(data, &exported["code"], &session).await?;
    if let Some(from) = package.cwd().map(str::to_owned) {
        package.move_cwd(&from, &cwd.to_string_lossy());
    }
    store
        .import_package(&package)
        .map_err(|error| refused(error.to_string()))?;
    Departures::beside(journal_path)
        .set(&session, None)
        .map_err(|error| refused(error.to_string()))?;
    Ok(json!({"session": session, "cwd": cwd, "branch": branch, "repository": repo}))
}

/// Lays the `code` of an export out in a worktree named `session` under `data/repos`: the
/// working directory, the branch and the repository.
pub(super) async fn import_code(
    data: &Path,
    code: &Value,
    session: &str,
) -> Result<(PathBuf, String, PathBuf), RpcError> {
    let invalid = |message: String| RpcError::new(INVALID_REQUEST, message);
    let head = code["head"]
        .as_str()
        .ok_or_else(|| invalid("no head".to_owned()))?;
    let key = repository_key(
        code["origin"].as_str().unwrap_or_default(),
        code["top"].as_str().unwrap_or_default(),
    );
    let repo = data.join("repos").join(&key);
    if !repo.join(".git").exists() {
        std::fs::create_dir_all(&repo).map_err(|error| refused(error.to_string()))?;
        git(&repo, &["init", "-q"], &[]).await?;
        // The branch the repository starts on is not one the session may ask for.
        git(
            &repo,
            &["symbolic-ref", "HEAD", "refs/heads/teleport-base"],
            &[],
        )
        .await?;
    }
    let spec = format!("{head}^{{commit}}");
    if git(&repo, &["rev-parse", "--verify", "-q", &spec], &[])
        .await
        .is_err()
    {
        let bundle = decode(&code["bundle"])?;
        if bundle.is_empty() {
            return Err(refused(format!(
                "the commit {head} is not here and the package has no bundle"
            )));
        }
        let dir = tempfile::tempdir().map_err(|error| refused(error.to_string()))?;
        let file = dir.path().join("code.bundle");
        std::fs::write(&file, bundle).map_err(|error| refused(error.to_string()))?;
        git(
            &repo,
            &["fetch", "-q", &file.to_string_lossy(), "HEAD"],
            &[],
        )
        .await?;
    }
    let branch = code["branch"]
        .as_str()
        .map_or_else(|| format!("teleport/{session}"), str::to_owned);
    let worktree = data
        .join("repos")
        .join(format!("{key}.worktrees"))
        .join(session);
    if !worktree.exists() {
        std::fs::create_dir_all(worktree.parent().unwrap_or(data))
            .map_err(|error| refused(error.to_string()))?;
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-B",
                &branch,
                &worktree.to_string_lossy(),
                head,
            ],
            &[],
        )
        .await?;
    }
    let diff = decode(&code["diff"])?;
    if !diff.is_empty() {
        git(
            &worktree,
            &["apply", "--binary", "--whitespace=nowarn", "-"],
            &diff,
        )
        .await?;
    }
    for file in code["untracked"].as_array().into_iter().flatten() {
        let relative = Path::new(file["path"].as_str().unwrap_or_default());
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(invalid(format!(
                "untracked path {} leaves the worktree",
                relative.display()
            )));
        }
        let path = worktree.join(relative);
        let data = decode(&file["data"])?;
        std::fs::create_dir_all(path.parent().unwrap_or(&worktree))
            .and_then(|()| std::fs::write(&path, data))
            .map_err(|error| refused(error.to_string()))?;
    }
    let cwd = worktree.join(code["subdir"].as_str().unwrap_or_default());
    Ok((cwd, branch, repo))
}

/// The commit a working directory stands on.
pub(super) async fn head(dir: &Path) -> Result<String, RpcError> {
    text(dir, &["rev-parse", "HEAD"]).await
}

/// `teleport.code_export`: the code of `cwd` alone, the commits `have` names left out.
pub(super) async fn code_export(params: &Value) -> Result<Value, RpcError> {
    let cwd = params["cwd"]
        .as_str()
        .ok_or_else(|| RpcError::new(INVALID_REQUEST, "teleport.code_export needs a cwd"))?;
    export_code(Path::new(cwd), &params["have"]).await
}

/// `teleport.code_import`: the `code` of an export laid out in a worktree named `name`.
pub(super) async fn code_import(journal: Option<&Path>, params: &Value) -> Result<Value, RpcError> {
    let data = journal
        .and_then(Path::parent)
        .ok_or_else(|| refused("the daemon has no journal"))?;
    let name = params["name"]
        .as_str()
        .ok_or_else(|| RpcError::new(INVALID_REQUEST, "teleport.code_import needs a name"))?;
    let (cwd, branch, _) = import_code(data, &params["code"], name).await?;
    Ok(json!({"cwd": cwd, "branch": branch}))
}

/// Brings the commits of an export back into `worktree`, which stands on them afterwards: the
/// branch a remote worker made returns to the engine that merges it.
pub(super) async fn land(worktree: &Path, code: &Value) -> Result<(), RpcError> {
    let head = code["head"]
        .as_str()
        .ok_or_else(|| RpcError::new(INVALID_REQUEST, "no head"))?;
    let spec = format!("{head}^{{commit}}");
    if git(worktree, &["rev-parse", "--verify", "-q", &spec], &[])
        .await
        .is_err()
    {
        let bundle = decode(&code["bundle"])?;
        if bundle.is_empty() {
            return Err(refused(format!("the commit {head} did not come back")));
        }
        let dir = tempfile::tempdir().map_err(|error| refused(error.to_string()))?;
        let file = dir.path().join("code.bundle");
        std::fs::write(&file, bundle).map_err(|error| refused(error.to_string()))?;
        git(
            worktree,
            &["fetch", "-q", &file.to_string_lossy(), "HEAD"],
            &[],
        )
        .await?;
    }
    git(worktree, &["reset", "-q", "--hard", head], &[]).await?;
    Ok(())
}

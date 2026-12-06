//! Where a new session starts (decision « Projets, groupes et hôtes », Routage): the places of this
//! machine and of the hosts of `remotes.json`, the router of the registry, and the start on a host
//! in the copy of the project there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::client::Bridge;
use super::jobs::{Card, JobState, Launch};
use super::protocol;
use crate::projects::route::{Place, Route, Router};
use crate::projects::{LOCAL, RegistryFile};
use crate::remote::{Ssh, hosts};

/// How long one host gets to say how busy it is.
const PROBE: Duration = Duration::from_secs(8);

/// The hosts this machine starts sessions on; a double in the tests.
pub(super) trait Hosts: Send + Sync {
    /// The places of the hosts, online or not.
    fn places(&self) -> BoxFuture<'_, Vec<Place>>;

    /// The bridge to the daemon of `host`.
    fn bridge<'a>(&'a self, host: &'a str) -> BoxFuture<'a, Result<Box<dyn Bridge>, String>>;

    /// Runs `script` with `sh` on `host`, `input` on its stdin; its stdout.
    fn run<'a>(
        &'a self,
        host: &'a str,
        script: &'a str,
        input: &'a [u8],
    ) -> BoxFuture<'a, Result<String, String>>;
}

/// The repositories of this machine, as the copy of a host needs them; a double in the tests.
pub(super) trait LocalGit: Send + Sync {
    /// `owner/name` of the GitHub remote of the repository at `folder`.
    fn github(&self, folder: &Path) -> Option<String>;

    /// A `git bundle` of every branch of the repository at `folder`.
    fn bundle<'a>(&'a self, folder: &'a Path) -> BoxFuture<'a, Result<Vec<u8>, String>>;

    /// Fetches `branch` of the copy at `path` on `host` into the repository at `folder`.
    fn fetch<'a>(
        &'a self,
        folder: &'a Path,
        host: &'a str,
        path: &'a str,
        branch: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// `git` on this machine.
pub(super) struct Git;

impl LocalGit for Git {
    fn github(&self, folder: &Path) -> Option<String> {
        crate::projects::github_remote(folder)
    }

    fn bundle<'a>(&'a self, folder: &'a Path) -> BoxFuture<'a, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let output = tokio::process::Command::new("git")
                .args(["bundle", "create", "-", "--all"])
                .current_dir(folder)
                .output()
                .await
                .map_err(|error| error.to_string())?;
            match output.status.success() {
                true => Ok(output.stdout),
                false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            }
        })
    }

    fn fetch<'a>(
        &'a self,
        folder: &'a Path,
        host: &'a str,
        path: &'a str,
        branch: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let output = tokio::process::Command::new("git")
                .args(["fetch", "-q", &format!("{host}:{path}")])
                .arg(format!("+refs/heads/{branch}:refs/heads/{branch}"))
                .current_dir(folder)
                .output()
                .await
                .map_err(|error| error.to_string())?;
            match output.status.success() {
                true => Ok(()),
                false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            }
        })
    }
}

/// The host's side of `session.diff`: the change of the checkout at `cwd` against the base of
/// its branch, uncommitted work included.
pub(super) async fn diff_of(cwd: &Path) -> Result<String, String> {
    let base = super::review::merge_base(cwd).unwrap_or_else(|| "HEAD".to_owned());
    git_out(cwd, &["diff", &base]).await
}

/// The host's side of `session.diff`, whole: the diff of the checkout at `cwd`, its branch, its
/// head and how many commits it holds over its base.
pub(super) async fn checkout_of(cwd: &Path) -> Result<Value, String> {
    let diff = diff_of(cwd).await?;
    let base = super::review::merge_base(cwd).unwrap_or_else(|| "HEAD".to_owned());
    let branch = git_out(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
    let head = git_out(cwd, &["rev-parse", "HEAD"]).await?;
    let ahead = git_out(cwd, &["rev-list", "--count", &format!("{base}..HEAD")])
        .await?
        .trim()
        .parse::<u32>()
        .unwrap_or_default();
    Ok(json!({
        "diff": diff,
        "branch": branch.trim(),
        "head": head.trim(),
        "ahead": ahead,
    }))
}

async fn git_out(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let output = tokio::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .map_err(|error| error.to_string())?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    }
}

/// The places left on a host whose ceiling is `places` (the default one for an older daemon that
/// does not say it) and whose sessions are `cards`.
fn free_places(places: Option<usize>, cards: &[Card]) -> usize {
    let running = cards
        .iter()
        .filter(|card| card.state != JobState::Exited)
        .count();
    places
        .unwrap_or(super::queue::DEFAULT_CAP)
        .saturating_sub(running)
}

/// `text` as one word of `sh`.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The hosts of `remotes.json`, reached over SSH.
pub(super) struct SshHosts {
    ssh: Ssh,
    remotes: PathBuf,
}

impl SshHosts {
    pub(super) fn of(dirs: &tmrw_config::Dirs) -> Self {
        Self::new(Ssh::from_config(dirs), dirs.config().join("remotes.json"))
    }

    pub(super) fn new(ssh: Ssh, remotes: PathBuf) -> Self {
        Self { ssh, remotes }
    }

    /// The free places of `host`: its own ceiling less the sessions that run there.
    async fn look(&self, host: &str) -> Option<usize> {
        let mut client = self.ssh.client(host).ok()?;
        let status = client.status().await.ok()?;
        let list = client.call(protocol::JOB_LIST, Value::Null).await.ok()?;
        let cards: Vec<Card> = serde_json::from_value(list).ok()?;
        Some(free_places(status.places, &cards))
    }
}

impl Hosts for SshHosts {
    fn places(&self) -> BoxFuture<'_, Vec<Place>> {
        Box::pin(async move {
            let mut places = Vec::new();
            for host in hosts(&self.remotes) {
                let free = tokio::time::timeout(PROBE, self.look(&host)).await;
                places.push(match free.ok().flatten() {
                    Some(free) => Place::new(host, true, free),
                    None => Place::new(host, false, 0),
                });
            }
            places
        })
    }

    fn bridge<'a>(&'a self, host: &'a str) -> BoxFuture<'a, Result<Box<dyn Bridge>, String>> {
        Box::pin(async move {
            let client = self.ssh.client(host).map_err(|error| error.to_string())?;
            Ok(Box::new(client) as Box<dyn Bridge>)
        })
    }

    fn run<'a>(
        &'a self,
        host: &'a str,
        script: &'a str,
        input: &'a [u8],
    ) -> BoxFuture<'a, Result<String, String>> {
        use crate::bootstrap::Shell;
        Box::pin(async move {
            crate::remote::HostShell::new(&self.ssh, host)
                .run(script, input)
                .await
        })
    }
}

/// A route and the places it was chosen among, as the start shows them.
#[derive(Debug)]
pub(super) struct Routed {
    pub(super) route: Route,
    pub(super) places: Vec<Place>,
}

impl Routed {
    /// As the web shows it before the start.
    pub(super) fn view(&self) -> tmrw_web_types::HostRoute {
        tmrw_web_types::HostRoute {
            host: self.route.host.clone(),
            why: self.route.why.label().to_owned(),
            places: self
                .places
                .iter()
                .map(|place| tmrw_web_types::HostPlace {
                    host: place.host.clone(),
                    online: place.online,
                    free: u32::try_from(place.free).unwrap_or(u32::MAX),
                })
                .collect(),
        }
    }

    pub(super) fn to_json(&self) -> Value {
        json!(self.view())
    }
}

/// The start of a new session: where it goes, then the start on a host.
pub(super) struct Dispatch<'a> {
    registry: &'a RegistryFile,
    hosts: &'a dyn Hosts,
    git: &'a dyn LocalGit,
}

impl<'a> Dispatch<'a> {
    pub(super) fn new(registry: &'a RegistryFile, hosts: &'a dyn Hosts) -> Self {
        Self::with_git(registry, hosts, &Git)
    }

    pub(super) fn with_git(
        registry: &'a RegistryFile,
        hosts: &'a dyn Hosts,
        git: &'a dyn LocalGit,
    ) -> Self {
        Self {
            registry,
            hosts,
            git,
        }
    }

    /// Where a session of the project at `cwd` goes, `local_free` places left here.
    pub(super) async fn route(
        &self,
        cwd: &Path,
        chosen: Option<&str>,
        local_free: usize,
    ) -> Result<Routed, String> {
        let registry = self.registry.load()?;
        let preferred = registry
            .find(&cwd.display().to_string())
            .and_then(|project| registry.preferred_host(project.id()))
            .map(str::to_owned);
        let mut places = vec![Place::new(LOCAL, true, local_free)];
        places.extend(self.hosts.places().await);
        let route = Router::new(&places).route(chosen, preferred.as_deref())?;
        Ok(Routed { route, places })
    }

    /// Starts `launch` on `host`, in the copy of the project of `launch.cwd` there; the card the
    /// host answers.
    pub(super) async fn place(&self, host: &str, mut launch: Launch) -> Result<Value, String> {
        let local = launch.cwd.display().to_string();
        let registry = self.registry.load()?;
        let project = registry
            .find(&local)
            .ok_or_else(|| format!("{local} is not a project of the registry"))?;
        let copy = match project.copy_on(host) {
            Some(copy) => copy.to_owned(),
            None => {
                let id = project.id().clone();
                let local = PathBuf::from(project.local_path().unwrap_or(&local));
                let copy = self.copy(host, &local).await?;
                self.registry
                    .update(|registry, _| registry.add_copy(&id, host, &copy))?;
                copy
            }
        };
        launch.cwd = PathBuf::from(copy);
        // The host knows its own binary and environment.
        launch.exe = PathBuf::new();
        launch.env = Vec::new();
        let id = launch.id.clone();
        let copy = launch.cwd.display().to_string();
        let mut bridge = self.hosts.bridge(host).await?;
        let card = bridge.call(protocol::JOB_SPAWN, json!(launch)).await?;
        Away::new(&id, host, &local, &copy).keep(&AwayFile::of(self.registry.data()))?;
        Ok(card)
    }
}

impl Dispatch<'_> {
    /// The diff of session `id` on `host`, from the daemon of the host over the bridge: nothing
    /// comes back here, the review reads it as it is there.
    pub(super) async fn diff(&self, host: &str, id: &str) -> Result<Value, String> {
        let mut bridge = self.hosts.bridge(host).await?;
        bridge
            .call(protocol::SESSION_DIFF, json!({ "id": id }))
            .await
    }

    /// The work of a session on `host` in the copy of the project at `local`, on `branch`, comes
    /// back: the host pushes the branch to the GitHub remote, and the delivery goes on as for a
    /// local session; without GitHub, this machine fetches the branch over SSH.
    pub(super) async fn bring_back(
        &self,
        host: &str,
        local: &Path,
        branch: &str,
    ) -> Result<(), String> {
        let registry = self.registry.load()?;
        let project = registry
            .find(&local.display().to_string())
            .ok_or_else(|| format!("{} is not a project of the registry", local.display()))?;
        let copy = project
            .copy_on(host)
            .ok_or_else(|| format!("{} has no copy on {host}", project.name()))?;
        let local = PathBuf::from(project.local_path().unwrap_or(copy));
        if self.git.github(&local).is_some() {
            let script = format!(
                "cd {} && git push -q origin {}",
                quoted(copy),
                quoted(&format!("refs/heads/{branch}:refs/heads/{branch}"))
            );
            return self.hosts.run(host, &script, &[]).await.map(drop);
        }
        self.git.fetch(&local, host, copy, branch).await
    }

    /// Makes the copy of the repository at `local` on `host`, at the same path relative to the
    /// workspace: a clone of its GitHub remote, else of a bundle this machine sends over SSH.
    /// The folder of the copy on the host.
    async fn copy(&self, host: &str, local: &Path) -> Result<String, String> {
        let relative = local
            .strip_prefix(self.registry.folders().workspace())
            .map_err(|_| format!("{} is outside the workspace", local.display()))?;
        let folder = format!(
            "\"${{TMRW_WORKSPACE:-$HOME/Workspace}}\"/{}",
            quoted(&relative.display().to_string())
        );
        let (fetch, input) = match self.git.github(local) {
            Some(repo) => (
                format!(
                    "git clone -q {} \"$d\"",
                    quoted(&format!("git@github.com:{repo}.git"))
                ),
                Vec::new(),
            ),
            None => (
                "b=$(mktemp) && cat > \"$b\" && git clone -q \"$b\" \"$d\" && rm -f \"$b\""
                    .to_owned(),
                self.git.bundle(local).await?,
            ),
        };
        let script = format!(
            "set -e; d={folder}; mkdir -p \"$(dirname \"$d\")\"; [ -d \"$d/.git\" ] || {{ {fetch}; }}; cd \"$d\" && pwd"
        );
        let path = self.hosts.run(host, &script, &input).await?;
        Ok(path.trim().to_owned())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::projects::Folders;

    /// Hosts whose places the test sets; every call that reaches them is kept.
    #[derive(Default)]
    pub(in super::super) struct FakeHosts {
        pub(in super::super) places: Vec<Place>,
        pub(in super::super) calls: Arc<Mutex<Vec<(String, String, Value)>>>,
        /// The scripts run on the hosts, with the size of their input.
        pub(in super::super) scripts: Mutex<Vec<(String, String, usize)>>,
        /// What the daemons of the hosts answer, by method; `{"id": "card"}` otherwise.
        pub(in super::super) answers: Arc<Mutex<Vec<(String, Value)>>>,
    }

    impl FakeHosts {
        fn answer(&self, method: &str, answer: Value) {
            let mut answers = self.answers.lock().unwrap();
            answers.retain(|(known, _)| known != method);
            answers.push((method.to_owned(), answer));
        }
    }

    struct FakeGit(Option<&'static str>);

    /// The fetches FakeGit was asked for.
    static FETCHED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    impl LocalGit for FakeGit {
        fn github(&self, _: &Path) -> Option<String> {
            self.0.map(str::to_owned)
        }

        fn bundle<'a>(&'a self, _: &'a Path) -> BoxFuture<'a, Result<Vec<u8>, String>> {
            Box::pin(async { Ok(b"BUNDLE".to_vec()) })
        }

        fn fetch<'a>(
            &'a self,
            _: &'a Path,
            host: &'a str,
            path: &'a str,
            branch: &'a str,
        ) -> BoxFuture<'a, Result<(), String>> {
            FETCHED
                .lock()
                .unwrap()
                .push(format!("{host}:{path} {branch}"));
            Box::pin(async { Ok(()) })
        }
    }

    struct Recorder(
        String,
        Arc<Mutex<Vec<(String, String, Value)>>>,
        Arc<Mutex<Vec<(String, Value)>>>,
    );

    impl Bridge for Recorder {
        fn call<'a>(
            &'a mut self,
            method: &'a str,
            params: Value,
        ) -> BoxFuture<'a, Result<Value, String>> {
            self.1
                .lock()
                .unwrap()
                .push((self.0.clone(), method.to_owned(), params));
            let answer = self
                .2
                .lock()
                .unwrap()
                .iter()
                .find(|(known, _)| known == method)
                .map_or_else(|| json!({ "id": "card" }), |(_, answer)| answer.clone());
            Box::pin(async move { Ok(answer) })
        }
    }

    impl Hosts for FakeHosts {
        fn places(&self) -> BoxFuture<'_, Vec<Place>> {
            let places = self.places.clone();
            Box::pin(async move { places })
        }

        fn bridge<'a>(&'a self, host: &'a str) -> BoxFuture<'a, Result<Box<dyn Bridge>, String>> {
            let recorder = Recorder(
                host.to_owned(),
                Arc::clone(&self.calls),
                Arc::clone(&self.answers),
            );
            Box::pin(async move { Ok(Box::new(recorder) as Box<dyn Bridge>) })
        }

        fn run<'a>(
            &'a self,
            host: &'a str,
            script: &'a str,
            input: &'a [u8],
        ) -> BoxFuture<'a, Result<String, String>> {
            self.scripts
                .lock()
                .unwrap()
                .push((host.to_owned(), script.to_owned(), input.len()));
            Box::pin(async { Ok("/srv/Workspace/dev/code\n".to_owned()) })
        }
    }

    /// A registry with the repository `dev/code` of a workspace, and that repository.
    pub(in super::super) fn registry() -> (tempfile::TempDir, RegistryFile, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("Workspace");
        let code = workspace.join("dev/code");
        std::fs::create_dir_all(code.join(".git")).unwrap();
        std::fs::write(
            code.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:dev/code.git\n",
        )
        .unwrap();
        let file = RegistryFile::new(
            dir.path(),
            Folders::new(workspace, Some(dir.path().to_path_buf()), vec![]),
        );
        file.update(|registry, folders| registry.add_local(&code, folders).map(drop))
            .unwrap();
        (dir, file, code)
    }

    pub(in super::super) fn launch(cwd: &Path) -> Launch {
        Launch {
            id: "s1".into(),
            name: None,
            cwd: cwd.to_path_buf(),
            exe: PathBuf::from("/usr/bin/tmrw"),
            args: Vec::new(),
            prompt: Some("build".into()),
            env: vec![("SECRET".into(), "x".into())],
            resume_from: None,
        }
    }

    fn card(id: &str, state: JobState) -> Card {
        Card {
            id: id.into(),
            name: String::new(),
            cwd: PathBuf::new(),
            pid: None,
            kind: super::super::jobs::Kind::Background,
            state,
            waiting_for: None,
            crashes: 0,
            started: 0,
            updated: 0,
            args: Vec::new(),
        }
    }

    #[test]
    fn the_free_places_of_a_host_come_from_its_own_ceiling() {
        let cards = [
            card("a", JobState::Working),
            card("b", JobState::Idle),
            card("c", JobState::Exited),
        ];
        assert_eq!(free_places(Some(3), &cards), 1);
        assert_eq!(free_places(Some(1), &cards), 0);
        assert_eq!(
            free_places(None, &cards),
            super::super::queue::DEFAULT_CAP - 2
        );
    }

    #[tokio::test]
    async fn the_preferred_host_of_the_project_takes_the_session() {
        let (_dir, file, code) = registry();
        file.update(|registry, _| registry.prefer_host("code", Some("big")))
            .unwrap();
        let hosts = FakeHosts {
            places: vec![Place::new("big", true, 1), Place::new("other", true, 8)],
            ..FakeHosts::default()
        };
        let dispatch = Dispatch::new(&file, &hosts);
        let routed = dispatch.route(&code, None, 2).await.unwrap();
        assert_eq!(routed.route.to_string(), "big (preferred host)");
        assert_eq!(routed.places.len(), 3);
        assert_eq!(routed.to_json()["places"][0]["host"], LOCAL);
        let chosen = dispatch.route(&code, Some(LOCAL), 2).await.unwrap();
        assert!(chosen.route.is_local());
    }

    #[tokio::test]
    async fn a_session_on_a_host_starts_in_its_copy_there_without_this_machines_environment() {
        let (_dir, file, code) = registry();
        file.update(|registry, _| {
            let id = registry.find("code").unwrap().id().clone();
            registry.add_copy(&id, "big", "/srv/Workspace/dev/code")
        })
        .unwrap();
        let hosts = FakeHosts::default();
        Dispatch::with_git(&file, &hosts, &FakeGit(None))
            .place("big", launch(&code))
            .await
            .unwrap();
        assert!(
            hosts.scripts.lock().unwrap().is_empty(),
            "the copy is there"
        );
        let calls = hosts.calls.lock().unwrap();
        let (host, method, params) = &calls[0];
        assert_eq!(
            (host.as_str(), method.as_str()),
            ("big", protocol::JOB_SPAWN)
        );
        assert_eq!(params["cwd"], "/srv/Workspace/dev/code");
        assert_eq!(params["exe"], "");
        assert_eq!(params["env"], json!([]));
    }

    #[tokio::test]
    async fn a_host_without_the_copy_clones_the_github_remote_at_the_same_relative_path() {
        let (_dir, file, code) = registry();
        let hosts = FakeHosts::default();
        Dispatch::with_git(&file, &hosts, &FakeGit(Some("dev/code")))
            .place("big", launch(&code))
            .await
            .unwrap();
        let scripts = hosts.scripts.lock().unwrap();
        let (host, script, input) = &scripts[0];
        assert_eq!((host.as_str(), *input), ("big", 0));
        assert!(script.contains("git clone -q 'git@github.com:dev/code.git'"));
        assert!(script.contains("Workspace}\"/'dev/code'"));
        let registry = file.load().unwrap();
        let project = registry.find("code").unwrap();
        assert_eq!(project.copy_on("big"), Some("/srv/Workspace/dev/code"));
        assert_eq!(
            hosts.calls.lock().unwrap()[0].2["cwd"],
            "/srv/Workspace/dev/code"
        );
    }

    #[tokio::test]
    async fn without_github_the_desk_sends_a_bundle_over_ssh() {
        let (_dir, file, code) = registry();
        let hosts = FakeHosts::default();
        Dispatch::with_git(&file, &hosts, &FakeGit(None))
            .place("big", launch(&code))
            .await
            .unwrap();
        let scripts = hosts.scripts.lock().unwrap();
        let (_, script, input) = &scripts[0];
        assert_eq!(*input, b"BUNDLE".len());
        assert!(script.contains("cat > \"$b\" && git clone -q \"$b\""));
    }

    fn with_copy(file: &RegistryFile) {
        file.update(|registry, _| {
            let id = registry.find("code").unwrap().id().clone();
            registry.add_copy(&id, "big", "/srv/Workspace/dev/code")
        })
        .unwrap();
    }

    #[tokio::test]
    async fn the_branch_of_a_remote_session_goes_to_github_else_comes_back_over_ssh() {
        let (_dir, file, code) = registry();
        with_copy(&file);
        let hosts = FakeHosts::default();
        Dispatch::with_git(&file, &hosts, &FakeGit(Some("dev/code")))
            .bring_back("big", &code, "tmrw/s1")
            .await
            .unwrap();
        let script = hosts.scripts.lock().unwrap()[0].1.clone();
        assert!(script.contains("cd '/srv/Workspace/dev/code' && git push -q origin"));
        assert!(script.contains("'refs/heads/tmrw/s1:refs/heads/tmrw/s1'"));

        Dispatch::with_git(&file, &hosts, &FakeGit(None))
            .bring_back("big", &code, "tmrw/s1")
            .await
            .unwrap();
        assert!(
            FETCHED
                .lock()
                .unwrap()
                .contains(&"big:/srv/Workspace/dev/code tmrw/s1".to_owned())
        );
        assert_eq!(
            hosts.scripts.lock().unwrap().len(),
            1,
            "no push without GitHub"
        );
    }

    #[tokio::test]
    async fn a_remote_session_comes_back_once_at_the_end_of_a_turn_with_commits() {
        let (_dir, file, code) = registry();
        with_copy(&file);
        let hosts = FakeHosts::default();
        let dispatch = Dispatch::with_git(&file, &hosts, &FakeGit(Some("dev/code")));
        dispatch.place("big", launch(&code)).await.unwrap();
        let away = AwayFile::of(file.data()).find("s1").unwrap();
        assert_eq!(
            (away.host.as_str(), away.copy.as_str()),
            ("big", "/srv/Workspace/dev/code")
        );
        assert_eq!(away.project, code.display().to_string());

        let checkout =
            |head: &str| json!({ "diff": "+two\n", "branch": "tmrw/s1", "head": head, "ahead": 1 });
        hosts.answer(protocol::JOB_LIST, json!([card("s1", JobState::Working)]));
        hosts.answer(protocol::SESSION_DIFF, checkout("h1"));
        dispatch.follow().await;
        assert!(hosts.scripts.lock().unwrap().is_empty(), "the turn runs");
        let away = AwayFile::of(file.data()).find("s1").unwrap();
        assert_eq!((away.diff.as_str(), away.ahead), ("+two\n", 1));

        hosts.answer(protocol::JOB_LIST, json!([card("s1", JobState::Idle)]));
        dispatch.follow().await;
        dispatch.follow().await;
        dispatch.give_back_now("s1").await.unwrap();
        let pushes = |hosts: &FakeHosts| hosts.scripts.lock().unwrap().len();
        assert_eq!(pushes(&hosts), 1, "one head comes back once");

        hosts.answer(protocol::JOB_LIST, json!([card("s1", JobState::Working)]));
        hosts.answer(protocol::SESSION_DIFF, checkout("h2"));
        dispatch.follow().await;
        dispatch.give_back_now("s1").await.unwrap();
        assert_eq!(
            pushes(&hosts),
            2,
            "a delivery asked for brings the new head"
        );
        assert_eq!(AwayFile::of(file.data()).find("s1").unwrap().returned, "h2");
    }

    #[tokio::test]
    async fn the_diff_of_a_remote_session_is_asked_of_its_host() {
        let (_dir, file, _) = registry();
        let hosts = FakeHosts::default();
        Dispatch::new(&file, &hosts)
            .diff("big", "s1")
            .await
            .unwrap();
        let calls = hosts.calls.lock().unwrap();
        assert_eq!(calls[0].1, protocol::SESSION_DIFF);
        assert_eq!(calls[0].2["id"], "s1");
    }

    #[tokio::test]
    async fn the_diff_of_a_checkout_starts_at_its_base_and_holds_uncommitted_work() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "one"]);
        std::fs::write(dir.path().join("a.txt"), "two\n").unwrap();
        let diff = diff_of(dir.path()).await.unwrap();
        assert!(diff.contains("+two"));
    }
}

/// A session this machine started on a host (`session.place`), as this machine follows it: the
/// Vue lists it with its host, the review reads its diff, and its branch comes back once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Away {
    pub(super) id: String,
    pub(super) host: String,
    /// The project on this machine.
    pub(super) project: String,
    /// Its copy on the host, where the session runs.
    pub(super) copy: String,
    /// The card the host gave at the last look; `None` before it.
    #[serde(default)]
    pub(super) card: Option<Card>,
    #[serde(default)]
    pub(super) branch: String,
    #[serde(default)]
    pub(super) head: String,
    /// Commits of the branch over its base.
    #[serde(default)]
    pub(super) ahead: u32,
    /// The diff as `session.diff` gave it at the last look.
    #[serde(default)]
    pub(super) diff: String,
    /// Why the last look got no diff.
    #[serde(default)]
    pub(super) diff_error: Option<String>,
    /// The head that came back last: the same head never comes back twice.
    #[serde(default)]
    pub(super) returned: String,
}

impl Away {
    fn new(id: &str, host: &str, project: &str, copy: &str) -> Self {
        Self {
            id: id.to_owned(),
            host: host.to_owned(),
            project: project.to_owned(),
            copy: copy.to_owned(),
            ..Self::default()
        }
    }

    fn keep(self, file: &AwayFile) -> Result<(), String> {
        file.update(|all| {
            all.retain(|away| away.id != self.id);
            all.push(self);
        })
    }

    /// Whether the turn is over: the session waits for a message, or ended.
    fn at_rest(&self) -> bool {
        self.card.as_ref().is_some_and(|card| {
            matches!(
                card.state,
                JobState::Idle | JobState::Waiting | JobState::Exited
            )
        })
    }

    /// Whether commits wait to come back.
    fn pending(&self) -> bool {
        self.ahead > 0 && !self.head.is_empty() && self.head != self.returned
    }

    /// Done with: ended, and nothing more to bring back.
    fn settled(&self) -> bool {
        self.card
            .as_ref()
            .is_some_and(|card| card.state == JobState::Exited)
            && !self.pending()
    }
}

/// The sessions this machine started on hosts: `remote-sessions.json` beside the registry.
pub(super) struct AwayFile(PathBuf);

impl AwayFile {
    pub(super) fn of(data: &Path) -> Self {
        Self(data.join("remote-sessions.json"))
    }

    pub(super) fn load(&self) -> Vec<Away> {
        std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub(super) fn find(&self, id: &str) -> Option<Away> {
        self.load().into_iter().find(|away| away.id == id)
    }

    fn update(&self, change: impl FnOnce(&mut Vec<Away>)) -> Result<(), String> {
        let mut all = self.load();
        change(&mut all);
        let text = serde_json::to_string(&all).map_err(|error| error.to_string())?;
        std::fs::write(&self.0, text).map_err(|error| error.to_string())
    }
}

impl Dispatch<'_> {
    /// One look at the sessions this machine started on hosts: their cards and diffs, and the
    /// branch of each whose turn is over with new commits comes back, as the delivery of a local
    /// session goes on at the end of its turn. A host that does not answer is left for the next
    /// look.
    pub(super) async fn follow(&self) {
        let file = AwayFile::of(self.registry.data());
        let all = file.load();
        let mut seen = Vec::new();
        for away in all.iter().filter(|away| !away.settled()) {
            let Ok(mut bridge) = self.hosts.bridge(&away.host).await else {
                continue;
            };
            let Ok(list) = bridge.call(protocol::JOB_LIST, Value::Null).await else {
                continue;
            };
            let cards: Vec<Card> = serde_json::from_value(list).unwrap_or_default();
            let mut away = away.clone();
            away.card = cards.into_iter().find(|card| card.id == away.id);
            let checkout = bridge
                .call(protocol::SESSION_DIFF, json!({ "id": away.id }))
                .await;
            match checkout {
                Ok(checkout) => {
                    let text = |name: &str| checkout[name].as_str().unwrap_or_default().to_owned();
                    away.branch = text("branch");
                    away.head = text("head");
                    away.ahead = u32::try_from(checkout["ahead"].as_u64().unwrap_or_default())
                        .unwrap_or(u32::MAX);
                    away.diff = text("diff");
                    away.diff_error = None;
                }
                Err(reason) => away.diff_error = Some(reason),
            }
            if away.at_rest() && away.pending() {
                self.give_back(&mut away).await;
            }
            seen.push(away);
        }
        let _ = file.update(|all| {
            for away in seen {
                if let Some(entry) = all.iter_mut().find(|entry| entry.id == away.id) {
                    *entry = away;
                }
            }
        });
    }

    /// `session.return` of the session `id` this machine started on a host: its branch comes
    /// back now, unless that head came back already.
    pub(super) async fn give_back_now(&self, id: &str) -> Result<(), String> {
        let file = AwayFile::of(self.registry.data());
        let mut away = file
            .find(id)
            .ok_or_else(|| format!("{id} is not a session of this machine on a host"))?;
        if !away.pending() {
            return Ok(());
        }
        self.give_back(&mut away).await;
        match away.returned == away.head {
            true => file.update(|all| {
                if let Some(entry) = all.iter_mut().find(|entry| entry.id == away.id) {
                    entry.returned = away.returned.clone();
                }
            }),
            false => Err(format!("the branch {} did not come back", away.branch)),
        }
    }

    async fn give_back(&self, away: &mut Away) {
        let project = PathBuf::from(&away.project);
        match self.bring_back(&away.host, &project, &away.branch).await {
            Ok(()) => away.returned = away.head.clone(),
            Err(reason) => {
                tracing::warn!(session = %away.id, "the branch did not come back: {reason}")
            }
        }
    }
}

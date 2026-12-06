//! Where a new session starts (decision « Projets, groupes et hôtes », Routage): the places of this
//! machine and of the hosts of `remotes.json`, the router of the registry, and the start on a host
//! in the copy of the project there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;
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
        Self {
            ssh: Ssh::from_config(dirs),
            remotes: dirs.config().join("remotes.json"),
        }
    }

    /// The free places of `host`: the default ceiling less the sessions that run there.
    async fn look(&self, host: &str) -> Option<usize> {
        let mut client = self.ssh.client(host).ok()?;
        let list = client.call(protocol::JOB_LIST, Value::Null).await.ok()?;
        let cards: Vec<Card> = serde_json::from_value(list).ok()?;
        let running = cards
            .iter()
            .filter(|card| card.state != JobState::Exited)
            .count();
        Some(super::queue::DEFAULT_CAP.saturating_sub(running))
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
        let mut bridge = self.hosts.bridge(host).await?;
        bridge.call(protocol::JOB_SPAWN, json!(launch)).await
    }
}

impl Dispatch<'_> {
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
    }

    struct FakeGit(Option<&'static str>);

    impl LocalGit for FakeGit {
        fn github(&self, _: &Path) -> Option<String> {
            self.0.map(str::to_owned)
        }

        fn bundle<'a>(&'a self, _: &'a Path) -> BoxFuture<'a, Result<Vec<u8>, String>> {
            Box::pin(async { Ok(b"BUNDLE".to_vec()) })
        }
    }

    struct Recorder(String, Arc<Mutex<Vec<(String, String, Value)>>>);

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
            Box::pin(async { Ok(json!({ "id": "card" })) })
        }
    }

    impl Hosts for FakeHosts {
        fn places(&self) -> BoxFuture<'_, Vec<Place>> {
            let places = self.places.clone();
            Box::pin(async move { places })
        }

        fn bridge<'a>(&'a self, host: &'a str) -> BoxFuture<'a, Result<Box<dyn Bridge>, String>> {
            let recorder = Recorder(host.to_owned(), Arc::clone(&self.calls));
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
}

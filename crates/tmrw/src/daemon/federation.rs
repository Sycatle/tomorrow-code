//! The hosts of `remotes.json` as the daemon keeps them: online or not, their load and their free
//! places, refreshed on a beat. A PR node the local machine has no room for goes to a host with
//! the code package of the teleportation and its session runs there; its branch comes back
//! through the tunnel and the local engine merges it (ADR 0002, D8). A host that falls pauses its
//! nodes: they read as sessions without a heartbeat and resume when it answers again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tmrw_core::{Admission, Load};
use tmrw_store::NodeId;

use super::client::{CallError, Client};
use super::jobs::{Card, JobState, Launch};
use super::protocol;
use super::teleport;
use crate::remote::{Ssh, hosts};

/// How long one host gets to answer a look.
const PROBE: Duration = Duration::from_secs(8);
/// The pause between two looks at the hosts.
const EVERY: Duration = Duration::from_secs(10);

/// What the last look at a host found.
#[derive(Debug, Default)]
struct Host {
    online: bool,
    load: Load,
    cards: Vec<Card>,
    /// Nodes placed since the last look, which its cards do not show yet.
    reserved: usize,
}

impl Host {
    /// Whether one more session fits there, by the same rule as the local machine's.
    fn has_room(&self) -> bool {
        let running = self
            .cards
            .iter()
            .filter(|card| card.state != JobState::Exited)
            .count();
        self.online
            && Admission::new(self.load.cores, None)
                .admit(running + self.reserved, &self.load)
                .is_ok()
    }
}

/// A node whose session runs on a host.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Placed {
    host: String,
    session: String,
    /// The working directory on the host.
    cwd: String,
    /// The branch is back in the local worktree.
    returned: bool,
}

pub(super) struct Federation {
    ssh: Ssh,
    remotes: PathBuf,
    /// Where the placements are kept, so that a restart of the daemon does not lose them.
    file: PathBuf,
    hosts: BTreeMap<String, Host>,
    placed: BTreeMap<i64, Placed>,
    looked: Option<Instant>,
    /// The logins this machine delegated: each look at a host pushes their fresh tokens.
    issuer: super::accounts::Registered,
    /// This machine as its delegations name it.
    holder: String,
}

impl Federation {
    pub(super) fn new(ssh: Ssh, remotes: PathBuf, file: PathBuf, accounts: PathBuf) -> Self {
        let placed = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self {
            ssh,
            remotes,
            file,
            hosts: BTreeMap::new(),
            placed,
            looked: None,
            issuer: super::accounts::Registered(accounts),
            holder: super::system::hostname(),
        }
    }

    fn save(&self) {
        if let Ok(text) = serde_json::to_string(&self.placed) {
            let _ = std::fs::write(&self.file, text);
        }
    }

    /// How many nodes run on a host: the local ceiling does not count them.
    pub(super) fn placed(&self) -> usize {
        self.placed.len()
    }

    pub(super) fn forget(&mut self, node: NodeId) {
        if self.placed.remove(&node.0).is_some() {
            self.save();
        }
    }

    /// Looks at every host, at most once per `EVERY`: online or not, load, sessions.
    pub(super) async fn refresh(&mut self) {
        if self.looked.is_some_and(|at| at.elapsed() < EVERY) {
            return;
        }
        self.looked = Some(Instant::now());
        let names = hosts(&self.remotes);
        self.hosts.retain(|name, _| names.contains(name));
        for name in names {
            let seen = tokio::time::timeout(PROBE, self.look(&name)).await;
            self.hosts
                .insert(name, seen.ok().flatten().unwrap_or_default());
        }
        self.follow_away().await;
    }

    /// The sessions this machine started on hosts (`session.place`): their cards and diffs, and
    /// their branch once a turn ends with new commits.
    async fn follow_away(&self) {
        let Some(data) = self.file.parent() else {
            return;
        };
        let registry = crate::projects::RegistryFile::of_machine(data);
        let hosts = super::routing::SshHosts::new(self.ssh.clone(), self.remotes.clone());
        let dispatch = super::routing::Dispatch::new(&registry, &hosts);
        let _ = tokio::time::timeout(PROBE * 6, dispatch.follow()).await;
    }

    async fn look(&self, host: &str) -> Option<Host> {
        let mut client = self.ssh.client(host).ok()?;
        client.status().await.ok()?;
        let push = super::accounts::TokenPush::new(&self.issuer, &self.holder);
        if let Err(reason) = push.run(&mut client).await {
            tracing::debug!(%host, "no token pushed: {reason}");
        }
        let list = client.call(protocol::JOB_LIST, Value::Null).await.ok()?;
        let cards = serde_json::from_value(list).ok()?;
        let script =
            "cat /proc/loadavg; nproc; grep MemAvailable /proc/meminfo; df -Pm . | tail -1";
        let text = self.ssh.output(host, &[script]).await?;
        let mut lines = text.lines();
        let load = lines
            .next()
            .and_then(|line| line.split_whitespace().next())
            .and_then(|word| word.parse().ok());
        let cores = lines.next().and_then(|line| line.trim().parse().ok())?;
        let available_mb = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|kb| kb.parse::<u64>().ok())
            .map(|kb| kb / 1024);
        let free_disk_mb = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(3))
            .and_then(|mb| mb.parse().ok());
        Some(Host {
            online: true,
            load: Load {
                cores,
                load,
                available_mb,
                free_disk_mb,
                windows: Vec::new(),
            },
            cards,
            reserved: 0,
        })
    }

    /// Runs `launch` on a host with room, with the code of `worktree`; the host and the session
    /// are kept for the node. `false` when no host takes it.
    pub(super) async fn place(
        &mut self,
        node: NodeId,
        worktree: &Path,
        mut launch: Launch,
    ) -> bool {
        let Some(name) = self
            .hosts
            .iter()
            .find(|(_, host)| host.has_room())
            .map(|(name, _)| name.clone())
        else {
            return false;
        };
        let Ok(code) = teleport::export_code(worktree, &Value::Null).await else {
            return false;
        };
        let session = launch.id.clone();
        let started = async {
            let mut client: Client = self.ssh.client(&name)?;
            let landed = client
                .call(
                    protocol::TELEPORT_CODE_IMPORT,
                    json!({"code": code, "name": session}),
                )
                .await?;
            let cwd = landed["cwd"].as_str().unwrap_or_default().to_owned();
            // The host knows its own binary and environment.
            launch.cwd = PathBuf::from(&cwd);
            launch.exe = PathBuf::new();
            launch.env = Vec::new();
            client.call(protocol::JOB_SPAWN, json!(launch)).await?;
            Ok::<String, CallError>(cwd)
        };
        let Ok(Ok(cwd)) = tokio::time::timeout(PROBE * 6, started).await else {
            return false;
        };
        if let Some(host) = self.hosts.get_mut(&name) {
            host.reserved += 1;
        }
        self.placed.insert(
            node.0,
            Placed {
                host: name,
                session,
                cwd,
                returned: false,
            },
        );
        self.save();
        true
    }

    /// The branch of every placed node whose session ended on its host comes back into its local
    /// worktree. `worktrees` maps the nodes to them.
    pub(super) async fn bring_back(&mut self, worktrees: &BTreeMap<i64, PathBuf>) {
        let ended: Vec<(i64, Placed)> = self
            .placed
            .iter()
            .filter(|(_, placed)| !placed.returned)
            .filter(|(_, placed)| {
                self.card_of(placed)
                    .is_some_and(|c| c.state == JobState::Exited)
            })
            .map(|(node, placed)| (*node, placed.clone()))
            .collect();
        for (node, placed) in ended {
            let Some(worktree) = worktrees.get(&node) else {
                continue;
            };
            let have: Vec<String> = teleport::head(worktree).await.into_iter().collect();
            let back = async {
                let mut client = self.ssh.client(&placed.host)?;
                let code = client
                    .call(
                        protocol::TELEPORT_CODE_EXPORT,
                        json!({"cwd": placed.cwd, "have": have}),
                    )
                    .await?;
                teleport::land(worktree, &code)
                    .await
                    .map_err(CallError::Refused)
            };
            if matches!(tokio::time::timeout(PROBE * 6, back).await, Ok(Ok(()))) {
                if let Some(entry) = self.placed.get_mut(&node) {
                    entry.returned = true;
                }
                self.save();
            }
        }
    }

    fn card_of(&self, placed: &Placed) -> Option<&Card> {
        self.hosts
            .get(&placed.host)?
            .cards
            .iter()
            .find(|card| card.id == placed.session)
    }

    /// The cards of the placed nodes, as the local jobs give theirs. A session that ended whose
    /// branch is not back yet still works; one on a host that does not answer, or that the host
    /// lost, has no heartbeat, so its node pauses and resumes with the host.
    pub(super) fn cards(&self) -> Vec<Card> {
        self.placed
            .values()
            .map(|placed| match self.card_of(placed) {
                Some(card) if card.state == JobState::Exited && !placed.returned => Card {
                    state: JobState::Working,
                    ..card.clone()
                },
                Some(card) => card.clone(),
                None => Card {
                    id: placed.session.clone(),
                    name: String::new(),
                    cwd: PathBuf::from(&placed.cwd),
                    pid: None,
                    kind: super::jobs::Kind::Background,
                    state: JobState::Unresponsive,
                    waiting_for: Some(format!("host {} does not answer", placed.host)),
                    crashes: 0,
                    started: 0,
                    updated: 0,
                    args: Vec::new(),
                },
            })
            .collect()
    }
}

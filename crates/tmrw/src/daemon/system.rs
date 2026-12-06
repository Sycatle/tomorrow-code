//! What the System page of the web shows of the machine that serves it (`GET /api/system`): the
//! host and its resources, the warm pools of worktrees of its projects, the sandbox of the user's
//! settings, and the security journal of the last week.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use tmrw_tools::security::Grantor;
use tmrw_tools::{Refusal, SecurityEvent};
use tmrw_web_types::{
    AuditEvent, AuditKind, HostReport, MaintenanceRow, Rich, SandboxMode, SandboxNamespaces,
    SandboxReport, SystemReport,
};

/// How far back the security journal goes, and how many decisions it shows.
const AUDIT_DAYS: i64 = 7;
const AUDIT_ROWS: usize = 200;

/// The page, for the sessions of `projects`, the journal of `data` and the hosts of `remotes`.
/// The devices are the server's to add.
pub(super) async fn report(
    data: &Path,
    projects: &[PathBuf],
    remotes: Vec<String>,
    titles: &(dyn Fn(&str) -> String + Sync),
) -> SystemReport {
    let (bytes, places) = pools(projects).await;
    SystemReport {
        sandbox: Some(sandbox()),
        hosts: std::iter::once(staged(
            host(data, bytes, places),
            std::env::var_os("TMRW_DEMO_HOST")
                .map(PathBuf::from)
                .as_deref(),
        ))
        .chain(remotes.into_iter().map(remote))
        .collect(),
        devices: Vec::new(),
        maintenance: maintenance(data),
        audit: audit(data, titles),
        service_offer: tmrw_config::Dirs::from_env()
            .is_ok_and(|dirs| super::ServiceOffer::new(&dirs).pending()),
    }
}

/// A host of `remotes.json`, as its name only: the page does not probe it.
fn remote(name: String) -> HostReport {
    HostReport {
        host: name,
        cpu_pct: None,
        ram_pct: None,
        ram_label: None,
        disk_pct: None,
        disk_label: None,
        version: String::new(),
        update_to: None,
        uptime_secs: None,
        slots: 0,
        journal_label: None,
        note: Some("remote host (tmrw remote)".to_owned()),
        last_seen: None,
        clean_note: None,
    }
}

fn host(data: &Path, pool_bytes: u64, places: usize) -> HostReport {
    let probe = tmrw_config::Probe::new(data);
    let machine = probe.light();
    let cpus = machine.cpus().max(1);
    let cpu_pct = probe
        .load_average()
        .map(|load| ((load / cpus as f64) * 100.0).round().clamp(0.0, 100.0) as u32);
    let memory = machine.memory();
    let ram_pct = memory
        .filter(|memory| memory.total_mb() > 0)
        .map(|memory| percent(memory.total_mb() - memory.available_mb(), memory.total_mb()));
    let ram_label = memory.map(|memory| {
        format!(
            "{} / {}",
            gigabytes(memory.total_mb() - memory.available_mb()),
            gigabytes(memory.total_mb())
        )
    });
    let disk = probe.disk();
    let disk_pct = disk
        .as_ref()
        .filter(|disk| disk.total_mb() > 0)
        .map(|disk| percent(disk.total_mb() - disk.free_mb(), disk.total_mb()));
    let disk_label = disk.as_ref().map(|disk| {
        format!(
            "{} / {}",
            gigabytes(disk.total_mb() - disk.free_mb()),
            gigabytes(disk.total_mb())
        )
    });
    let journal: u64 = ["journal.db", "journal.db-wal"]
        .iter()
        .filter_map(|name| std::fs::metadata(data.join(name)).ok())
        .map(|meta| meta.len())
        .sum();
    let clean_note = (places > 0).then(|| {
        format!(
            "The warm worktrees of the projects take {} ({places} places).",
            gigabytes(pool_bytes / (1 << 20))
        )
    });
    HostReport {
        host: hostname(),
        cpu_pct,
        ram_pct,
        ram_label,
        disk_pct,
        disk_label,
        version: env!("TMRW_VERSION").to_owned(),
        update_to: super::updater::Status::read(data).available,
        uptime_secs: std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|text| text.split_whitespace().next()?.parse::<f64>().ok())
            .map(|secs| secs as u64),
        slots: cpus as u32,
        journal_label: (journal > 0).then(|| gigabytes(journal / (1 << 20))),
        note: None,
        last_seen: None,
        clean_note,
    }
}

/// The host as `TMRW_DEMO_HOST` stages it: the fields of that JSON file over the measured ones,
/// so the recordings of `media/` show no real machine. Without the variable, or with a file that
/// does not read, the host as measured.
fn staged(measured: HostReport, file: Option<&Path>) -> HostReport {
    let Some(text) = file.and_then(|file| std::fs::read_to_string(file).ok()) else {
        return measured;
    };
    let (Ok(serde_json::Value::Object(mut report)), Ok(serde_json::Value::Object(fake))) = (
        serde_json::to_value(&measured),
        serde_json::from_str::<serde_json::Value>(&text),
    ) else {
        return measured;
    };
    report.extend(fake);
    serde_json::from_value(serde_json::Value::Object(report)).unwrap_or(measured)
}

pub(crate) fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

fn percent(part: u64, whole: u64) -> u32 {
    ((part as f64 / whole as f64) * 100.0).round() as u32
}

/// `mb` in the words of the page: `19.5 GB`, `640 MB`.
fn gigabytes(mb: u64) -> String {
    match mb {
        0..1024 => format!("{mb} MB"),
        _ => format!("{:.1} GB", mb as f64 / 1024.0),
    }
}

/// The repositories of `projects`, each with the service of its warm pool, sized as `doctor`
/// sizes it.
fn services(projects: &[PathBuf]) -> Vec<(PathBuf, tmrw_worktree::Worktrees)> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let roots: BTreeSet<PathBuf> = projects
        .iter()
        .map(|cwd| tmrw_config::project_root(cwd, home.as_deref()))
        .collect();
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    roots
        .into_iter()
        .map(|root| {
            let settings = tmrw_worktree::WorktreeSettings::load(&root, home.as_deref());
            let unsized_pool = settings.pool.is_none();
            let service = tmrw_worktree::Worktrees::new(tmrw_hooks::Hooks::default(), settings);
            if unsized_pool {
                service.auto_pool(cores);
            }
            (root, service)
        })
        .collect()
}

/// What the warm pools of the repositories of `projects` weigh, and their places.
async fn pools(projects: &[PathBuf]) -> (u64, usize) {
    let (mut bytes, mut places) = (0, 0);
    for (root, service) in services(projects) {
        let slots = service.slots(&root).await;
        places += slots.len();
        bytes += slots.iter().map(|slot| slot.bytes).sum::<u64>();
    }
    (bytes, places)
}

/// `CleanWorktrees` of the page: the pools over their weight limit lose the ignored files of
/// their free places. How many places were purged.
pub(super) async fn clean(projects: &[PathBuf]) -> usize {
    let mut purged = 0;
    for (root, service) in services(projects) {
        purged += service.clean(&root).await;
    }
    purged
}

/// The sandbox of the user's settings: `sandbox` of `tmrw.jsonc`, else of Claude Code's.
fn sandbox() -> SandboxReport {
    let block = user_sandbox();
    let flag = |key: &str, default: bool| {
        block
            .as_ref()
            .and_then(|block| block.get(key)?.as_bool())
            .unwrap_or(default)
    };
    let enabled = flag("enabled", false);
    let mode = match (enabled, flag("autoAllowBashIfSandboxed", true)) {
        (false, _) => SandboxMode::Off,
        (true, true) => SandboxMode::AutoAllow,
        (true, false) => SandboxMode::Regular,
    };
    let excluded = block
        .as_ref()
        .and_then(|block| block.get("excludedCommands")?.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|pattern| pattern.as_str().map(str::to_owned))
        .collect();
    let bwrap = tmrw_sandbox::bwrap_path();
    SandboxReport {
        mode,
        strict: !flag("allowUnsandboxedCommands", true),
        excluded,
        bwrap: bwrap.as_ref().map(|path| path.display().to_string()),
        unix_sockets: block
            .as_ref()
            .and_then(|block| block.pointer("/network/allowAllUnixSockets")?.as_bool())
            .unwrap_or(false),
        namespaces: match (enabled, bwrap.is_some()) {
            (false, _) => SandboxNamespaces::NotChecked,
            (true, true) => SandboxNamespaces::Working,
            (true, false) => SandboxNamespaces::NotWorking,
        },
        reason: (enabled && bwrap.is_none())
            .then(|| "bubblewrap (bwrap) is missing: install the bubblewrap package".to_owned()),
    }
}

fn user_sandbox() -> Option<serde_json::Value> {
    let dirs = tmrw_config::Dirs::from_env().ok();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".claude")));
    let files = dirs
        .map(|dirs| dirs.config().join("tmrw.jsonc"))
        .into_iter()
        .chain(claude.map(|dir| dir.join("settings.json")));
    files
        .filter_map(|file| std::fs::read_to_string(file).ok())
        .filter_map(|text| {
            serde_json::from_str::<serde_json::Value>(&tmrw_config::jsonc_to_json(&text)).ok()
        })
        .find_map(|settings| settings.get("sandbox").cloned())
}

/// What the page's sandbox commands change, in the user's `tmrw.jsonc`, as `/sandbox` does for
/// the mode: the host's sandbox is the user's.
pub(super) enum SandboxChange {
    Mode(SandboxMode),
    Strict(bool),
    Exclude(String),
}

/// Writes `change` in the user's `tmrw.jsonc`, keeping its comments.
pub(super) fn change_sandbox(change: SandboxChange) -> Result<(), String> {
    let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
    change_sandbox_in(&dirs.config().join("tmrw.jsonc"), change)
}

fn change_sandbox_in(file: &Path, change: SandboxChange) -> Result<(), String> {
    use serde_json::json;
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("{}: {error}", file.display())),
    };
    let settings: serde_json::Value = match text.trim() {
        "" => json!({}),
        _ => serde_json::from_str(&tmrw_config::jsonc_to_json(&text))
            .map_err(|error| format!("{}: {error}", file.display()))?,
    };
    let mut document = tmrw_config::Document::new(text);
    let mut set = |key: &str, value: serde_json::Value| {
        document
            .set(&["sandbox", key], &value)
            .map_err(|error| format!("{}: {error}", file.display()))
    };
    match change {
        SandboxChange::Mode(mode) => {
            let (enabled, auto) = match mode {
                SandboxMode::AutoAllow => (true, true),
                SandboxMode::Regular => (true, false),
                SandboxMode::Off => (false, false),
            };
            set("enabled", json!(enabled))?;
            set("autoAllowBashIfSandboxed", json!(auto))?;
        }
        SandboxChange::Strict(strict) => set("allowUnsandboxedCommands", json!(!strict))?,
        SandboxChange::Exclude(pattern) => {
            let pattern = pattern.trim().to_owned();
            if pattern.is_empty() {
                return Err("the pattern is empty".to_owned());
            }
            let mut excluded: Vec<serde_json::Value> = settings
                .pointer("/sandbox/excludedCommands")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            if !excluded
                .iter()
                .any(|known| known.as_str() == Some(pattern.as_str()))
            {
                excluded.push(json!(pattern));
            }
            set("excludedCommands", json!(excluded))?;
        }
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    std::fs::write(file, document.text()).map_err(|error| format!("{}: {error}", file.display()))
}

/// How many copies of the journal the backups keep, the oldest going first.
const BACKUPS_KEPT: usize = 5;

/// What the daemon keeps up by itself, as the page lists it.
fn maintenance(data: &Path) -> Vec<MaintenanceRow> {
    let last = backups(data).pop().map_or_else(
        || "none yet".to_owned(),
        |file| {
            let size = std::fs::metadata(&file).map_or(0, |meta| meta.len());
            format!(
                "latest: {} ({})",
                file.file_stem().unwrap_or_default().to_string_lossy(),
                gigabytes(size / (1 << 20))
            )
        },
    );
    vec![
        MaintenanceRow {
            id: "backup".to_owned(),
            title: "Journal backup".to_owned(),
            detail: format!(
                "Consistent copy in {}, the {BACKUPS_KEPT} latest kept · {last}",
                data.join("backups").display()
            ),
        },
        MaintenanceRow {
            id: "update".to_owned(),
            title: "Update".to_owned(),
            detail: super::updater::Status::read(data).detail(),
        },
        MaintenanceRow {
            id: "retention".to_owned(),
            title: "Retention".to_owned(),
            detail: format!(
                "Journal in {} · `tmrw db prune` erases the old sessions",
                data.join("journal.db").display()
            ),
        },
    ]
}

/// The copies of the journal in `data/backups`, the oldest first.
fn backups(data: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(data.join("backups"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("journal-"))
        })
        .collect();
    found.sort();
    found
}

/// `RunMaintenance`: `backup` copies the journal and drops the oldest copies; `update` asks the
/// daemon to check the channel now, and to take the release once the sessions rest.
pub(super) fn run_maintenance(data: &Path, id: &str) -> Result<(), String> {
    if id == "update" {
        return super::updater::Request::make(data);
    }
    if id != "backup" {
        return Err(format!("{id} is not a maintenance task of this daemon"));
    }
    let dir = data.join("backups");
    std::fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let stamp = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y%m%d-%H%M%S")
        .to_string();
    let target = dir.join(format!("journal-{stamp}.db"));
    tmrw_store::Journal::open(data.join("journal.db"))
        .and_then(|journal| journal.backup(&target))
        .map_err(|error| error.to_string())?;
    let all = backups(data);
    for old in &all[..all.len().saturating_sub(BACKUPS_KEPT)] {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

/// The security decisions of the last week, the latest first.
fn audit(data: &Path, titles: &(dyn Fn(&str) -> String + Sync)) -> Vec<AuditEvent> {
    let since = jiff::Timestamp::now().as_millisecond() - AUDIT_DAYS * 86_400_000;
    let query = tmrw_store::AuditQuery::default().between(Some(since), None);
    let Ok(found) = tmrw_store::Journal::open(data.join("journal.db"))
        .and_then(|journal| journal.audit(&query))
    else {
        return Vec::new();
    };
    found
        .iter()
        .rev()
        .take(AUDIT_ROWS)
        .map(|entry| {
            let (kind, label) = kind(&entry.event);
            let (tool, _) = entry.event.call();
            AuditEvent {
                at: entry.at_ms / 1000,
                kind,
                label: label.to_owned(),
                text: Rich::from(format!("`{tool}` {}", entry.event.summary())),
                session: titles(&entry.session_id),
            }
        })
        .collect()
}

fn kind(event: &SecurityEvent) -> (AuditKind, &'static str) {
    match event {
        SecurityEvent::Judge(_) => (AuditKind::Judge, "Judge"),
        SecurityEvent::Deferred(_) => (AuditKind::Human, "Deferred by a hook"),
        SecurityEvent::Refused(refused) => match refused.refusal() {
            Refusal::Judge { .. } => (AuditKind::Judge, "Refused by the judge"),
            Refusal::Sandbox => (AuditKind::Sandbox, "Sandbox"),
            Refusal::Person => (AuditKind::Human, "Refused by a person"),
            _ => (AuditKind::Deny, "Refused by a rule"),
        },
        SecurityEvent::Granted(granted) => match granted.by() {
            Grantor::Person => (AuditKind::Human, "Allowed by a person"),
            _ => (AuditKind::Rule, "Allowed"),
        },
        SecurityEvent::Unsandboxed(_) => (AuditKind::Sandbox, "Outside the sandbox"),
        SecurityEvent::Masked(_) => (AuditKind::Secret, "Secret masked"),
        SecurityEvent::Untrusted(_) => (AuditKind::Untrusted, "Untrusted content"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_staged_host_replaces_only_the_fields_its_file_gives() {
        let measured = remote("real".to_owned());
        assert_eq!(staged(measured.clone(), None), measured);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("host.json");
        std::fs::write(&file, r#"{"cpu_pct": 12, "uptime_secs": 3600}"#).unwrap();
        let host = staged(measured.clone(), Some(&file));
        assert_eq!((host.cpu_pct, host.uptime_secs), (Some(12), Some(3600)));
        assert_eq!(host.host, "real");
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(staged(measured.clone(), Some(&file)), measured);
    }

    #[test]
    fn the_sandbox_commands_write_the_user_file_and_keep_its_comments() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tmrw.jsonc");
        std::fs::write(&file, "{\n  // mine\n  \"lang\": \"fr\"\n}\n").unwrap();
        change_sandbox_in(&file, SandboxChange::Mode(SandboxMode::Regular)).unwrap();
        change_sandbox_in(&file, SandboxChange::Strict(true)).unwrap();
        change_sandbox_in(&file, SandboxChange::Exclude("docker:*".into())).unwrap();
        change_sandbox_in(&file, SandboxChange::Exclude("docker:*".into())).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("// mine"));
        let settings: serde_json::Value =
            serde_json::from_str(&tmrw_config::jsonc_to_json(&text)).unwrap();
        assert_eq!(
            settings["sandbox"],
            serde_json::json!({
                "enabled": true,
                "autoAllowBashIfSandboxed": false,
                "allowUnsandboxedCommands": false,
                "excludedCommands": ["docker:*"],
            })
        );
        assert!(change_sandbox_in(&file, SandboxChange::Exclude(" ".into())).is_err());
    }

    #[test]
    fn a_backup_copies_the_journal_and_keeps_the_latest_copies() {
        let data = tempfile::tempdir().unwrap();
        tmrw_store::Journal::open(data.path().join("journal.db")).unwrap();
        let old = data.path().join("backups");
        std::fs::create_dir_all(&old).unwrap();
        for at in 0..BACKUPS_KEPT {
            std::fs::write(old.join(format!("journal-2020010{at}-000000.db")), "x").unwrap();
        }
        run_maintenance(data.path(), "backup").unwrap();
        let kept = backups(data.path());
        assert_eq!(kept.len(), BACKUPS_KEPT);
        assert!(
            !kept
                .iter()
                .any(|file| file.ends_with("journal-20200100-000000.db"))
        );
        assert!(tmrw_store::Journal::open(kept.last().unwrap()).is_ok());
        assert!(
            maintenance(data.path())[0]
                .detail
                .contains("latest: journal-")
        );
        assert!(run_maintenance(data.path(), "diag").is_err());
    }

    #[test]
    fn sizes_read_as_the_page_writes_them() {
        assert_eq!(gigabytes(640), "640 MB");
        assert_eq!(gigabytes(19_968), "19.5 GB");
        assert_eq!(percent(1, 4), 25);
    }

    #[tokio::test]
    async fn the_page_has_this_host_and_an_empty_journal_reads_as_no_decision() {
        let data = tempfile::tempdir().unwrap();
        let report = report(data.path(), &[], vec!["box".to_owned()], &|id| {
            id.to_owned()
        })
        .await;
        assert_eq!(report.hosts.len(), 2);
        assert_eq!(report.hosts[1].host, "box");
        assert_eq!(report.hosts[0].version, env!("TMRW_VERSION"));
        assert!(report.hosts[0].clean_note.is_none());
        assert!(report.audit.is_empty());
        assert!(report.sandbox.is_some());
    }
}

//! `.claude/scheduled_tasks.json` and its `.lock`, in Claude Code 2.1.330's format: the durable
//! jobs of a project, and which session runs them.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::job::Job;

/// What a file past this is read as: not a list of tasks.
const MAX_BYTES: u64 = 1 << 20;

/// Claude Code's message when the file cannot be read for a change.
pub const UNREADABLE: &str = "The scheduled tasks file (.claude/scheduled_tasks.json) could not be read as a list of tasks, so it was not changed. Check or repair that file, then try again.";

/// The file could not be read as a list of tasks; it is left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreadable;

/// The durable jobs, and the entries tmrw could not read, kept to be written back.
#[derive(Debug, Default)]
pub(crate) struct Tasks {
    pub(crate) jobs: Vec<Job>,
    pub(crate) kept: Vec<Value>,
}

/// The tasks file of a project.
#[derive(Debug, Clone)]
pub(crate) struct TaskFile {
    path: PathBuf,
}

impl TaskFile {
    pub(crate) fn new(project: &Path) -> Self {
        Self {
            path: project.join(".claude").join("scheduled_tasks.json"),
        }
    }

    /// Whether the file is there: without it, there is no durable job to run.
    pub(crate) fn exists(&self) -> bool {
        self.path.exists()
    }

    /// The tasks; a missing or empty file has none.
    pub(crate) fn read(&self) -> Result<Tasks, Unreadable> {
        let text = match fs::metadata(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Tasks::default()),
            Err(_) => return Err(Unreadable),
            Ok(meta) if !meta.is_file() || meta.len() > MAX_BYTES => return Err(Unreadable),
            Ok(_) => fs::read_to_string(&self.path).map_err(|_| Unreadable)?,
        };
        if text.trim().is_empty() {
            return Ok(Tasks::default());
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| Unreadable)?;
        let entries = value
            .get("tasks")
            .and_then(Value::as_array)
            .ok_or(Unreadable)?;
        let mut tasks = Tasks::default();
        for entry in entries {
            match Job::from_entry(entry) {
                Some(job) => tasks.jobs.push(job),
                None => tasks.kept.push(entry.clone()),
            }
        }
        Ok(tasks)
    }

    /// Writes `jobs` and the entries kept, pretty, through a file beside it renamed in place.
    pub(crate) fn write(&self, tasks: &Tasks) -> io::Result<()> {
        let dir = self.path.parent().expect("the file sits in .claude");
        fs::create_dir_all(dir)?;
        let entries: Vec<Value> = tasks
            .jobs
            .iter()
            .map(Job::to_entry)
            .chain(tasks.kept.iter().cloned())
            .collect();
        let mut text =
            serde_json::to_string_pretty(&json!({ "tasks": entries })).map_err(io::Error::other)?;
        text.push('\n');
        let staging = dir.join(format!(".scheduled_tasks.json.{}", std::process::id()));
        let mut file = fs::File::create(&staging)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&staging, &self.path)
    }
}

/// `.claude/scheduled_tasks.lock`: the one session of a project that runs its durable jobs.
#[derive(Debug, Clone)]
pub(crate) struct SchedulerLock {
    path: PathBuf,
}

impl SchedulerLock {
    pub(crate) fn new(project: &Path) -> Self {
        Self {
            path: project.join(".claude").join("scheduled_tasks.lock"),
        }
    }

    /// Takes the lock for `session`, or keeps it; `false` while a live process of another
    /// session holds it. A lock left by a process that died is taken over.
    pub(crate) fn acquire(&self, session: &str) -> bool {
        let mine = json!({
            "sessionId": session,
            "pid": std::process::id(),
            "acquiredAt": now_ms(),
        });
        if self.create(&mine) {
            return true;
        }
        let held = fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let holder = held
            .as_ref()
            .and_then(|lock| lock.get("sessionId"))
            .and_then(Value::as_str);
        if holder == Some(session) {
            return true;
        }
        let pid = held
            .as_ref()
            .and_then(|lock| lock.get("pid"))
            .and_then(Value::as_u64)
            .and_then(|pid| u32::try_from(pid).ok());
        if pid.is_some_and(alive) {
            return false;
        }
        let _ = fs::remove_file(&self.path);
        self.create(&mine)
    }

    fn create(&self, lock: &Value) -> bool {
        if let Some(dir) = self.path.parent()
            && fs::create_dir_all(dir).is_err()
        {
            return false;
        }
        let Ok(mut file) = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)
        else {
            return false;
        };
        file.write_all(lock.to_string().as_bytes()).is_ok()
    }

    /// Lets the lock go, when `session` holds it.
    pub(crate) fn release(&self, session: &str) {
        let held = fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let mine = held
            .as_ref()
            .and_then(|lock| lock.get("sessionId"))
            .and_then(Value::as_str)
            == Some(session);
        if mine {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Whether the process `pid` runs.
pub(crate) fn alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

pub(crate) fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

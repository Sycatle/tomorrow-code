//! The persistent terminals of the web client: the daemon owns the process in a PTY, keeps a
//! bounded history that it replays to whoever attaches, and ends the terminals with itself.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bytes::Bytes;
use tmrw_web::{Attachment, Rejected, Terminal, TerminalInfo, Terminals};
use tokio::sync::broadcast;

use super::pty::Pty;

/// What a terminal remembers for the next person who attaches.
const HISTORY_BYTES: usize = 256 * 1024;
const START_SIZE: (u16, u16) = (80, 24);

/// The output kept and the feed of the live one, changed together so that an attachment sees
/// neither a gap nor a repeat.
struct Output {
    history: Vec<u8>,
    live: broadcast::Sender<Bytes>,
}

impl Output {
    fn push(&mut self, data: &[u8]) {
        self.history.extend_from_slice(data);
        if let Some(excess) = self.history.len().checked_sub(HISTORY_BYTES) {
            self.history.drain(..excess);
        }
        let _ = self.live.send(Bytes::copy_from_slice(data));
    }
}

struct Entry {
    info: Mutex<TerminalInfo>,
    pty: Pty,
    output: Mutex<Output>,
    child: Mutex<tokio::process::Child>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[async_trait]
impl Terminal for Entry {
    fn attach(&self) -> Attachment {
        let output = locked(&self.output);
        Attachment {
            history: output.history.clone(),
            live: output.live.subscribe(),
        }
    }

    async fn write(&self, data: &[u8]) -> io::Result<()> {
        self.pty.write_all(data).await
    }

    fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.pty.resize(cols, rows)
    }
}

/// The registry of the live terminals, by id.
#[derive(Default)]
pub struct TerminalHost {
    entries: Arc<Mutex<HashMap<String, Arc<Entry>>>>,
}

impl TerminalHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// The bytes of history held, which the memory measure counts.
    pub fn history_bytes(&self) -> usize {
        locked(&self.entries)
            .values()
            .map(|entry| locked(&entry.output).history.len())
            .sum()
    }

    /// Ends every terminal: the daemon goes, and they go with it.
    pub fn shutdown(&self) {
        for (_, entry) in locked(&self.entries).drain() {
            let _ = locked(&entry.child).start_kill();
        }
    }

    fn command(program: &str) -> io::Result<std::path::PathBuf> {
        match program {
            "shell" => Ok(std::env::var_os("SHELL")
                .unwrap_or_else(|| "/bin/sh".into())
                .into()),
            "tmrw" => std::env::current_exe(),
            other => Ok(other.into()),
        }
    }

    fn start(&self, id: &str, program: &str, project: &str) -> io::Result<Arc<Entry>> {
        let exe = Self::command(program)?;
        let env: Vec<(String, String)> = std::env::vars()
            .chain([("TERM".to_owned(), "xterm-256color".to_owned())])
            .collect();
        let (pty, child) = Pty::spawn(&exe, &[], Path::new(project), &env, START_SIZE)?;
        let entry = Arc::new(Entry {
            info: Mutex::new(TerminalInfo {
                id: id.to_owned(),
                program: program.to_owned(),
                project: project.to_owned(),
                session: None,
            }),
            pty,
            output: Mutex::new(Output {
                history: Vec::new(),
                live: broadcast::channel(256).0,
            }),
            child: Mutex::new(child),
        });
        let entries = Arc::clone(&self.entries);
        let reader = Arc::clone(&entry);
        let id = id.to_owned();
        tokio::spawn(async move {
            let mut buf = vec![0; 8192];
            while let Ok(read) = reader.pty.read(&mut buf).await {
                if read == 0 {
                    break;
                }
                locked(&reader.output).push(&buf[..read]);
            }
            let mut live = locked(&entries);
            if live
                .get(&id)
                .is_some_and(|entry| Arc::ptr_eq(entry, &reader))
            {
                live.remove(&id);
            }
            drop(live);
            let _ = locked(&reader.child).start_kill();
        });
        Ok(entry)
    }
}

#[async_trait]
impl Terminals for TerminalHost {
    async fn open(
        &self,
        id: &str,
        program: &str,
        project: &str,
    ) -> Result<Arc<dyn Terminal>, Rejected> {
        let mut entries = locked(&self.entries);
        if let Some(entry) = entries.get(id) {
            return Ok(Arc::clone(entry) as Arc<dyn Terminal>);
        }
        let entry = self
            .start(id, program, project)
            .map_err(|error| Rejected::new(format!("cannot start {program}: {error}")))?;
        entries.insert(id.to_owned(), Arc::clone(&entry));
        Ok(entry)
    }

    fn list(&self, project: &str) -> Vec<TerminalInfo> {
        let mut terminals: Vec<_> = locked(&self.entries)
            .values()
            .map(|entry| locked(&entry.info).clone())
            .filter(|info| info.project == project)
            .collect();
        terminals.sort_by(|a, b| a.id.cmp(&b.id));
        terminals
    }

    fn bind(&self, id: &str, session: Option<String>) -> Result<(), Rejected> {
        let entries = locked(&self.entries);
        let entry = entries
            .get(id)
            .ok_or_else(|| Rejected::new("unknown terminal"))?;
        locked(&entry.info).session = session;
        Ok(())
    }
}

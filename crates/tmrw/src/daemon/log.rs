//! The daemon's log: lines appended by the supervisor, followed by `tmrw daemon logs`.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// Past this size at startup, `daemon.log` becomes `daemon.log.1`: two files at most.
const LIMIT: u64 = 8 << 20;

/// The lines `daemon logs` shows before following.
const TAIL: usize = 50;

/// The supervisor's log file, one timestamped line per entry.
#[derive(Debug)]
pub(crate) struct DaemonLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl DaemonLog {
    /// Opens the log for appending, after moving a log past the limit to `.1`.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        if std::fs::metadata(path).is_ok_and(|meta| meta.len() > LIMIT) {
            let mut rotated = path.as_os_str().to_owned();
            rotated.push(".1");
            let _ = std::fs::rename(path, rotated);
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self {
            path: path.to_owned(),
            file: Mutex::new(file),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one line; a log that cannot be written never stops the daemon.
    pub(crate) fn line(&self, message: &str) {
        let line = format!("{} {message}\n", jiff::Timestamp::now());
        if let Ok(mut file) = self.file.lock() {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// `tmrw daemon logs`: the last lines of the log, then what is appended, until Ctrl-C. A log
/// that is rotated or truncated is read again from its start.
pub(crate) fn follow(path: &Path, out: &mut impl Write, err: &mut impl Write) -> io::Result<()> {
    let mut offset = match File::open(path) {
        Ok(file) => tail(file, out)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            writeln!(err, "waiting for {}", path.display())?;
            0
        }
        Err(error) => return Err(error),
    };
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let Ok(mut file) = File::open(path) else {
            continue;
        };
        let len = file.metadata()?.len();
        if len < offset {
            offset = 0;
        }
        if len == offset {
            continue;
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut chunk = Vec::new();
        file.read_to_end(&mut chunk)?;
        offset += chunk.len() as u64;
        out.write_all(&chunk)?;
        out.flush()?;
    }
}

/// Prints the last lines of the file and returns where it ends.
fn tail(file: File, out: &mut impl Write) -> io::Result<u64> {
    let mut lines = std::collections::VecDeque::with_capacity(TAIL);
    let mut reader = BufReader::new(file);
    let mut offset = 0;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        offset += read as u64;
        if lines.len() == TAIL {
            lines.pop_front();
        }
        lines.push_back(line.clone());
    }
    for line in lines {
        out.write_all(line.as_bytes())?;
    }
    out.flush()?;
    Ok(offset)
}

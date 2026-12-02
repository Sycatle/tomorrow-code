//! The memory cap of the commands of a session (`CLAUDE_CODE_TOOL_MEMORY_LIMIT`), as Claude Code
//! sets it on Linux: one memory cgroup that every Bash and Monitor command joins before it runs,
//! so that one runaway build cannot take the memory the rest of the session needs. The kernel
//! kills a command that cannot stay under it. To hand the memory controller down, every process
//! of the cgroup the session started in (the terminal's, often) moves to a child cgroup.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use tokio::process::Command;

/// The child cgroup the processes of the cgroup the session started in move to: cgroup v2 lets a
/// cgroup hand the memory controller to its children only once it holds no process itself.
const KEEPER: &str = "tmrw-keeper";
/// The cgroups of the commands are named after this, and the process of the session.
const COMMANDS: &str = "tmrw-bash-";
/// How many times the processes are moved to the keeper when one starts meanwhile.
const MOVES: usize = 5;
/// Moves the shell into the cgroup named by `$0`, then runs the command in it: what it starts
/// stays in the cgroup. A move that fails leaves the command without the cap.
const JOIN: &str = "{ echo 0 >\"$0\"; } 2>/dev/null; exec \"$@\"";

/// The cap of the session's commands, all of them together.
#[derive(Debug)]
pub struct MemoryCap {
    /// `cgroup.procs` of the cgroup of the commands.
    procs: PathBuf,
}

/// The first setup holds until the process ends, as in Claude Code: a changed value takes effect
/// at the next launch.
static SETUP: OnceLock<Result<Option<Arc<MemoryCap>>, String>> = OnceLock::new();

impl MemoryCap {
    /// The cap that `value` of `CLAUDE_CODE_TOOL_MEMORY_LIMIT` asks for, set up the first time.
    /// `Ok(None)`: no cap asked for, or a value that is not a size. The first call decides for
    /// the process: the later ones get its result, whatever their `value`.
    ///
    /// # Errors
    /// The cgroup could not be set up: commands run without a cap, and the error says why.
    pub fn from_env(value: Option<&str>) -> Result<Option<Arc<Self>>, String> {
        SETUP
            .get_or_init(|| match value.and_then(limit) {
                Some(bytes) => Self::set_up(bytes).map(|cap| Some(Arc::new(cap))),
                None => Ok(None),
            })
            .clone()
    }

    #[cfg(target_os = "linux")]
    fn set_up(bytes: u64) -> Result<Self, String> {
        let own = std::fs::read_to_string("/proc/self/cgroup")
            .map_err(|err| format!("cannot read /proc/self/cgroup: {err}"))?;
        let path = unified_path(&own).ok_or("no cgroup v2 hierarchy")?;
        Hierarchy::new(Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/')))
            .commands(bytes, std::process::id())
    }

    #[cfg(not(target_os = "linux"))]
    fn set_up(_bytes: u64) -> Result<Self, String> {
        Err("memory cgroups are Linux only".into())
    }

    /// `command` run so that it joins the cgroup first: `sh` moves itself there, then becomes the
    /// command. Its program, arguments, variables and directory are kept.
    pub(crate) fn confine(&self, command: Command) -> Command {
        let original = command.as_std();
        // Not looked up in a `PATH` the command may have changed.
        let mut confined = Command::new("/bin/sh");
        confined
            .arg("-c")
            .arg(JOIN)
            .arg(&self.procs)
            .arg(original.get_program())
            .args(original.get_args());
        for (name, value) in original.get_envs() {
            match value {
                Some(value) => confined.env(name, value),
                None => confined.env_remove(name),
            };
        }
        if let Some(dir) = original.get_current_dir() {
            confined.current_dir(dir);
        }
        confined.kill_on_drop(true);
        confined
    }
}

/// The bytes `value` names: digits alone, or with a `K`, `M`, `G` or `T` suffix. `None` for an
/// off value (`0`, `off`, `false`, `no`, `none`) and for anything that is not a size (`4e9`).
fn limit(value: &str) -> Option<u64> {
    let value = value.trim();
    let (digits, unit) = match value.char_indices().last()? {
        (at, suffix) if suffix.is_ascii_alphabetic() => (&value[..at], Some(suffix)),
        _ => (value, None),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let shift = match unit.map(|unit| unit.to_ascii_uppercase()) {
        None => 0,
        Some('K') => 10,
        Some('M') => 20,
        Some('G') => 30,
        Some('T') => 40,
        Some(_) => return None,
    };
    digits
        .parse::<u64>()
        .ok()?
        .checked_mul(1 << shift)
        .filter(|&bytes| bytes > 0)
}

/// The path of the cgroup v2 line (`0::/path`) of `/proc/self/cgroup`.
fn unified_path(cgroups: &str) -> Option<&str> {
    cgroups
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .filter(|path| path.starts_with('/'))
}

/// The cgroup the session runs in, which the cgroups of the cap go under.
struct Hierarchy {
    /// Where the keeper and the cgroups of the commands are created.
    parent: PathBuf,
}

impl Hierarchy {
    /// `own` is the cgroup of the session; a session started from a shell that an earlier one
    /// moved to the keeper puts its cgroup beside that one's.
    fn new(own: PathBuf) -> Self {
        let parent = match own.file_name().and_then(|name| name.to_str()) {
            Some(KEEPER) => own.parent().map_or(own.clone(), Path::to_path_buf),
            _ => own,
        };
        Self { parent }
    }

    /// The cgroup of the commands of process `pid`, capped at `bytes`.
    fn commands(&self, bytes: u64, pid: u32) -> Result<MemoryCap, String> {
        self.delegate_memory()?;
        self.remove_stale();
        let commands = self.parent.join(format!("{COMMANDS}{pid}"));
        match std::fs::create_dir(&commands) {
            Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(format!("cannot create {}: {err}", commands.display()));
            }
            _ => {}
        }
        write(&commands.join("memory.max"), &bytes.to_string())?;
        Ok(MemoryCap {
            procs: commands.join("cgroup.procs"),
        })
    }

    /// Hands the memory controller to the children: the processes of the cgroup move to the
    /// keeper first, since a cgroup with processes of its own cannot.
    fn delegate_memory(&self) -> Result<(), String> {
        let control = self.parent.join("cgroup.subtree_control");
        if read(&control)?
            .split_whitespace()
            .any(|name| name == "memory")
        {
            return Ok(());
        }
        let keeper = self.parent.join(KEEPER);
        match std::fs::create_dir(&keeper) {
            Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(format!("cannot create {}: {err}", keeper.display()));
            }
            _ => {}
        }
        let mut last = String::new();
        for _ in 0..MOVES {
            for pid in read(&self.parent.join("cgroup.procs"))?.lines() {
                // A process that ended meanwhile cannot move.
                let _ = std::fs::write(keeper.join("cgroup.procs"), pid);
            }
            match write(&control, "+memory") {
                Ok(()) => return Ok(()),
                Err(err) => last = err,
            }
        }
        Err(last)
    }

    /// The cgroups of the commands of sessions that ended, whose process is gone; the kernel
    /// removes only a cgroup without processes.
    fn remove_stale(&self) {
        let Ok(entries) = std::fs::read_dir(&self.parent) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.strip_prefix(COMMANDS)) else {
                continue;
            };
            if !Path::new("/proc").join(pid).exists() {
                let _ = std::fs::remove_dir(entry.path());
            }
        }
    }
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|err| format!("cannot read {}: {err}", path.display()))
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|err| format!("cannot write {}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_is_digits_with_an_optional_suffix() {
        assert_eq!(limit("4096"), Some(4096));
        assert_eq!(limit("4G"), Some(4 << 30));
        assert_eq!(limit(" 512m "), Some(512 << 20));
        assert_eq!(limit("2K"), Some(2048));
        assert_eq!(limit("1T"), Some(1 << 40));
        for off in ["0", "off", "false", "no", "none", "0G"] {
            assert_eq!(limit(off), None, "{off}");
        }
        for unreadable in ["4e9", "4GB", "-1", "G", "", "1.5G", "99999999999T"] {
            assert_eq!(limit(unreadable), None, "{unreadable}");
        }
    }

    #[test]
    fn the_cgroup_of_the_session_is_its_v2_line() {
        let own = "12:memory:/old\n0::/user.slice/app.service\n";
        assert_eq!(unified_path(own), Some("/user.slice/app.service"));
        assert_eq!(unified_path("4:memory:/x\n"), None);
    }

    #[test]
    fn a_session_moved_to_a_keeper_creates_beside_it() {
        let parent = Path::new("/sys/fs/cgroup/app.service");
        assert_eq!(Hierarchy::new(parent.join(KEEPER)).parent, parent);
        assert_eq!(Hierarchy::new(parent.to_path_buf()).parent, parent);
    }

    #[test]
    fn the_cgroup_is_set_up_in_a_hierarchy_that_hands_memory_down() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        std::fs::write(parent.join("cgroup.subtree_control"), "memory pids").unwrap();
        // No process has this id: the kernel's ids stay below 2^22.
        std::fs::create_dir(parent.join(format!("{COMMANDS}99999999"))).unwrap();
        let live = parent.join(format!("{COMMANDS}{}", std::process::id()));
        std::fs::create_dir(&live).unwrap();
        let cap = Hierarchy::new(parent.to_path_buf())
            .commands(4 << 30, 7)
            .unwrap();
        assert_eq!(cap.procs, parent.join(format!("{COMMANDS}7/cgroup.procs")));
        assert_eq!(
            std::fs::read_to_string(parent.join(format!("{COMMANDS}7/memory.max"))).unwrap(),
            (4u64 << 30).to_string()
        );
        assert!(
            !parent.join(format!("{COMMANDS}99999999")).exists(),
            "stale, removed"
        );
        assert!(live.exists(), "the cgroup of a live session stays");
    }

    #[tokio::test]
    async fn a_confined_command_joins_the_cgroup_then_runs_with_its_settings() {
        let dir = tempfile::tempdir().unwrap();
        let procs = dir.path().join("cgroup.procs");
        let cap = MemoryCap {
            procs: procs.clone(),
        };
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("printf '%s %s' \"$GREETING\" \"$(basename \"$PWD\")\"")
            .env("GREETING", "hello")
            .current_dir(dir.path());
        let output = cap.confine(command).output().await.unwrap();
        let name = dir.path().file_name().unwrap().to_string_lossy();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("hello {name}")
        );
        assert_eq!(std::fs::read_to_string(procs).unwrap(), "0\n");
    }
}

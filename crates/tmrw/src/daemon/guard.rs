//! The guardian of a background session's terminal: a small process per worker that holds the
//! master side of its pty, so that the worker outlives the daemon (a restart, `stop
//! --keep-workers`, a crash) and a new daemon adopts it again.
//!
//! The daemon starts `tmrw __pty-guard <socket> <cols> <rows> <cwd> <program> <args>...`. The
//! guardian listens on the Unix socket first, then starts the program on a new terminal. Each
//! daemon that connects gets one header line, `{"pid":…,"replay":…}`, with the master descriptor
//! attached (`SCM_RIGHTS`), then the output the guardian kept while no daemon was there. When the
//! program ends, the guardian writes `{"exit":…}` to the daemon connected, and to `<id>.exit` for
//! one that comes later, then goes. While no daemon is connected, it reads the terminal itself,
//! so the program never blocks on its output.

use std::collections::VecDeque;
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{ControlMessage, ControlMessageOwned, MsgFlags, recvmsg, sendmsg};
use serde_json::{Value, json};

use super::pty;

/// The first argument that makes the binary a guardian.
pub const GUARD_ARG: &str = "__pty-guard";

/// What the guardian keeps of the output while no daemon reads it.
const KEPT: usize = 256 * 1024;

/// How long the daemon waits for a new guardian to listen.
const LISTENING: Duration = Duration::from_secs(5);

/// Runs the guardian when the binary was started as one; before any runtime or thread.
pub fn run_if_requested() -> Option<u8> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != GUARD_ARG {
        return None;
    }
    let mut args = args.map(|arg| arg.to_string_lossy().into_owned());
    let (Some(socket), Some(cols), Some(rows), Some(cwd), Some(program)) = (
        args.next(),
        args.next(),
        args.next(),
        args.next(),
        args.next(),
    ) else {
        return Some(2);
    };
    let size = (cols.parse().unwrap_or(120), rows.parse().unwrap_or(40));
    let rest: Vec<String> = args.collect();
    let guardian = Guardian {
        socket: PathBuf::from(socket),
    };
    Some(
        match guardian.run(Path::new(&program), &rest, Path::new(&cwd), size) {
            Ok(()) => 0,
            Err(_) => 1,
        },
    )
}

/// Where the guardian of a worker listens, and where it leaves the end of the program.
#[derive(Debug, Clone)]
pub struct Guardian {
    socket: PathBuf,
}

/// A worker the daemon took over from its guardian.
pub struct Adopted {
    pub master: OwnedFd,
    pub pid: u32,
    /// What the program wrote while no daemon read it.
    pub replay: Vec<u8>,
    /// The connection the end of the program comes on.
    pub link: UnixStream,
}

impl Guardian {
    /// The guardian of the worker `id`, whose files live in `dir`.
    pub fn of(dir: &Path, id: &str) -> Self {
        Self {
            socket: dir.join(format!("{id}.sock")),
        }
    }

    fn exit_file(&self) -> PathBuf {
        self.socket.with_extension("exit")
    }

    /// Starts the guardian of `program`, in a process group of its own so that what stops the
    /// daemon does not reach it, and takes the worker over. The guardian process is returned to
    /// be waited for.
    ///
    /// # Errors
    /// The guardian cannot start, or does not listen in time.
    pub fn start(
        &self,
        program: &Path,
        args: &[String],
        cwd: &Path,
        env: &[(String, String)],
        (cols, rows): (u16, u16),
    ) -> io::Result<(Adopted, tokio::process::Child)> {
        if let Some(dir) = self.socket.parent() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(self.exit_file());
        let mut command = std::process::Command::new(program);
        command
            .arg(GUARD_ARG)
            .arg(&self.socket)
            .arg(cols.to_string())
            .arg(rows.to_string())
            .arg(cwd)
            .arg(program)
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut process = tokio::process::Command::from(command).spawn()?;
        let deadline = Instant::now() + LISTENING;
        loop {
            match self.adopt() {
                Ok(adopted) => return Ok((adopted, process)),
                Err(error) if Instant::now() >= deadline => {
                    let _ = process.start_kill();
                    return Err(error);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// Takes the worker over from a guardian that runs.
    ///
    /// # Errors
    /// No guardian listens, or the exchange failed.
    pub fn adopt(&self) -> io::Result<Adopted> {
        let link = UnixStream::connect(&self.socket)?;
        link.set_read_timeout(Some(LISTENING))?;
        let mut header = [0u8; 256];
        let mut space = nix::cmsg_space!([std::os::fd::RawFd; 1]);
        let (read, master) = {
            let mut slices = [IoSliceMut::new(&mut header)];
            let message = recvmsg::<()>(
                link.as_raw_fd(),
                &mut slices,
                Some(&mut space),
                MsgFlags::MSG_CMSG_CLOEXEC,
            )
            .map_err(io::Error::from)?;
            let master = message
                .cmsgs()
                .map_err(io::Error::from)?
                .find_map(|cmsg| match cmsg {
                    ControlMessageOwned::ScmRights(fds) => fds.first().copied(),
                    _ => None,
                });
            (message.bytes, master)
        };
        let master = master.ok_or_else(|| io::Error::other("the guardian sent no terminal"))?;
        let master = pty::received(master);
        let line = header[..read]
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        let header: Value = serde_json::from_slice(line).map_err(io::Error::other)?;
        let pid = header["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok());
        let pid = pid.ok_or_else(|| io::Error::other("the guardian sent no pid"))?;
        let kept = header["replay"]
            .as_u64()
            .and_then(|len| usize::try_from(len).ok());
        let mut replay = vec![0u8; kept.unwrap_or(0).min(KEPT)];
        (&link).read_exact(&mut replay)?;
        link.set_read_timeout(None)?;
        Ok(Adopted {
            master,
            pid,
            replay,
            link,
        })
    }

    /// Whether the program of a guardian that is gone succeeded, when it left its end.
    pub fn ended(&self) -> Option<bool> {
        let text = std::fs::read_to_string(self.exit_file()).ok()?;
        Some(exit_success(&text))
    }

    /// Removes what the guardian left.
    pub fn clean(&self) {
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(self.exit_file());
    }

    fn run(&self, program: &Path, args: &[String], cwd: &Path, size: (u16, u16)) -> io::Result<()> {
        let _ = std::fs::remove_file(&self.socket);
        let listener = UnixListener::bind(&self.socket)?;
        listener.set_nonblocking(true)?;
        let env: Vec<(String, String)> = std::env::vars().collect();
        let (master, mut child) = pty::spawn_blocking(program, args, cwd, &env, size)?;
        let pid = child.id();
        let mut daemon: Option<UnixStream> = None;
        let mut kept: VecDeque<u8> = VecDeque::new();
        let mut hung_up = false;
        let mut buf = vec![0u8; 8192];
        loop {
            if let Some(status) = child.try_wait()? {
                let end = format!("{}\n", json!({ "exit": status.code().unwrap_or(-1) }));
                let _ = std::fs::write(self.exit_file(), &end);
                if let Some(daemon) = &mut daemon {
                    let _ = daemon.write_all(end.as_bytes());
                }
                let _ = std::fs::remove_file(&self.socket);
                return Ok(());
            }
            let (accept, gone, output) = {
                let mut fds = vec![PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
                if let Some(daemon) = &daemon {
                    fds.push(PollFd::new(daemon.as_fd(), PollFlags::POLLIN));
                }
                let reads = daemon.is_none() && !hung_up;
                if reads {
                    fds.push(PollFd::new(master.as_fd(), PollFlags::POLLIN));
                }
                let _ = poll(&mut fds, PollTimeout::from(250u16));
                let ready = |fd: &PollFd| fd.revents().is_some_and(|events| !events.is_empty());
                (
                    ready(&fds[0]),
                    daemon.is_some() && ready(&fds[1]),
                    reads && fds.last().is_some_and(ready),
                )
            };
            if gone {
                let mut byte = [0u8; 1];
                let still = daemon
                    .as_mut()
                    .is_some_and(|daemon| matches!(daemon.read(&mut byte), Ok(read) if read > 0));
                if !still {
                    daemon = None;
                }
            }
            if output {
                match nix::unistd::read(&master, &mut buf) {
                    Ok(0) | Err(nix::errno::Errno::EIO) => hung_up = true,
                    Ok(read) => {
                        kept.extend(&buf[..read]);
                        let over = kept.len().saturating_sub(KEPT);
                        kept.drain(..over);
                    }
                    Err(_) => {}
                }
            }
            if accept && let Ok((stream, _)) = listener.accept() {
                stream.set_nonblocking(false)?;
                let replay: Vec<u8> = kept.drain(..).collect();
                if hand_over(&stream, &master, pid, &replay).is_ok() {
                    daemon = Some(stream);
                }
            }
        }
    }
}

/// Sends the header with the terminal attached, then what was kept.
fn hand_over(stream: &UnixStream, master: &OwnedFd, pid: u32, replay: &[u8]) -> io::Result<()> {
    let header = format!("{}\n", json!({ "pid": pid, "replay": replay.len() }));
    let fds = [master.as_raw_fd()];
    sendmsg::<()>(
        stream.as_raw_fd(),
        &[IoSlice::new(header.as_bytes())],
        &[ControlMessage::ScmRights(&fds)],
        MsgFlags::empty(),
        None,
    )
    .map_err(io::Error::from)?;
    let mut stream = stream;
    stream.write_all(replay)
}

/// Whether the end line `{"exit":…}` says the program succeeded.
pub fn exit_success(text: &str) -> bool {
    text.lines()
        .find_map(|line| serde_json::from_str::<Value>(line).ok())
        .is_some_and(|end| end["exit"] == 0)
}

/// Waits for the end the guardian tells on `link`: whether the program succeeded. A guardian
/// that goes without a word (killed) is a failure, unless it left its end in the file.
pub async fn wait_end(link: UnixStream, guardian: Guardian) -> bool {
    use tokio::io::AsyncBufReadExt;
    let mut line = String::new();
    if link.set_nonblocking(true).is_ok()
        && let Ok(link) = tokio::net::UnixStream::from_std(link)
    {
        let _ = tokio::io::BufReader::new(link).read_line(&mut line).await;
    }
    if line.trim().is_empty() {
        return guardian.ended().unwrap_or(false);
    }
    exit_success(&line)
}

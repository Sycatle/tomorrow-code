//! A pseudo-terminal that a background session runs in, and the terminal of the person who
//! attaches. The only unsafe code of the daemon lives here: the controlling terminal of the
//! child, and the window size.
#![allow(
    unsafe_code,
    reason = "TIOCSCTTY in the child before exec, the window size ioctls and the descriptor a guardian sends: no safe wrapper exists"
)]

use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::pty::{Winsize, openpty};
use nix::sys::termios::{self, SetArg, Termios};
use tokio::io::unix::AsyncFd;

nix::ioctl_write_ptr_bad!(set_window_size, nix::libc::TIOCSWINSZ, Winsize);
nix::ioctl_read_bad!(get_window_size, nix::libc::TIOCGWINSZ, Winsize);

fn winsize(cols: u16, rows: u16) -> Winsize {
    Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// The master side of a pseudo-terminal, shared by the task that reads and the ones that write.
#[derive(Debug, Clone)]
pub struct Pty {
    master: Arc<AsyncFd<OwnedFd>>,
}

impl Pty {
    /// Runs `program` with its three standard streams on a new terminal of `size`, as the leader
    /// of a session whose controlling terminal it is. The environment is exactly `env`.
    ///
    /// # Errors
    /// The terminal cannot be opened or the program cannot start.
    pub fn spawn(
        program: &Path,
        args: &[String],
        cwd: &Path,
        env: &[(String, String)],
        size: (u16, u16),
    ) -> io::Result<(Self, tokio::process::Child)> {
        let (master, command) = prepare(program, args, cwd, env, size)?;
        let child = tokio::process::Command::from(command).spawn()?;
        Ok((Self::from_master(master)?, child))
    }

    /// The terminal whose master side is `master`: one a guardian handed over.
    ///
    /// # Errors
    /// The descriptor cannot be made non-blocking or registered with the runtime.
    pub fn from_master(master: OwnedFd) -> io::Result<Self> {
        fcntl(master.as_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).map_err(io::Error::from)?;
        fcntl(master.as_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
        let master = Arc::new(
            // SAFETY: the master is owned by the `AsyncFd` and stays open as long as it lives.
            unsafe { AsyncFd::register(master) }.map_err(|error| error.into_parts().1)?,
        );
        Ok(Self { master })
    }

    /// Reads what the program wrote; 0 or an error when it is gone.
    ///
    /// # Errors
    /// The terminal is closed (EIO once the program and its children are gone).
    pub async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut ready = self.master.readable().await?;
            match ready.try_io(|fd| nix::unistd::read(fd.get_ref(), buf).map_err(io::Error::from)) {
                Ok(result) => return result,
                Err(_would_block) => {}
            }
        }
    }

    /// Types `data` into the program.
    ///
    /// # Errors
    /// The terminal is closed.
    pub async fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let mut ready = self.master.writable().await?;
            match ready.try_io(|fd| nix::unistd::write(fd.get_ref(), data).map_err(io::Error::from))
            {
                Ok(written) => data = &data[written?..],
                Err(_would_block) => {}
            }
        }
        Ok(())
    }

    /// Gives the terminal a new size; the program gets SIGWINCH when it changed.
    ///
    /// # Errors
    /// The ioctl failed.
    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let size = winsize(cols, rows);
        // SAFETY: the descriptor is the open master and `size` is a valid `winsize`.
        unsafe { set_window_size(self.master.as_raw_fd(), &size) }
            .map(drop)
            .map_err(io::Error::from)
    }
}

/// Owns the terminal descriptor a guardian just sent over its socket.
pub fn received(fd: std::os::fd::RawFd) -> OwnedFd {
    use std::os::fd::FromRawFd;
    // SAFETY: the descriptor was just received with `SCM_RIGHTS` and nothing else owns it.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

/// Runs `program` on a new terminal, without a runtime: what the guardian of a background session
/// does. Returns the master side (non-blocking) and the program.
///
/// # Errors
/// The terminal cannot be opened or the program cannot start.
pub fn spawn_blocking(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    size: (u16, u16),
) -> io::Result<(OwnedFd, std::process::Child)> {
    let (master, mut command) = prepare(program, args, cwd, env, size)?;
    let child = command.spawn()?;
    Ok((master, child))
}

/// A new terminal of `cols` x `rows`, and the command that runs `program` on it as the leader of
/// a session whose controlling terminal it is, with exactly `env`.
fn prepare(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    (cols, rows): (u16, u16),
) -> io::Result<(OwnedFd, std::process::Command)> {
    let pair = openpty(&winsize(cols, rows), None).map_err(io::Error::from)?;
    fcntl(pair.master.as_fd(), FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).map_err(io::Error::from)?;
    fcntl(pair.master.as_fd(), FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::from(pair.slave.try_clone()?))
        .stdout(Stdio::from(pair.slave.try_clone()?))
        .stderr(Stdio::from(pair.slave));
    // SAFETY: only async-signal-safe calls run between fork and exec: setsid and ioctl.
    unsafe {
        command.pre_exec(|| {
            nix::unistd::setsid().map_err(io::Error::from)?;
            if nix::libc::ioctl(0, nix::libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((pair.master, command))
}

/// The size of the terminal on standard input, in columns and rows.
pub fn terminal_size() -> Option<(u16, u16)> {
    let mut size = winsize(0, 0);
    // SAFETY: standard input is a valid descriptor and `size` is a valid `winsize`.
    unsafe { get_window_size(io::stdin().as_raw_fd(), &mut size) }.ok()?;
    (size.ws_col > 0 && size.ws_row > 0).then_some((size.ws_col, size.ws_row))
}

/// The terminal of the person put in raw mode, and given back as it was when dropped.
pub struct RawMode {
    saved: Termios,
}

impl RawMode {
    /// Puts standard input in raw mode.
    ///
    /// # Errors
    /// Standard input is not a terminal.
    pub fn enter() -> io::Result<Self> {
        let stdin = io::stdin();
        let saved = termios::tcgetattr(&stdin).map_err(io::Error::from)?;
        let mut raw = saved.clone();
        termios::cfmakeraw(&mut raw);
        termios::tcsetattr(&stdin, SetArg::TCSANOW, &raw).map_err(io::Error::from)?;
        Ok(Self { saved })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(io::stdin(), SetArg::TCSANOW, &self.saved);
    }
}

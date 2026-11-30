//! What runs inside the sandbox. The `tmrw` binary mounts itself at `<runtime>/helper` and runs
//! as `helper __tmrw-sandbox-init`, so no other program is needed (`socat` in srt):
//!
//! 1. it starts a relay process that listens on the loopback ports of the sandbox and passes
//!    each connection to the proxy on the host through the Unix socket;
//! 2. it installs the seccomp filter, which refuses to create Unix sockets, so that the command
//!    cannot reach the proxy or any other socket but through the relay's ports;
//! 3. it replaces itself with the command.
//!
//! The relay starts before the filter and stays free of it. The sandbox ends with the command
//! (`--die-with-parent`, `--unshare-pid`), which takes the relay with it.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

use crate::seccomp::SeccompOptions;

pub(crate) const INIT: &str = "__tmrw-sandbox-init";
const RELAY: &str = "__tmrw-sandbox-relay";
pub(crate) const HTTP_PORT: u16 = 3128;
pub(crate) const SOCKS_PORT: u16 = 1080;
const READY: &str = "tmrw-sandbox-relay-ready";

/// To call first in `main`: when the process was started as the helper, runs it and returns its
/// exit code. `None` means this is a normal start.
///
/// The init stage does not return when it succeeds: it becomes the command.
pub fn run_if_requested() -> Option<u8> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let first = args.first()?.to_str()?;
    match first {
        INIT => Some(init(&args[1..])),
        RELAY => Some(relay(Path::new(args.get(1)?))),
        _ => None,
    }
}

/// `init <socket> <flags> -- <command> [args]`
fn init(args: &[std::ffi::OsString]) -> u8 {
    use std::os::unix::process::CommandExt;

    let Some(split) = args.iter().position(|arg| arg == "--") else {
        eprintln!("tmrw sandbox: the helper needs a command after `--`");
        return 2;
    };
    let (options, command) = (&args[..split], &args[split + 1..]);
    let Some((socket, flags)) = options.split_first() else {
        eprintln!("tmrw sandbox: the helper needs the proxy socket");
        return 2;
    };
    let Some((program, rest)) = command.split_first() else {
        eprintln!("tmrw sandbox: the helper needs a command after `--`");
        return 2;
    };

    // Kept alive until the command replaces this process: the relay stops if its parent's
    // namespace ends, not when this handle drops.
    let relay = std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg(RELAY)
            .arg(socket)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    });
    let mut relay = match relay {
        Ok(relay) => relay,
        Err(error) => {
            eprintln!("tmrw sandbox: cannot start the network relay: {error}");
            return 1;
        }
    };
    let mut line = String::new();
    let stdout = relay.stdout.take().map(BufReader::new);
    if stdout.is_none_or(|mut stdout| stdout.read_line(&mut line).is_err()) || line.trim() != READY
    {
        eprintln!("tmrw sandbox: the network relay did not start");
        return 1;
    }

    if let Err(error) = SeccompOptions::parse(flags).apply() {
        eprintln!("tmrw sandbox: cannot install the seccomp filter: {error}");
        return 1;
    }
    let error = Command::new(program).args(rest).exec();
    eprintln!(
        "tmrw sandbox: cannot run {}: {error}",
        program.to_string_lossy()
    );
    127
}

/// Listens on both loopback ports and passes every connection to the proxy.
fn relay(socket: &Path) -> u8 {
    let http = TcpListener::bind(("127.0.0.1", HTTP_PORT));
    let socks = TcpListener::bind(("127.0.0.1", SOCKS_PORT));
    let (Ok(http), Ok(socks)) = (http, socks) else {
        return 1;
    };
    println!("{READY}");
    let _ = io::stdout().flush();
    let socket = socket.to_path_buf();
    let serve = |listener: TcpListener, socket: std::path::PathBuf| {
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let socket = socket.clone();
                thread::spawn(move || pipe(client, &socket));
            }
        })
    };
    let first = serve(http, socket.clone());
    let second = serve(socks, socket);
    let _ = first.join();
    let _ = second.join();
    0
}

fn pipe(client: TcpStream, socket: &Path) {
    let Ok(proxy) = UnixStream::connect(socket) else {
        return;
    };
    let (Ok(mut client_in), Ok(mut proxy_in)) = (client.try_clone(), proxy.try_clone()) else {
        return;
    };
    let (mut client_out, mut proxy_out) = (client, proxy);
    let upstream = thread::spawn(move || {
        let _ = io::copy(&mut client_in, &mut proxy_out);
        let _ = proxy_out.shutdown(std::net::Shutdown::Write);
    });
    let _ = io::copy(&mut proxy_in, &mut client_out);
    let _ = client_out.shutdown(std::net::Shutdown::Write);
    let _ = upstream.join();
}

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
    let flag = |name: &str| flags.iter().any(|flag| flag == name);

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

    if let Err(error) = filter::apply(flag("--allow-unix-sockets"), flag("--allow-nested-userns")) {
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

/// The seccomp filter of the command, after srt: no Unix sockets, hence no way around the proxy
/// relay, and nothing that could undo the confinement or reach the unfiltered relay.
pub(crate) mod filter {
    use std::collections::BTreeMap;

    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };

    const AF_UNIX: u64 = 1;
    const AF_VSOCK: u64 = 40;
    /// `CLONE_NEWNS`, `NEWCGROUP`, `NEWUTS`, `NEWIPC`, `NEWUSER`, `NEWPID`, `NEWNET`.
    const CLONE_NEW: [u64; 7] = [
        0x0002_0000,
        0x0200_0000,
        0x0400_0000,
        0x0800_0000,
        0x1000_0000,
        0x2000_0000,
        0x4000_0000,
    ];

    pub fn apply(allow_unix_sockets: bool, allow_nested_userns: bool) -> Result<(), String> {
        for program in programs(allow_unix_sockets, allow_nested_userns)? {
            seccompiler::apply_filter(&program).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Two filters, installed one after the other: most calls fail with `EPERM`, `clone3` with
    /// `ENOSYS` so that libc falls back to `clone`, whose flags the filter can read.
    pub fn programs(
        allow_unix_sockets: bool,
        allow_nested_userns: bool,
    ) -> Result<Vec<BpfProgram>, String> {
        let arch = target_arch()?;
        let always = |rules: &mut BTreeMap<i64, Vec<SeccompRule>>, calls: &[i64]| {
            calls.iter().for_each(|call| {
                rules.insert(*call, Vec::new());
            });
        };
        let when = |index: u8, size: SeccompCmpArgLen, op: SeccompCmpOp, value: u64| {
            SeccompRule::new(vec![
                SeccompCondition::new(index, size, op, value).map_err(|e| e.to_string())?,
            ])
            .map_err(|error| error.to_string())
        };

        let mut denied = BTreeMap::new();
        // io_uring can open sockets without going through `socket`, so the filter would miss it.
        always(
            &mut denied,
            &[
                libc::SYS_ptrace,
                libc::SYS_process_vm_readv,
                libc::SYS_process_vm_writev,
                libc::SYS_io_uring_setup,
                libc::SYS_io_uring_enter,
                libc::SYS_io_uring_register,
                libc::SYS_mount,
                libc::SYS_umount2,
                libc::SYS_pivot_root,
                libc::SYS_open_by_handle_at,
                libc::SYS_kexec_load,
                libc::SYS_open_tree,
                libc::SYS_move_mount,
                libc::SYS_fsopen,
                libc::SYS_fsconfig,
                libc::SYS_fsmount,
                libc::SYS_fspick,
                libc::SYS_mount_setattr,
            ],
        );
        if !allow_nested_userns {
            always(&mut denied, &[libc::SYS_unshare, libc::SYS_setns]);
            let flags = CLONE_NEW
                .iter()
                .map(|flag| {
                    when(
                        0,
                        SeccompCmpArgLen::Qword,
                        SeccompCmpOp::MaskedEq(*flag),
                        *flag,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            denied.insert(libc::SYS_clone, flags);
        }
        if !allow_unix_sockets {
            let domains = [AF_UNIX, AF_VSOCK]
                .map(|domain| when(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, domain));
            let mut rules = Vec::new();
            for rule in domains {
                rules.push(rule?);
            }
            denied.insert(libc::SYS_socket, rules);
        }

        let compile = |rules, errno: i32| -> Result<BpfProgram, String> {
            SeccompFilter::new(
                rules,
                SeccompAction::Allow,
                SeccompAction::Errno(errno as u32),
                arch,
            )
            .and_then(BpfProgram::try_from)
            .map_err(|error| error.to_string())
        };
        let mut programs = vec![compile(denied, libc::EPERM)?];
        if !allow_nested_userns {
            let clone3 = BTreeMap::from([(libc::SYS_clone3, Vec::new())]);
            programs.push(compile(clone3, libc::ENOSYS)?);
        }
        Ok(programs)
    }

    fn target_arch() -> Result<TargetArch, String> {
        TargetArch::try_from(std::env::consts::ARCH)
            .map_err(|_| format!("no seccomp filter for {}", std::env::consts::ARCH))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn the_filters_compile() {
            assert_eq!(super::programs(false, false).unwrap().len(), 2);
            assert_eq!(super::programs(true, true).unwrap().len(), 1);
        }
    }
}

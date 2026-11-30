//! The seccomp filter of the command, after srt: no Unix sockets, hence no way around the proxy
//! relay, and nothing that could undo the confinement or reach the unfiltered relay.

use std::collections::BTreeMap;
use std::ffi::OsString;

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

const ALLOW_UNIX_SOCKETS: &str = "--allow-unix-sockets";
const ALLOW_NESTED_USERNS: &str = "--allow-nested-userns";

/// What the filter lets through. The host writes it as arguments ([`SeccompOptions::to_args`])
/// and the helper in the sandbox reads it back ([`SeccompOptions::parse`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SeccompOptions {
    allow_unix_sockets: bool,
    allow_nested_userns: bool,
}

impl SeccompOptions {
    /// `sandbox.network.allowAllUnixSockets`: Unix sockets may be created.
    pub fn allow_unix_sockets(self, allow: bool) -> Self {
        Self {
            allow_unix_sockets: allow,
            ..self
        }
    }

    /// `sandbox.allowNestedUserNamespaces`: the command may create namespaces.
    pub fn allow_nested_userns(self, allow: bool) -> Self {
        Self {
            allow_nested_userns: allow,
            ..self
        }
    }

    pub fn to_args(self) -> Vec<OsString> {
        let mut args = Vec::new();
        if self.allow_unix_sockets {
            args.push(ALLOW_UNIX_SOCKETS.into());
        }
        if self.allow_nested_userns {
            args.push(ALLOW_NESTED_USERNS.into());
        }
        args
    }

    /// Reads what [`SeccompOptions::to_args`] wrote; any other argument is ignored.
    pub fn parse(args: &[OsString]) -> Self {
        let has = |name: &str| args.iter().any(|arg| arg == name);
        Self {
            allow_unix_sockets: has(ALLOW_UNIX_SOCKETS),
            allow_nested_userns: has(ALLOW_NESTED_USERNS),
        }
    }

    pub fn apply(self) -> Result<(), String> {
        for program in self.programs()? {
            seccompiler::apply_filter(&program).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// Two filters, installed one after the other: most calls fail with `EPERM`, `clone3` with
    /// `ENOSYS` so that libc falls back to `clone`, whose flags the filter can read.
    fn programs(self) -> Result<Vec<BpfProgram>, String> {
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
        if !self.allow_nested_userns {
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
        if !self.allow_unix_sockets {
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
        if !self.allow_nested_userns {
            let clone3 = BTreeMap::from([(libc::SYS_clone3, Vec::new())]);
            programs.push(compile(clone3, libc::ENOSYS)?);
        }
        Ok(programs)
    }
}

fn target_arch() -> Result<TargetArch, String> {
    TargetArch::try_from(std::env::consts::ARCH)
        .map_err(|_| format!("no seccomp filter for {}", std::env::consts::ARCH))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filters_compile() {
        assert_eq!(SeccompOptions::default().programs().unwrap().len(), 2);
        let open = SeccompOptions::default()
            .allow_unix_sockets(true)
            .allow_nested_userns(true);
        assert_eq!(open.programs().unwrap().len(), 1);
    }

    #[test]
    fn the_helper_reads_back_the_options_the_host_wrote() {
        for unix in [false, true] {
            for userns in [false, true] {
                let options = SeccompOptions::default()
                    .allow_unix_sockets(unix)
                    .allow_nested_userns(userns);
                assert_eq!(SeccompOptions::parse(&options.to_args()), options);
            }
        }
    }
}

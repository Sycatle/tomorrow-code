//! Reads the machine profile. Two depths: [`Probe::light`] reads files only (cores, memory, an AMD
//! GPU) and takes microseconds, so that it can run at every start; [`Probe::full`] also looks the
//! tools up on the search path and asks them their versions, the NVIDIA card and the disk, all at
//! once, each with a time limit, for `tmrw doctor` and the welcome screen.

use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::machine::{Disk, Gpu, Machine, Memory, Role, Tool};

/// What a program gets to answer `--version`.
const VERSION_WAIT: Duration = Duration::from_millis(500);
/// `nvidia-smi` is slow to wake a sleeping card.
const GPU_WAIT: Duration = Duration::from_millis(1500);

/// The tools tmrw looks for, and whether it needs them.
const TOOLS: [(&str, Role); 6] = [
    ("git", Role::Required),
    ("bwrap", Role::Required),
    ("rg", Role::Optional),
    ("gh", Role::Optional),
    ("docker", Role::Optional),
    ("ollama", Role::Optional),
];

/// Reads the profile of the machine; the disk it looks at is the one of `data_dir`.
#[derive(Debug, Clone)]
pub struct Probe {
    data_dir: PathBuf,
    path: std::ffi::OsString,
}

impl Probe {
    /// A probe that looks tools up on the `PATH` of the process.
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            path: std::env::var_os("PATH").unwrap_or_default(),
        }
    }

    /// Cores, memory and an AMD card, from files: no process is started. No tool, no disk.
    pub fn light(&self) -> Machine {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let memory = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|text| parse_meminfo(&text));
        Machine::new(
            cpus,
            memory,
            amd_gpu(Path::new("/sys/class/drm")),
            None,
            vec![],
        )
    }

    /// The load average over one minute, from `/proc/loadavg`.
    pub fn load_average(&self) -> Option<f64> {
        std::fs::read_to_string("/proc/loadavg")
            .ok()?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }

    /// The disk of the data directory, from `df`.
    pub fn disk(&self) -> Option<Disk> {
        let existing = self
            .data_dir
            .ancestors()
            .find(|dir| dir.is_dir())?
            .to_path_buf();
        let out = run(
            Path::new("df"),
            &[OsStr::new("-Pk"), existing.as_os_str()],
            VERSION_WAIT,
        )?;
        let (total_mb, free_mb) = parse_df(&out)?;
        Some(Disk::new(self.data_dir.clone(), total_mb, free_mb))
    }

    /// Everything. The tools, the NVIDIA card and the disk are asked at the same time.
    pub fn full(&self) -> Machine {
        let light = self.light();
        std::thread::scope(|scope| {
            let tools: Vec<_> = TOOLS
                .iter()
                .map(|&(name, role)| scope.spawn(move || self.tool(name, role)))
                .collect();
            let disk = scope.spawn(|| self.disk());
            let nvidia = scope.spawn(|| self.nvidia_gpu());
            let tools = tools
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect();
            let gpu = nvidia
                .join()
                .ok()
                .flatten()
                .or_else(|| light.gpu().cloned());
            Machine::new(
                light.cpus(),
                light.memory(),
                gpu,
                disk.join().ok().flatten(),
                tools,
            )
        })
    }

    fn tool(&self, name: &'static str, role: Role) -> Tool {
        match find_in(&self.path, name) {
            None => Tool::missing(name, role),
            Some(program) => {
                let version = run(&program, &[OsStr::new("--version")], VERSION_WAIT)
                    .and_then(|out| first_version(&out));
                Tool::found(name, role, version)
            }
        }
    }

    fn nvidia_gpu(&self) -> Option<Gpu> {
        let program = find_in(&self.path, "nvidia-smi")?;
        let args = [
            OsStr::new("--query-gpu=name,memory.total"),
            OsStr::new("--format=csv,noheader,nounits"),
        ];
        parse_nvidia(&run(&program, &args, GPU_WAIT)?)
    }
}

/// The first executable file called `name` in the directories of `path`.
fn find_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|file| {
            file.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// What `program` writes on its standard output, when it ends well within `wait`; it is killed
/// otherwise.
fn run(program: &Path, args: &[&OsStr], wait: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return Some(out);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_micros(500));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// `MemTotal` and `MemAvailable` of `/proc/meminfo`, in megabytes.
fn parse_meminfo(text: &str) -> Option<Memory> {
    let kilobytes = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
    };
    Some(Memory::new(
        kilobytes("MemTotal")? / 1024,
        kilobytes("MemAvailable")? / 1024,
    ))
}

/// Total and free megabytes of the one filesystem line of `df -Pk`.
fn parse_df(text: &str) -> Option<(u64, u64)> {
    let fields: Vec<&str> = text.lines().nth(1)?.split_whitespace().collect();
    let kilobytes = |at: usize| fields.get(at)?.parse::<u64>().ok();
    Some((kilobytes(1)? / 1024, kilobytes(3)? / 1024))
}

/// The first card of `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader,nounits`.
fn parse_nvidia(text: &str) -> Option<Gpu> {
    let line = text.lines().find(|line| !line.trim().is_empty())?;
    let (name, memory) = line.rsplit_once(',')?;
    Some(Gpu::new(name.trim(), memory.trim().parse().ok()))
}

/// The first AMD card under `drm` (`/sys/class/drm`), with its VRAM.
fn amd_gpu(drm: &Path) -> Option<Gpu> {
    let mut cards: Vec<PathBuf> = std::fs::read_dir(drm)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("device"))
        .filter(|device| {
            std::fs::read_to_string(device.join("vendor"))
                .is_ok_and(|vendor| vendor.trim() == "0x1002")
        })
        .collect();
    cards.sort();
    let device = cards.into_iter().next()?;
    let bytes: u64 = std::fs::read_to_string(device.join("mem_info_vram_total"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let name = std::fs::read_to_string(device.join("product_name"))
        .map(|name| name.trim().to_owned())
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "AMD GPU".to_owned());
    Some(Gpu::new(name, Some(bytes / (1024 * 1024))))
}

/// The first token of `--version`'s output that starts with a digit: `2.43.0` out of
/// `git version 2.43.0`.
fn first_version(text: &str) -> Option<String> {
    text.lines()
        .next()?
        .split_whitespace()
        .find(|token| token.starts_with(|ch: char| ch.is_ascii_digit()))
        .map(|token| token.trim_end_matches(',').to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_gives_the_total_and_the_available_memory_in_megabytes() {
        let text = "MemTotal:       16384000 kB\nMemFree:         1000000 kB\n\
                    MemAvailable:    8192000 kB\nBuffers:           10 kB\n";
        let memory = parse_meminfo(text).unwrap();
        assert_eq!((memory.total_mb(), memory.available_mb()), (16_000, 8_000));
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn df_gives_the_total_and_the_free_megabytes() {
        let text = "Filesystem     1024-blocks      Used Available Capacity Mounted on\n\
                    /dev/nvme0n1p2   490000000 200000000 266240000      43% /home\n";
        assert_eq!(parse_df(text), Some((478_515, 260_000)));
        assert_eq!(parse_df("Filesystem\n"), None);
    }

    #[test]
    fn nvidia_smi_gives_the_name_and_the_vram_of_the_first_card() {
        let gpu = parse_nvidia("NVIDIA GeForce RTX 3060, 12288\nNVIDIA T4, 15360\n").unwrap();
        assert_eq!(
            (gpu.name(), gpu.vram_mb()),
            ("NVIDIA GeForce RTX 3060", Some(12_288))
        );
        assert_eq!(parse_nvidia("\n"), None);
        assert_eq!(parse_nvidia("Tesla, [N/A]").unwrap().vram_mb(), None);
    }

    #[test]
    fn an_amd_card_is_read_from_sysfs_and_another_vendor_is_not() {
        let drm = tempfile::tempdir().unwrap();
        let card = |name: &str, vendor: &str, vram: &str| {
            let device = drm.path().join(name).join("device");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::write(device.join("vendor"), format!("{vendor}\n")).unwrap();
            std::fs::write(device.join("mem_info_vram_total"), format!("{vram}\n")).unwrap();
        };
        card("card0", "0x10de", "1");
        card("card1", "0x1002", "17179869184");

        let gpu = amd_gpu(drm.path()).unwrap();

        assert_eq!((gpu.name(), gpu.vram_mb()), ("AMD GPU", Some(16_384)));
        assert_eq!(amd_gpu(&drm.path().join("none")), None);
    }

    #[test]
    fn the_version_is_the_first_token_that_starts_with_a_digit() {
        assert_eq!(
            first_version("git version 2.43.0\n").as_deref(),
            Some("2.43.0")
        );
        assert_eq!(first_version("bwrap 0.9.0").as_deref(), Some("0.9.0"));
        assert_eq!(
            first_version("Docker version 26.1.3, build b72abbb").as_deref(),
            Some("26.1.3")
        );
        assert_eq!(
            first_version("ollama version is 0.3.12").as_deref(),
            Some("0.3.12")
        );
        assert_eq!(first_version("no number here"), None);
    }

    #[test]
    fn a_tool_is_found_on_the_path_and_its_version_read() {
        let probe = Probe {
            data_dir: PathBuf::from("/nowhere"),
            path: std::ffi::OsString::from("/bin:/usr/bin"),
        };

        let sh = probe.tool("sh", Role::Optional);
        let absent = probe.tool("no-such-tool-for-tmrw", Role::Required);

        assert!(sh.is_installed());
        assert!(!absent.is_installed());
        assert_eq!(absent.role(), Role::Required);
    }

    #[test]
    fn a_file_that_is_not_executable_is_not_a_tool() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tool");
        std::fs::write(&file, "").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(find_in(dir.path().as_os_str(), "tool"), None);
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_in(dir.path().as_os_str(), "tool"), Some(file));
    }

    #[test]
    fn the_light_probe_reads_the_cores_and_the_memory_without_a_process() {
        let machine = Probe::new(Path::new("/nowhere")).light();

        assert!(machine.cpus() >= 1);
        assert!(machine.tools().is_empty());
        assert!(machine.disk().is_none());
        if let Some(memory) = machine.memory() {
            assert!(memory.total_mb() > 0);
        }
    }

    #[test]
    fn the_full_probe_lists_every_tool_and_finds_the_disk_within_the_budget() {
        let started = Instant::now();
        let machine = Probe::new(&std::env::temp_dir()).full();

        assert_eq!(machine.tools().len(), TOOLS.len());
        assert!(machine.tool("git").is_some());
        assert!(machine.disk().is_some_and(|disk| disk.total_mb() > 0));
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

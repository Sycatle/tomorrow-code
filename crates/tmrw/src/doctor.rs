//! `tmrw doctor`: the profile of the machine, what the settings that are `auto` come to on it, and
//! what is wrong. The exit code is 1 when something is.

use std::io::Write;
use std::path::Path;

use tmrw_config::{Dirs, Lang, Machine, Probe, Report, Tuning};

use crate::settings;

/// Reads the machine and tells it; returns the exit code.
pub fn run(cwd: &Path, dirs: &Dirs, lang: Lang, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let machine = Probe::new(dirs.data()).full();
    let tuning = settings::tuning_for(cwd, dirs.config(), &machine);
    tell(&machine, &tuning, lang, out, err)
}

/// Writes the report of `machine`; returns 1 when it shows problems.
pub fn tell(
    machine: &Machine,
    tuning: &Tuning,
    lang: Lang,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let report = Report::new(machine, tuning, lang);
    if let Err(error) = write!(out, "{}", report.render()) {
        let _ = writeln!(err, "Error: cannot write: {error}");
        return 1;
    }
    i32::from(!report.problems().is_empty())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tmrw_config::{Disk, Gpu, Memory, Role, Tool};

    use super::*;

    fn fake() -> Machine {
        Machine::new(
            12,
            Some(Memory::new(32_100, 20_000)),
            Some(Gpu::new("RTX 4070", Some(12_288))),
            Some(Disk::new(PathBuf::from("/srv/tmrw"), 1_000_000, 80_000)),
            vec![
                Tool::found("git", Role::Required, Some("2.45.1".into())),
                Tool::found("bwrap", Role::Required, Some("0.9.0".into())),
                Tool::missing("rg", Role::Optional),
                Tool::found("ollama", Role::Optional, Some("0.3.12".into())),
            ],
        )
    }

    #[test]
    fn a_healthy_machine_is_told_in_full_and_exits_zero() {
        let machine = fake();
        let tuning = Tuning::automatic(&machine);
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let code = tell(&machine, &tuning, Lang::En, &mut out, &mut err);

        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 0, "{text}");
        assert!(err.is_empty());
        let expected = "\
Detected machine
  CPU: 12 cores
  Memory: 31.3 GiB of which 19.5 GiB available
  GPU: RTX 4070, 12.0 GiB VRAM
  Data disk (/srv/tmrw): 78.1 GiB free of 976.6 GiB
  git: 2.45.1
  bwrap: 0.9.0
  rg: missing
  ollama: 0.3.12
Resolved values
  Concurrent subagents: 16
  Worker threads: 4
  Memory reserve: 3.1 GiB
  Recommended local model: qwen2.5-coder:7b
  Disk alert: 5.0 GiB
";
        assert_eq!(text, expected);
    }

    #[test]
    fn a_missing_sandbox_and_a_full_disk_are_problems_and_exit_one() {
        let machine = Machine::new(
            4,
            Some(Memory::new(8_000, 6_000)),
            None,
            Some(Disk::new(PathBuf::from("/srv/tmrw"), 100_000, 200)),
            vec![
                Tool::found("git", Role::Required, None),
                Tool::missing("bwrap", Role::Required),
            ],
        );
        let tuning = Tuning::automatic(&machine);
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let code = tell(&machine, &tuning, Lang::Fr, &mut out, &mut err);

        let text = String::from_utf8(out).unwrap();
        assert_eq!(code, 1);
        let problems = text.split("Problèmes\n").nth(1).expect("a section");
        assert!(problems.contains("bwrap est introuvable"), "{problems}");
        assert!(problems.contains("Disque presque plein : 200 Mo libres"));
        assert!(text.contains("git: présent"), "{text}");
    }
}

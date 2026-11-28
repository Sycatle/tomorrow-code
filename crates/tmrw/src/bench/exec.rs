use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub struct Output {
    pub success: bool,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub wall: Duration,
}

/// Runs `command` in `cwd` and waits for it, killing its whole process group after `timeout`.
/// `stdin` is written then closed. A command that cannot start is an `Err`.
pub fn run(
    mut command: Command,
    cwd: &Path,
    stdin: Option<&str>,
    timeout: Duration,
) -> Result<Output, String> {
    let started = Instant::now();
    let mut child = command
        .current_dir(cwd)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A group of its own, so a timeout also reaches the grandchildren (npm, vitest, cargo).
        .process_group(0)
        .spawn()
        .map_err(|error| format!("cannot start {:?}: {error}", command.get_program()))?;
    let pid = child.id();

    let input = stdin.map(str::to_owned).zip(child.stdin.take());
    let writer = thread::spawn(move || {
        if let Some((text, mut pipe)) = input {
            // The child may exit without reading its input.
            let _ = pipe.write_all(text.as_bytes());
        }
    });
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    let out = thread::spawn(move || read_all(&mut stdout));
    let err = thread::spawn(move || read_all(&mut stderr));

    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                timed_out = true;
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    // Also after a normal exit: a lingering worker would keep the pipes open.
    kill_group(pid);
    let wall = started.elapsed();
    let _ = child.wait();
    let _ = writer.join();
    Ok(Output {
        success: status.is_some_and(|status| status.success()),
        timed_out,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
        wall,
    })
}

fn read_all(pipe: &mut impl Read) -> String {
    let mut bytes = Vec::new();
    let _ = pipe.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// `bash -c <script>`.
pub fn bash(script: &str) -> Command {
    let mut command = Command::new("bash");
    command.args(["-c", script]);
    command
}

/// `git <args>`, never prompting for credentials.
pub fn git(args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.args(args).env("GIT_TERMINAL_PROMPT", "0");
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_output_and_feeds_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let output = run(
            bash("cat; echo err >&2"),
            dir.path(),
            Some("hi"),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(output.success);
        assert_eq!(output.stdout, "hi");
        assert_eq!(output.stderr, "err\n");
    }

    #[test]
    fn a_timeout_kills_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let output = run(
            bash("sleep 30 & sleep 30"),
            dir.path(),
            None,
            Duration::from_millis(200),
        )
        .unwrap();
        assert!(output.timed_out);
        assert!(!output.success);
        assert!(output.wall < Duration::from_secs(10));
    }
}

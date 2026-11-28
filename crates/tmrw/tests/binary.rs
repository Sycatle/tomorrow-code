use std::process::{Command, Output, Stdio};

fn tmrw(args: &[&str]) -> Output {
    let data = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_tmrw"))
        .args(args)
        .env("XDG_DATA_HOME", data.path())
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn an_unknown_option_exits_one_like_claude() {
    let output = tmrw(&["-p", "x", "--no-such-option"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--no-such-option"));
}

#[test]
fn a_bad_output_format_exits_one() {
    assert_eq!(
        tmrw(&["-p", "x", "--output-format", "xml"]).status.code(),
        Some(1)
    );
}

#[test]
fn stream_json_without_verbose_exits_one_before_any_network_call() {
    let output = tmrw(&["-p", "x", "--output-format", "stream-json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "Error: When using --print, --output-format=stream-json requires --verbose\n"
    );
}

#[test]
fn print_without_any_prompt_exits_one() {
    let output = tmrw(&["-p"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Input must be provided"));
}

#[test]
fn help_and_version_exit_zero() {
    assert_eq!(tmrw(&["--help"]).status.code(), Some(0));
    assert_eq!(tmrw(&["--version"]).status.code(), Some(0));
}

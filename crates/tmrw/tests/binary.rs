use std::process::{Command, Output, Stdio};

fn tmrw(args: &[&str]) -> Output {
    let data = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_tmrw"))
        .args(args)
        .env("XDG_DATA_HOME", data.path())
        .env("XDG_STATE_HOME", data.path())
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

#[test]
fn doctor_runs_to_its_end_without_panicking() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tmrw"))
        .arg("doctor")
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env_remove("CLAUDE_CONFIG_DIR")
        .current_dir(home.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert!(matches!(output.status.code(), Some(0 | 1)), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Worktrees"));
}

fn tmrw_mcp(home: &std::path::Path, cwd: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tmrw"))
        .arg("mcp")
        .args(args)
        .env("HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn mcp_add_get_list_and_remove_share_the_files_of_claude_code() {
    let dir = tempfile::tempdir().unwrap();
    let (home, cwd) = (dir.path().join("home"), dir.path().join("work"));
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&cwd).unwrap();
    let run = |args: &[&str]| {
        let output = tmrw_mcp(&home, &cwd, args);
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };

    let added = run(&[
        "add",
        "-s",
        "project",
        "-e",
        "A=1",
        "db",
        "--",
        "/nonexistent/db",
        "--flag",
        "x",
    ]);
    assert_eq!(added.0, Some(0), "{added:?}");
    let file = std::fs::read_to_string(cwd.join(".mcp.json")).unwrap();
    let file = serde_json::from_str::<serde_json::Value>(&file).unwrap();
    assert_eq!(
        file["mcpServers"]["db"],
        serde_json::json!({
            "type": "stdio",
            "command": "/nonexistent/db",
            "args": ["--flag", "x"],
            "env": { "A": "1" },
        })
    );

    let web = run(&[
        "add",
        "--transport",
        "http",
        "-H",
        "X-Key: 1",
        "web",
        "https://example.test/mcp",
    ]);
    assert_eq!(web.0, Some(0), "{web:?}");
    assert!(home.join(".claude.json").exists());

    let list = run(&["list"]);
    assert_eq!(list.0, Some(0), "{list:?}");
    assert!(
        list.1
            .contains("db: /nonexistent/db --flag x - ✗ Failed to connect"),
        "{}",
        list.1
    );
    assert!(
        list.1.contains("web: https://example.test/mcp (HTTP)"),
        "{}",
        list.1
    );

    let get = run(&["get", "db"]);
    assert!(
        get.1
            .contains("Scope: Project config (shared via .mcp.json)"),
        "{}",
        get.1
    );

    assert_eq!(run(&["remove", "db"]).0, Some(0));
    assert_eq!(run(&["remove", "db"]).0, Some(1));
    assert_eq!(
        run(&["add-json", "j", "{\"command\":\"x\"}", "-s", "user"]).0,
        Some(0)
    );
}

use std::path::PathBuf;

use serde_json::{Value, json};
use tmrw_tools::ToolRegistry;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/repo")
}

async fn run(name: &str, input: Value) -> Result<String, String> {
    let registry = ToolRegistry::core(fixture());
    registry
        .get(name)
        .expect("tool is registered")
        .call(input)
        .await
}

fn lines(output: &str) -> Vec<&str> {
    output.lines().collect()
}

#[test]
fn shared_specs_are_built_once_and_follow_the_tools() {
    let mut registry = ToolRegistry::core(fixture());
    let first = registry.shared_specs();
    assert!(tmrw_provider::ToolSpecs::ptr_eq(
        &first,
        &registry.shared_specs()
    ));
    assert_eq!(first.len(), 4);

    registry.retain(|name| name != "Grep");
    let names = |specs: &[tmrw_provider::ToolSpec]| {
        specs
            .iter()
            .map(|spec| spec.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&registry.shared_specs()), ["Read", "Glob", "Bash"]);

    // Specs of other tools are not adopted; those of the same tools are, without a rebuild.
    registry.adopt_specs(first.clone());
    assert_eq!(names(&registry.shared_specs()), ["Read", "Glob", "Bash"]);
    let mut same = ToolRegistry::core(fixture());
    same.adopt_specs(first.clone());
    assert!(tmrw_provider::ToolSpecs::ptr_eq(
        &first,
        &same.shared_specs()
    ));
}

#[test]
fn registry_exposes_claude_code_names_and_schemas() {
    let specs = ToolRegistry::core(fixture()).specs();
    let names = specs
        .iter()
        .map(|spec| spec.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Read", "Grep", "Glob", "Bash"]);

    let required = |name: &str| {
        let spec = specs.iter().find(|spec| spec.name == name).unwrap();
        (
            spec.input_schema["required"].clone(),
            spec.input_schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
        )
    };
    assert_eq!(required("Read").0, json!(["file_path"]));
    assert_eq!(required("Glob").0, json!(["pattern"]));
    assert_eq!(required("Bash").0, json!(["command"]));
    let (grep_required, grep_properties) = required("Grep");
    assert_eq!(grep_required, json!(["pattern"]));
    for key in [
        "pattern",
        "path",
        "glob",
        "type",
        "output_mode",
        "-i",
        "-n",
        "-A",
        "-B",
        "-C",
        "multiline",
        "head_limit",
        "context",
        "offset",
        "-o",
    ] {
        assert!(grep_properties.iter().any(|p| p == key), "Grep lacks {key}");
    }
    let bash_properties = required("Bash").1;
    for key in ["command", "timeout", "description"] {
        assert!(bash_properties.iter().any(|p| p == key), "Bash lacks {key}");
    }
}

#[tokio::test]
async fn read_numbers_lines_like_cat_n() {
    let path = fixture().join("src/util.rs");
    let out = run("Read", json!({ "file_path": path })).await.unwrap();
    assert_eq!(lines(&out)[0], "     1\tpub fn greet(name: &str) {");
    assert_eq!(lines(&out)[1], "     2\t    // TODO: localise the greeting");
    assert_eq!(lines(&out).len(), 8);
}

#[tokio::test]
async fn read_honors_offset_and_limit() {
    let path = fixture().join("data.txt");
    let out = run(
        "Read",
        json!({ "file_path": path, "offset": 4, "limit": 2 }),
    )
    .await
    .unwrap();
    assert_eq!(
        lines(&out),
        [
            "     4\tline 4",
            "     5\tline 5",
            "",
            "(Showing lines 4-5 of 10. Use offset and limit to read more.)"
        ]
    );
}

#[tokio::test]
async fn read_rejects_relative_missing_and_out_of_range() {
    let relative = run("Read", json!({ "file_path": "src/main.rs" })).await;
    assert!(relative.unwrap_err().contains("absolute"));

    let missing = run("Read", json!({ "file_path": fixture().join("nope.txt") })).await;
    assert!(missing.unwrap_err().contains("Cannot read"));

    let past = run(
        "Read",
        json!({ "file_path": fixture().join("data.txt"), "offset": 50 }),
    )
    .await;
    assert!(past.unwrap_err().contains("past the end"));
}

#[tokio::test]
async fn invalid_input_is_an_error_result() {
    let err = run("Read", json!({ "offset": 1 })).await.unwrap_err();
    assert!(err.starts_with("Invalid input for Read"), "{err}");
}

#[tokio::test]
async fn grep_lists_files_and_respects_gitignore() {
    let out = run("Grep", json!({ "pattern": "Hello" })).await.unwrap();
    let mut found = lines(&out);
    found.sort();
    assert_eq!(found, ["README.md", "src/util.rs"]);
}

#[tokio::test]
async fn grep_content_has_line_numbers_and_context() {
    let out = run(
        "Grep",
        json!({ "pattern": "TODO", "output_mode": "content", "-C": 1 }),
    )
    .await
    .unwrap();
    assert_eq!(
        lines(&out),
        [
            "src/util.rs-1-pub fn greet(name: &str) {",
            "src/util.rs:2:    // TODO: localise the greeting",
            "src/util.rs-3-    println!(\"Hello, {name}!\");",
        ]
    );

    let plain = run(
        "Grep",
        json!({ "pattern": "TODO", "output_mode": "content", "-n": false }),
    )
    .await
    .unwrap();
    assert_eq!(plain, "src/util.rs:    // TODO: localise the greeting");
}

#[tokio::test]
async fn grep_counts_case_insensitively_with_glob_and_type() {
    let counted = run(
        "Grep",
        json!({ "pattern": "HELLO", "-i": true, "output_mode": "count", "glob": "*.rs" }),
    )
    .await
    .unwrap();
    assert_eq!(counted, "src/main.rs:1\nsrc/util.rs:1");

    let typed = run("Grep", json!({ "pattern": "Hello", "type": "md" }))
        .await
        .unwrap();
    assert_eq!(typed, "README.md");
}

#[tokio::test]
async fn grep_multiline_spans_lines() {
    let out = run(
        "Grep",
        json!({
            "pattern": "struct Config \\{.*retries",
            "multiline": true,
            "output_mode": "content",
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        lines(&out),
        [
            "src/config.rs:1:struct Config {",
            "src/config.rs:2:    name: String,",
            "src/config.rs:3:    retries: u32,",
        ]
    );
}

#[tokio::test]
async fn grep_head_limit_and_no_match() {
    let limited = run(
        "Grep",
        json!({ "pattern": "e", "output_mode": "content", "head_limit": 2, "path": "src" }),
    )
    .await
    .unwrap();
    assert!(limited.contains("(Showing results 1-2 of "), "{limited}");

    let none = run("Grep", json!({ "pattern": "zzz-not-there" }))
        .await
        .unwrap();
    assert_eq!(none, "No matches found");

    let bad = run("Grep", json!({ "pattern": "(" })).await.unwrap_err();
    assert!(bad.starts_with("Invalid regex"), "{bad}");
}

#[tokio::test]
async fn glob_matches_at_any_depth_and_lists_ignored_and_hidden_files() {
    let out = run("Glob", json!({ "pattern": "*.rs" })).await.unwrap();
    let mut found = lines(&out);
    found.sort();
    assert_eq!(found, ["src/config.rs", "src/main.rs", "src/util.rs"]);

    let nested = run("Glob", json!({ "pattern": "src/*.rs", "path": "." }))
        .await
        .unwrap();
    assert_eq!(lines(&nested).len(), 3);
    assert!(
        lines(&nested).iter().all(|path| path.starts_with("src/")),
        "{nested}"
    );

    // As Claude Code's: ignore files are not read and dotfiles are listed.
    let mut all = lines(&run("Glob", json!({ "pattern": "**/*" })).await.unwrap())
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    all.sort();
    assert_eq!(
        all,
        [
            ".github/ci.yml",
            ".gitignore",
            "README.md",
            "build/out.txt",
            "data.txt",
            "ignored.log",
            "src/config.rs",
            "src/main.rs",
            "src/util.rs"
        ]
    );
}

#[tokio::test]
async fn glob_reads_ignore_files_and_skips_dotfiles_when_told_to() {
    let vars = [
        ("CLAUDE_CODE_GLOB_NO_IGNORE", "false"),
        ("CLAUDE_CODE_GLOB_HIDDEN", "false"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .into();
    let glob = tmrw_tools::Glob::from_vars(fixture(), &vars);
    let out = tmrw_tools::Tool::call(&glob, json!({ "pattern": "**/*" }))
        .await
        .unwrap();
    let mut all = lines(&out);
    all.sort();
    assert_eq!(
        all,
        [
            "README.md",
            "data.txt",
            "src/config.rs",
            "src/main.rs",
            "src/util.rs"
        ]
    );
}

#[tokio::test]
async fn glob_sorts_by_modification_time_oldest_first() {
    let touch = |name: &str, secs: u64| {
        let file = std::fs::File::options()
            .write(true)
            .open(fixture().join(name))
            .unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    };
    touch("src/main.rs", 1_000_000);
    touch("src/util.rs", 3_000_000);
    touch("src/config.rs", 2_000_000);
    let out = run("Glob", json!({ "pattern": "src/*.rs" })).await.unwrap();
    assert_eq!(lines(&out), ["src/main.rs", "src/config.rs", "src/util.rs"]);
}

#[tokio::test]
async fn glob_without_match() {
    let out = run("Glob", json!({ "pattern": "*.nothing" }))
        .await
        .unwrap();
    assert_eq!(out, "No files found");
}

#[tokio::test]
async fn bash_runs_in_the_session_directory_and_merges_stderr() {
    let out = run(
        "Bash",
        json!({ "command": "pwd; echo out; echo err >&2; echo again" }),
    )
    .await
    .unwrap();
    assert_eq!(
        lines(&out),
        [fixture().to_str().unwrap(), "out", "err", "again"]
    );
}

#[tokio::test]
async fn bash_reports_failures_with_their_output() {
    let err = run("Bash", json!({ "command": "echo boom; exit 3" }))
        .await
        .unwrap_err();
    assert_eq!(err, "Exit code 3\nboom\n");
}

#[tokio::test]
async fn bash_strips_ansi_escapes() {
    let out = run(
        "Bash",
        json!({ "command": "printf '\\033[31mred\\033[0m \\033[1;32mgreen\\033[0m\\n'" }),
    )
    .await
    .unwrap();
    assert_eq!(out, "red green\n");
}

#[tokio::test]
async fn bash_spills_long_output_to_a_file_with_an_actionable_hint() {
    let out = run(
        "Bash",
        json!({ "command": "head -c 40000 /dev/zero | tr '\\0' 'a'" }),
    )
    .await
    .unwrap();
    assert!(
        out.contains("Output is 40000 characters, over the 30000 limit")
            && out.contains("Read it with Read (offset and limit)"),
        "{out}"
    );
    assert!(out.chars().count() < 7_000);
    assert!(out.starts_with("aaaa") && out.ends_with("aaaa"));

    let exact = run(
        "Bash",
        json!({ "command": "head -c 30000 /dev/zero | tr '\\0' 'a'" }),
    )
    .await
    .unwrap();
    assert_eq!(exact.len(), 30_000);
}

#[tokio::test]
async fn bash_times_out_and_kills_the_command() {
    let err = run("Bash", json!({ "command": "sleep 30", "timeout": 200 }))
        .await
        .unwrap_err();
    assert!(err.contains("timed out after 200 ms"), "{err}");
}

/// What the command started dies with it, whether it timed out or the call was cancelled.
#[tokio::test]
async fn bash_leaves_no_orphan_after_a_timeout_or_a_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    // The timeout leaves the loop seconds to start on a loaded machine; the cancellation waits
    // for the loop, however long it takes.
    for (name, timeout, cancel) in [("timed", 3_000, false), ("cancelled", 60_000, true)] {
        let marker = dir.path().join(name);
        let command = format!(
            "(while true; do touch {m}; sleep 0.05; done) & sleep 60",
            m = marker.display()
        );
        let call = tokio::spawn(run(
            "Bash",
            json!({ "command": command, "timeout": timeout }),
        ));
        if cancel {
            while !marker.exists() {
                assert!(!call.is_finished(), "the call ended before its loop ran");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            call.abort();
            assert!(
                call.await.unwrap_err().is_cancelled(),
                "the call was still running"
            );
        } else {
            assert!(call.await.unwrap().unwrap_err().contains("timed out"));
        }
        assert!(marker.exists(), "{name}: the loop ran");
        std::fs::remove_file(&marker).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!marker.exists(), "{name}: a child outlived the command");
    }
}

/// A project with a `sub` directory, and a Bash that runs in it.
fn project() -> (tempfile::TempDir, tmrw_tools::Bash) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    let bash = tmrw_tools::Bash::new(dir.path().to_path_buf());
    (dir, bash)
}

async fn bash(tool: &tmrw_tools::Bash, command: &str) -> Result<String, String> {
    use tmrw_tools::Tool;
    tool.call(json!({ "command": command })).await
}

#[tokio::test]
async fn bash_keeps_the_directory_a_command_moved_to_and_says_so() {
    let (dir, tool) = project();
    let root = dir.path().canonicalize().unwrap();
    let out = bash(&tool, "cd sub").await.unwrap();
    assert!(
        out.contains(&format!(
            "# Environment update - Primary working directory: {} (was {})",
            root.join("sub").display(),
            dir.path().display()
        )),
        "{out}"
    );
    let out = bash(&tool, "pwd -P").await.unwrap();
    assert_eq!(out.trim(), root.join("sub").to_str().unwrap());

    // A failed command does not move the session, as in Claude Code.
    let err = bash(&tool, "cd .. && false").await.unwrap_err();
    assert!(err.starts_with("Exit code 1"), "{err}");
    assert_eq!(
        bash(&tool, "pwd -P").await.unwrap().trim(),
        root.join("sub").to_str().unwrap()
    );
}

#[tokio::test]
async fn bash_goes_back_to_the_project_after_a_cd_out_of_it_or_into_a_removed_directory() {
    let (dir, tool) = project();
    let out = bash(&tool, "cd /").await.unwrap();
    assert!(out.contains("Shell cwd was reset to"), "{out}");
    let root = dir.path().canonicalize().unwrap();
    assert_eq!(
        bash(&tool, "pwd -P").await.unwrap().trim(),
        root.to_str().unwrap()
    );

    let home = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(home.path(), dir.path().join("home")).unwrap();
    let out = bash(&tool, "cd home").await.unwrap();
    assert!(
        out.contains("Shell cwd was reset to"),
        "a link out of the project: {out}"
    );

    bash(&tool, "cd sub").await.unwrap();
    std::fs::remove_dir(dir.path().join("sub")).unwrap();
    let out = bash(&tool, "pwd -P").await.unwrap();
    assert!(out.starts_with(root.to_str().unwrap()), "{out}");
    assert!(out.contains("Shell cwd was reset to"), "{out}");
}

#[tokio::test]
async fn bash_sources_the_env_file_before_each_command() {
    let (dir, tool) = project();
    let file = dir.path().join("env.sh");
    std::fs::write(&file, "export GREETING=hello\n").unwrap();
    let tool = tool.with_env_file(file);
    assert_eq!(bash(&tool, "echo $GREETING").await.unwrap(), "hello\n");
}

#[tokio::test]
async fn bash_takes_a_larger_output_limit() {
    let (_dir, tool) = project();
    let tool = tool.with_max_output_chars(50_000);
    let out = bash(&tool, "head -c 40000 /dev/zero | tr '\\0' 'a'")
        .await
        .unwrap();
    assert_eq!(out.len(), 40_000);
    use tmrw_tools::Tool;
    assert!(tool.spec().description.contains("beyond 50000 characters"));
}

#[tokio::test]
async fn bash_stops_a_command_whose_output_file_passes_the_cap() {
    let (_dir, tool) = project();
    let tool = tool.with_max_file_bytes(64 * 1024);
    let err = bash(&tool, "yes abcdefgh | head -c 5000000; sleep 30")
        .await
        .unwrap_err();
    assert!(err.contains("reached the limit"), "{err}");
}

#[tokio::test]
async fn grep_takes_context_over_c_and_both_over_a_and_b() {
    let out = run(
        "Grep",
        json!({ "pattern": "TODO", "output_mode": "content", "context": 1, "-C": 0, "-A": 2 }),
    )
    .await
    .unwrap();
    assert_eq!(lines(&out).len(), 3, "{out}");
    let out = run(
        "Grep",
        json!({ "pattern": "TODO", "output_mode": "content", "-C": 0, "-B": 1 }),
    )
    .await
    .unwrap();
    assert_eq!(
        lines(&out),
        ["src/util.rs:2:    // TODO: localise the greeting"]
    );
}

#[tokio::test]
async fn grep_pages_with_offset_and_prints_only_the_matches_with_o() {
    let all = run("Grep", json!({ "pattern": "e", "path": "src" }))
        .await
        .unwrap();
    let skipped = run(
        "Grep",
        json!({ "pattern": "e", "path": "src", "offset": 1 }),
    )
    .await
    .unwrap();
    assert_eq!(lines(&skipped), lines(&all)[1..]);
    let past = run(
        "Grep",
        json!({ "pattern": "e", "path": "src", "offset": 99 }),
    )
    .await
    .unwrap();
    assert!(past.starts_with("No results past offset 99"), "{past}");

    let only = run(
        "Grep",
        json!({ "pattern": "Hel+o|Good\\w+", "output_mode": "content", "-o": true, "path": "src/util.rs" }),
    )
    .await
    .unwrap();
    assert_eq!(
        lines(&only),
        ["src/util.rs:3:Hello", "src/util.rs:7:Goodbye"]
    );
}

#[tokio::test]
async fn grep_omits_a_line_longer_than_500_characters() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("min.js"),
        format!("{}needle\n", "x".repeat(900)),
    )
    .unwrap();
    let out = ToolRegistry::core(dir.path())
        .get("Grep")
        .unwrap()
        .call(json!({ "pattern": "needle", "output_mode": "content" }))
        .await
        .unwrap();
    assert_eq!(out, "min.js:1:[Omitted long line with 1 matches]");
}

/// The registry tells its file tools when the context is edited: a read the model may no longer
/// see does not answer "unchanged" (#187).
#[tokio::test]
async fn a_registry_whose_context_is_edited_reads_a_file_whole_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "alpha\n").unwrap();
    let registry = ToolRegistry::core(dir.path());
    let read = registry.get("Read").unwrap();
    let input = json!({ "file_path": path });

    read.call(input.clone()).await.unwrap();
    assert!(
        read.call(input.clone())
            .await
            .unwrap()
            .contains("unchanged")
    );
    registry.context_edited();
    assert_eq!(read.call(input).await.unwrap(), "     1\talpha");
}

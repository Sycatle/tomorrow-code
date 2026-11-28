//! End to end on a throwaway git repository and fake harnesses: shell scripts that print the
//! stream-json of the real ones. No network.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use clap::Parser;

use super::*;

#[derive(Parser)]
struct Wrapper {
    #[command(flatten)]
    args: Args,
}

fn args(list: &[&str]) -> Args {
    Wrapper::parse_from(["bench"].into_iter().chain(list.iter().copied())).args
}

fn sh(dir: &Path, script: &str) {
    let status = std::process::Command::new("bash")
        .args(["-ec", script])
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .status()
        .unwrap();
    assert!(status.success(), "{script}");
}

fn executable(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/bash\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A harness that logs each run to `log`, then edits `src.txt` to `fix` and prints a result.
fn fake_harness(path: &Path, log: &Path, fix: &str, input_tokens: u64) {
    executable(
        path,
        &format!(
            r#"if [ "$1" = --version ]; then echo "9.9.9 (Fake)"; exit 0; fi
cat > /dev/null
echo run >> {log}
echo {fix} > src.txt
echo '{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"t1","name":"Read","input":{{"file_path":"src.txt"}}}}]}}}}'
echo '{{"type":"user","message":{{"content":[{{"type":"tool_result","tool_use_id":"t1","content":"no","is_error":true}}]}}}}'
echo '{{"type":"result","is_error":false,"num_turns":2,"total_cost_usd":0.25,"usage":{{"input_tokens":{input_tokens},"output_tokens":5,"cache_read_input_tokens":80,"cache_creation_input_tokens":10}}}}'"#,
            log = log.display()
        ),
    );
}

struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        sh(
            &repo,
            r#"git init -q -b main .
echo broken > src.txt
git add . && git commit -qm parent
mkdir tests
echo fixed > src.txt
printf 'grep -q fixed src.txt && echo "the fix works"\n' > tests/check.sh
git add . && git commit -qm reference"#,
        );
        let sha = |rev: &str| {
            let output = std::process::Command::new("git")
                .args(["rev-parse", rev])
                .current_dir(&repo)
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let task = |id: &str, kind: &str, validated: bool| {
            serde_json::json!({
                "id": id, "repo": repo, "parent": sha("HEAD~1"), "reference": sha("HEAD"),
                "statement": "Fix src.txt", "oracle": "bash tests/check.sh",
                "setup": "touch setup-ran", "tests": ["the fix works"], "kind": kind,
                "language": "ts", "size": "S", "validated": validated,
            })
            .to_string()
        };
        let corpus = [
            task("t-bug", "bug", true),
            task("t-feature", "feature", true),
            task("t-draft", "bug", false),
        ];
        std::fs::write(root.path().join("corpus.jsonl"), corpus.join("\n")).unwrap();
        Self { root }
    }

    fn path(&self, name: &str) -> String {
        self.root.path().join(name).to_string_lossy().into_owned()
    }

    fn args(&self, extra: &[&str]) -> Args {
        let base = [
            "--no-perf",
            "--corpus",
            &self.path("corpus.jsonl"),
            "--cache-dir",
            &self.path("cache"),
            "--workspace",
            &self.path("none"),
            "--tmrw-bin",
            &self.path("tmrw"),
            "--claude-bin",
            &self.path("claude"),
        ];
        args(&base.iter().chain(extra).copied().collect::<Vec<_>>())
    }

    fn count(&self, log: &str) -> usize {
        std::fs::read_to_string(self.root.path().join(log)).map_or(0, |text| text.lines().count())
    }
}

#[test]
fn runs_both_harnesses_judges_by_the_oracle_and_caches_claude_by_version() {
    let fixture = Fixture::new();
    // claude fixes the code, tmrw does not.
    fake_harness(
        &fixture.root.path().join("claude"),
        &fixture.root.path().join("claude.log"),
        "fixed",
        10,
    );
    fake_harness(
        &fixture.root.path().join("tmrw"),
        &fixture.root.path().join("tmrw.log"),
        "still-broken",
        10,
    );

    let first = collect(&fixture.args(&["--tasks", "t-bug"])).unwrap();
    assert_eq!(first.claude_version.as_deref(), Some("9.9.9 (Fake)"));
    let [tmrw, claude] = first.runs.as_slice() else {
        panic!("{:?}", first.runs)
    };
    assert_eq!(
        (tmrw.harness, claude.harness),
        (Harness::Tmrw, Harness::Claude)
    );
    assert_eq!((tmrw.passed, claude.passed), (false, true));
    assert_eq!((&tmrw.error, &claude.error), (&None, &None));
    let metrics = claude.metrics.as_ref().unwrap();
    assert_eq!(
        (
            metrics.input_tokens,
            metrics.output_tokens,
            metrics.cache_read_tokens,
            metrics.cache_write_tokens
        ),
        (10, 5, 80, 10)
    );
    assert_eq!(
        (
            metrics.cost_usd,
            metrics.tool_errors,
            metrics.cache_hit_rate()
        ),
        (0.25, 1, Some(0.8))
    );
    assert!(!claude.cached);
    let rendered = report::render(&first);
    assert!(
        rendered.contains("t-bug") && rendered.contains("FAIL") && rendered.contains("80%"),
        "{rendered}"
    );

    // Same claude version: its result comes from the cache, tmrw runs again.
    let second = collect(&fixture.args(&["--tasks", "t-bug"])).unwrap();
    assert!(second.runs[1].cached && !second.runs[0].cached);
    assert!(second.runs[1].passed);
    assert_eq!(
        (fixture.count("claude.log"), fixture.count("tmrw.log")),
        (1, 2)
    );
    assert!(report::render(&second).contains("claude (cache)"));

    // A new version, or --refresh, runs it again.
    fake_harness(
        &fixture.root.path().join("claude"),
        &fixture.root.path().join("claude.log"),
        "fixed",
        10,
    );
    collect(&fixture.args(&["--tasks", "t-bug", "--harness", "claude", "--refresh"])).unwrap();
    assert_eq!(fixture.count("claude.log"), 2);
    let script = std::fs::read_to_string(fixture.root.path().join("claude"))
        .unwrap()
        .replace("9.9.9", "10.0.0");
    executable(
        &fixture.root.path().join("claude"),
        script.trim_start_matches("#!/bin/bash\n"),
    );
    let third = collect(&fixture.args(&["--tasks", "t-bug", "--harness", "claude"])).unwrap();
    assert!(!third.runs[0].cached);
    assert_eq!(fixture.count("claude.log"), 3);
}

#[test]
fn filters_select_tasks_and_skip_unvalidated_ones() {
    let fixture = Fixture::new();
    fake_harness(
        &fixture.root.path().join("claude"),
        &fixture.root.path().join("claude.log"),
        "fixed",
        1,
    );
    let ids = |report: &Report| {
        report
            .runs
            .iter()
            .map(|run| run.task.clone())
            .collect::<Vec<_>>()
    };

    let by_tag = collect(&fixture.args(&["--harness", "claude", "--tag", "feature"])).unwrap();
    assert_eq!(ids(&by_tag), ["t-feature"]);

    let all = collect(&fixture.args(&["--harness", "claude"])).unwrap();
    assert_eq!(ids(&all), ["t-bug", "t-feature"]);
    assert_eq!(all.skipped_unvalidated, ["t-draft"]);
    assert!(report::render(&all).contains("t-draft"));

    let draft = collect(&fixture.args(&[
        "--harness",
        "claude",
        "--tasks",
        "t-draft",
        "--include-unvalidated",
    ]))
    .unwrap();
    assert_eq!(ids(&draft), ["t-draft"]);

    assert!(collect(&fixture.args(&["--harness", "claude", "--tag", "rust"])).is_err());
    assert!(collect(&fixture.args(&["--tasks", "nope"])).is_err());
}

#[test]
fn a_harness_that_prints_no_result_is_an_error_not_a_failure_and_is_not_cached() {
    let fixture = Fixture::new();
    executable(
        &fixture.root.path().join("claude"),
        r#"if [ "$1" = --version ]; then echo 1.0.0; exit 0; fi
cat > /dev/null; echo "boom" >&2; exit 1"#,
    );
    let report = collect(&fixture.args(&["--harness", "claude", "--tasks", "t-bug"])).unwrap();
    let run = &report.runs[0];
    assert!(run.metrics.is_none() && !run.passed);
    assert!(
        run.error
            .as_ref()
            .is_some_and(|error| error.contains("boom"))
    );
    assert!(report::render(&report).contains("ERROR"));
    let again = collect(&fixture.args(&["--harness", "claude", "--tasks", "t-bug"])).unwrap();
    assert!(!again.runs[0].cached);
}

#[test]
fn perf_is_measured_and_overruns_are_flagged_without_failing() {
    let fixture = Fixture::new();
    fake_harness(
        &fixture.root.path().join("claude"),
        &fixture.root.path().join("claude.log"),
        "fixed",
        1,
    );
    // Tens of MiB of resident memory, built with builtins only so the process never sleeps
    // before it waits for its first input.
    executable(
        &fixture.root.path().join("tmrw"),
        "x=x; for i in {1..24}; do x=$x$x; done; cat > /dev/null",
    );
    let mut args = fixture.args(&[
        "--harness",
        "claude",
        "--tasks",
        "t-bug",
        "--perf-runs",
        "2",
    ]);
    args.no_perf = false;
    let report = collect(&args).unwrap();
    let perf = report.perf.as_ref().expect("measured");
    assert!(perf.rss_over_target(), "{perf:?}");
    let rendered = report::render(&report);
    assert!(rendered.contains("OVER TARGET"), "{rendered}");
}

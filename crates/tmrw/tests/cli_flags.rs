//! The session flags of Claude Code and Codex in `tmrw -p`: which tools the model is shown, the
//! model aliases, the permission modes they come to, and the ways to resume.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use clap::Parser;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::Value;
use tmrw::cli::{Cli, Command};
use tmrw::headless::{Env, run_cli as run};
use tmrw_provider::{
    CacheMode, Capabilities, ContentBlock, Message, Provider, ProviderError, Request, Role,
    StopReason, StreamEvent, Usage,
};

/// Answers every request with the same text and keeps the requests.
#[derive(Default)]
struct Echo {
    requests: Mutex<Vec<Request>>,
}

impl Provider for Echo {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.requests.lock().unwrap().push(request);
        futures::stream::iter([Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text("ok")],
            },
            usage: Usage::default(),
            stop_reason: StopReason::EndTurn,
        })])
        .boxed()
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            cache: CacheMode::Breakpoints,
            deferred_tools: true,
            server_tools: true,
            ..Capabilities::default()
        }
    }
}

struct Outcome {
    code: i32,
    err: String,
    /// The `system/init` line, with `--output-format stream-json`.
    init: Option<Value>,
}

struct Project {
    dir: tempfile::TempDir,
    provider: Arc<Echo>,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        Self {
            dir,
            provider: Arc::default(),
        }
    }

    /// Runs `tmrw <args>`; a subcommand that stands for a session is folded in, as `main` does.
    async fn run(&self, args: &[&str]) -> Outcome {
        let mut cli = Cli::try_parse_from(std::iter::once("tmrw").chain(args.iter().copied()))
            .expect("the test arguments parse");
        let cli = match cli.command.take() {
            Some(Command::Exec(exec)) => cli.exec(exec),
            Some(Command::Resume(resume)) => cli.resume_with(resume),
            _ => cli,
        };
        assert!(cli.print, "{args:?} runs headless");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let env = Env {
            cwd: self.dir.path().join("work"),
            journal: self.dir.path().join("data/journal.db"),
            stdin: None,
            vars: HashMap::from([(
                "HOME".to_owned(),
                self.dir.path().join("home").display().to_string(),
            )]),
            account: None,
            local: false,
            trust: Default::default(),
            host: None,
            sdk_mcp: None,
        };
        let code = run(cli, env, self.provider.clone(), &mut out, &mut err).await;
        let init = String::from_utf8(out)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|line| line["subtype"] == "init");
        Outcome {
            code,
            err: String::from_utf8(err).unwrap(),
            init,
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.provider.requests.lock().unwrap().clone()
    }

    /// The tools of the last request.
    fn tools(&self) -> BTreeSet<String> {
        let requests = self.requests();
        let last = requests.last().expect("a request went");
        last.tools.iter().map(|spec| spec.name.clone()).collect()
    }
}

const STREAM: [&str; 3] = ["--output-format", "stream-json", "--verbose"];

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn tools_shows_the_model_only_the_built_in_tools_it_names() {
    let project = Project::new();
    let outcome = project
        .run(&[&["-p", "hi", "--tools", "Bash,Read"][..], &STREAM].concat())
        .await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(project.tools(), names(&["Bash", "Read"]));
    let init = outcome.init.unwrap();
    let shown: BTreeSet<String> = init["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(shown, names(&["Bash", "Read"]));

    let none = Project::new();
    none.run(&["-p", "hi", "--tools", ""]).await;
    assert!(none.tools().is_empty());

    let all = Project::new();
    all.run(&["-p", "hi", "--tools", "default"]).await;
    assert!(all.tools().contains("Edit") && all.tools().contains("Task"));
}

#[tokio::test]
async fn a_bare_disallowed_name_takes_the_tool_out_and_a_rule_only_refuses() {
    let project = Project::new();
    project
        .run(&["-p", "hi", "--disallowedTools", "Bash", "Edit(src/**)"])
        .await;
    let tools = project.tools();
    assert!(!tools.contains("Bash"));
    assert!(tools.contains("Edit") && tools.contains("Read"));
}

#[tokio::test]
async fn a_claude_code_alias_is_sent_as_its_model() {
    let project = Project::new();
    let outcome = project
        .run(&[&["-p", "hi", "--model", "opus"][..], &STREAM].concat())
        .await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(project.requests()[0].model, "claude-opus-5-5");
    assert_eq!(outcome.init.unwrap()["model"], "claude-opus-5-5");
}

#[tokio::test]
async fn the_bypass_aliases_and_codex_flags_start_in_their_permission_mode() {
    let cases = [
        (&["--yolo"][..], "bypassPermissions"),
        (
            &["--dangerously-bypass-approvals-and-sandbox"],
            "bypassPermissions",
        ),
        (&["--enable-auto-mode"], "auto"),
        (&["-s", "danger-full-access", "-a", "on-request"], "default"),
        (&["-a", "never"], "dontAsk"),
        (&["--ask-for-approval", "on-request"], "default"),
        (&["-s", "read-only"], "plan"),
        (&["--sandbox", "workspace-write"], "acceptEdits"),
        (&["--permission-mode", "auto"], "auto"),
    ];
    for (flags, mode) in cases {
        // A project each: a run does not wait for the journal writer of the one before.
        let project = Project::new();
        let outcome = project
            .run(&[&["-p", "hi"][..], flags, &STREAM].concat())
            .await;
        assert_eq!(outcome.code, 0, "{flags:?}: {}", outcome.err);
        assert_eq!(outcome.init.unwrap()["permissionMode"], mode, "{flags:?}");
    }
}

#[tokio::test]
async fn resume_without_a_session_is_an_error_in_print_mode() {
    let project = Project::new();
    for args in [
        &["-p", "hi", "-r"][..],
        &["-p", "-r", "--model", "opus", "hi"],
    ] {
        let outcome = project.run(args).await;
        assert_eq!(outcome.code, 1, "{args:?}");
        assert!(
            outcome
                .err
                .contains("--resume requires a valid session ID when used with --print"),
            "{args:?}: {}",
            outcome.err
        );
    }
    assert!(project.requests().is_empty());
}

#[tokio::test]
async fn codex_exec_resume_goes_on_with_the_session_by_id_or_the_last_one() {
    const ID: &str = "3f0c1d2e-4b5a-4c6d-8e7f-9a0b1c2d3e4f";
    let project = Project::new();
    let first = project
        .run(&["--session-id", ID, "exec", "first prompt"])
        .await;
    assert_eq!(first.code, 0, "{}", first.err);

    let again = project.run(&["exec", "resume", ID, "second prompt"]).await;
    assert_eq!(again.code, 0, "{}", again.err);
    let last = project
        .run(&["exec", "resume", "--last", "third prompt"])
        .await;
    assert_eq!(last.code, 0, "{}", last.err);

    let requests = project.requests();
    let sent = |at: usize| format!("{:?}", requests[at].messages);
    assert!(sent(1).contains("first prompt") && sent(1).contains("second prompt"));
    assert!(sent(2).contains("second prompt") && sent(2).contains("third prompt"));
}

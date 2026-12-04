//! Claude Code plugins in `tmrw -p`: one installed by Claude Code in `~/.claude/plugins` and
//! enabled in the user's settings, or given by `--plugin-dir`, brings its skills, agents, hooks
//! and `bin` folder. The plugin is the fixture `fixtures/plugins/senior-mode`, a copy of
//! senior-mode 1.0.0 cut down, read in place: no test writes a script and runs it.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use clap::Parser;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw::cli::Cli;
use tmrw::headless::{Env, run_cli as run};
use tmrw_provider::{
    Capabilities, ContentBlock, ErrorKind, Message, Provider, ProviderError, Request, Role,
    SharedMessage, StopReason, StreamEvent, Usage,
};

type Script = Vec<Result<StreamEvent, ProviderError>>;

/// Replays one script per model call and keeps the requests it received.
struct Scripted {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<Request>>,
}

impl Scripted {
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::default(),
        })
    }

    /// The descriptions of the tools of the first call, joined.
    fn tool_descriptions(&self) -> String {
        let requests = self.requests.lock().unwrap();
        requests[0]
            .tools
            .iter()
            .map(|tool| tool.description.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The text of the first tool result the model got back.
    fn tool_result(&self) -> String {
        let requests = self.requests.lock().unwrap();
        requests[1]
            .messages
            .iter()
            .map(SharedMessage::message)
            .flat_map(|message| message.content)
            .find_map(|block| match block {
                ContentBlock::ToolResult { content, .. } => Some(content.text()),
                _ => None,
            })
            .expect("the result of the call")
    }
}

impl Provider for Scripted {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.requests.lock().unwrap().push(request);
        let script = self.scripts.lock().unwrap().pop_front().unwrap_or_else(|| {
            vec![Err(ProviderError {
                kind: ErrorKind::Server,
                message: "script exhausted".into(),
            })]
        });
        futures::stream::iter(script).boxed()
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities::default()
    }
}

fn reply(content: ContentBlock, stop_reason: StopReason) -> Script {
    vec![Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content: vec![content],
        },
        usage: Usage::default(),
        stop_reason,
    })]
}

fn done() -> Script {
    reply(ContentBlock::text("done"), StopReason::EndTurn)
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plugins/senior-mode")
}

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        // The sandbox is on by default: the binary is its helper, as in a real run.
        tmrw_sandbox::set_helper(env!("CARGO_BIN_EXE_tmrw"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("work")).unwrap();
        std::fs::create_dir_all(dir.path().join("home/.claude/plugins")).unwrap();
        Self { dir }
    }

    fn claude(&self) -> PathBuf {
        self.dir.path().join("home/.claude")
    }

    /// senior-mode installed from its marketplace, as `claude plugin install
    /// senior-mode@senior-mode` records it, and enabled for the user.
    fn install_senior_mode(&self) {
        let plugins = self.claude().join("plugins");
        let write = |path: PathBuf, value: Value| std::fs::write(path, value.to_string()).unwrap();
        write(
            plugins.join("installed_plugins.json"),
            json!({"version": 2, "plugins": {"senior-mode@senior-mode": [{
                "scope": "user", "installPath": fixture(), "version": "1.0.0",
                "installedAt": "2026-12-02T00:00:00.000Z", "lastUpdated": "2026-12-02T00:00:00.000Z"
            }]}}),
        );
        write(
            plugins.join("known_marketplaces.json"),
            json!({"senior-mode": {
                "source": {"source": "github", "repo": "Sycatle/senior-mode"},
                "installLocation": plugins.join("marketplaces/senior-mode"),
                "lastUpdated": "2026-12-02T00:00:00.000Z"
            }}),
        );
        write(
            self.claude().join("settings.json"),
            json!({"enabledPlugins": {"senior-mode@senior-mode": true}}),
        );
    }

    /// The exit code, stdout and stderr of `tmrw -p go` with `args`.
    async fn run(&self, args: &[&str], provider: &Arc<Scripted>) -> (i32, String, String) {
        let cli = Cli::try_parse_from(["tmrw", "-p", "go"].into_iter().chain(args.iter().copied()))
            .expect("the test arguments parse");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            cli,
            Env {
                cwd: self.dir.path().join("work"),
                journal: self.dir.path().join("data/journal.db"),
                stdin: None,
                vars: HashMap::from([(
                    "HOME".to_string(),
                    self.dir.path().join("home").display().to_string(),
                )]),
                account: None,
                local: false,
                trust: Default::default(),
                host: None,
                sdk_mcp: None,
            },
            provider.clone(),
            &mut out,
            &mut err,
        )
        .await;
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }
}

/// The `system/init` line of a `stream-json` output.
fn init(out: &str) -> Value {
    out.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["subtype"] == "init")
        .expect("an init line")
}

#[tokio::test]
async fn an_installed_plugin_brings_its_skills_and_agents_and_says_nothing_of_tomorrow() {
    let home = Home::new();
    home.install_senior_mode();
    let provider = Scripted::new(vec![done()]);

    let (code, out, err) = home
        .run(&["--output-format", "stream-json", "--verbose"], &provider)
        .await;

    assert_eq!(code, 0, "{err}");
    assert!(err.is_empty(), "no warning: {err}");
    let init = init(&out);
    assert_eq!(
        init["plugins"],
        json!([{"name": "senior-mode", "path": fixture().display().to_string(),
                "source": "senior-mode@senior-mode", "version": "1.0.0"}])
    );
    let skills = init["skills"].as_array().unwrap();
    assert!(skills.contains(&json!("senior-mode:verify")), "{skills:?}");
    let tools = provider.tool_descriptions();
    assert!(
        tools.contains("- senior-mode:verify: Prove a change works"),
        "{tools}"
    );
    assert!(tools.contains("senior-mode:reviewer"), "{tools}");
    assert!(
        home.claude()
            .join("plugins/data/senior-mode-senior-mode")
            .is_dir()
    );
}

#[tokio::test]
async fn bash_finds_the_bin_of_a_plugin_and_its_hook_runs() {
    let home = Home::new();
    home.install_senior_mode();
    let provider = Scripted::new(vec![
        reply(
            ContentBlock::ToolUse {
                id: "toolu_1".into(),
                name: "Bash".into(),
                input: json!({"command": "command -v senior-mode"}),
            },
            StopReason::ToolUse,
        ),
        done(),
        // The plugin's `reviewer` (role `reviewer`) judges the turn that ran a command.
        reply(ContentBlock::text("VERDICT: ok"), StopReason::EndTurn),
    ]);

    let (code, _, err) = home
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert_eq!(code, 0, "{err}");
    assert_eq!(
        provider.tool_result().trim(),
        fixture().join("bin/senior-mode").display().to_string()
    );
}

#[tokio::test]
async fn plugin_dir_loads_a_plugin_for_the_session() {
    let home = Home::new();
    let provider = Scripted::new(vec![done()]);
    let dir = fixture().display().to_string();

    let (code, out, err) = home
        .run(
            &[
                "--output-format",
                "stream-json",
                "--verbose",
                "--plugin-dir",
                &dir,
            ],
            &provider,
        )
        .await;

    assert_eq!(code, 0, "{err}");
    let init = init(&out);
    assert_eq!(init["plugins"][0]["source"], "senior-mode@inline");
    assert!(
        init["slash_commands"]
            .as_array()
            .unwrap()
            .contains(&json!("senior-mode:verify"))
    );
    assert!(
        home.claude()
            .join("plugins/data/senior-mode-inline")
            .is_dir()
    );
}

#[tokio::test]
async fn a_plugin_language_server_brings_the_lsp_tool_which_starts_it_at_the_first_call() {
    let home = Home::new();
    let plugin = home.dir.path().join("lsp-demo");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({"name": "lsp-demo"}).to_string(),
    )
    .unwrap();
    std::fs::write(
        plugin.join(".lsp.json"),
        json!({"fake": {
            "command": "/bin/sh",
            "args": ["-c", "exit 7"],
            "extensionToLanguage": {".fk": "fake"}
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(home.dir.path().join("work/a.fk"), "x").unwrap();
    let provider = Scripted::new(vec![
        reply(
            ContentBlock::ToolUse {
                id: "toolu_1".into(),
                name: "LSP".into(),
                input: json!({"operation": "hover", "filePath": "a.fk", "line": 1, "character": 1}),
            },
            StopReason::ToolUse,
        ),
        done(),
    ]);
    let dir = plugin.display().to_string();

    let (code, _, err) = home.run(&["--plugin-dir", &dir], &provider).await;

    assert_eq!(code, 0, "{err}");
    assert!(
        provider
            .tool_descriptions()
            .contains("Interact with Language Server Protocol (LSP) servers"),
    );
    assert_eq!(
        provider.tool_result(),
        "Error performing hover: LSP server plugin:lsp-demo:fake crashed with exit code 7"
    );
}

#[tokio::test]
async fn without_a_language_server_there_is_no_lsp_tool() {
    let home = Home::new();
    let provider = Scripted::new(vec![done()]);

    let (code, _, err) = home.run(&[], &provider).await;

    assert_eq!(code, 0, "{err}");
    assert!(
        !provider
            .tool_descriptions()
            .contains("Language Server Protocol")
    );
}

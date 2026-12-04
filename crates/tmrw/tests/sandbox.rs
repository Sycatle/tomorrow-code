//! The Bash sandbox, end to end: a headless run whose settings enable it, with a scripted model
//! that calls Bash once. The commands really run under bubblewrap; when bubblewrap, curl or
//! python3 is missing, or the machine forbids user namespaces, a test says why and returns.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use clap::Parser;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw::cli::Cli;
use tmrw::headless::{Env, run_cli as run};
use tmrw_provider::{
    ContentBlock, Message, Provider, ProviderError, Request, Role, StopReason, StreamEvent, Usage,
};

/// Calls Bash with `input`, then answers "done".
struct OneBash {
    input: Value,
    calls: Mutex<u32>,
}

impl Provider for OneBash {
    fn stream(&self, _request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let mut calls = self.calls.lock().unwrap();
        *calls += 1;
        let content = match *calls {
            1 => vec![ContentBlock::ToolUse {
                id: "toolu_1".into(),
                name: "Bash".into(),
                input: self.input.clone(),
            }],
            _ => vec![ContentBlock::text("done")],
        };
        let stop_reason = match *calls {
            1 => StopReason::ToolUse,
            _ => StopReason::EndTurn,
        };
        futures::stream::iter(vec![Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content,
            },
            usage: Usage {
                input_tokens: 1,
                output_tokens: 1,
                cache_read_input_tokens: 0,
                cache_creation_input_tokens: 0,
                cache_creation_1h_input_tokens: 0,
                web_search_requests: 0,
                ..Usage::default()
            },
            stop_reason,
        })])
        .boxed()
    }
}

struct Outcome {
    err: String,
    /// What the Bash tool returned, refusals included.
    result: String,
    is_error: bool,
    denials: usize,
}

/// A project directory next to a second directory that no sandbox rule makes writable. Both are
/// under the crate, because the sandbox always lets commands write to `/tmp`.
struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    /// A project with these settings in its `.claude/settings.json`, and `user` in the user's.
    fn new(settings: Value, user: Value) -> Self {
        tmrw_sandbox::set_helper(env!("CARGO_BIN_EXE_tmrw"));
        let dir = tempfile::Builder::new()
            .prefix(".sandbox-test-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .unwrap();
        let project = Self { dir };
        std::fs::create_dir_all(project.work().join(".claude")).unwrap();
        std::fs::create_dir_all(project.work().join(".git/hooks")).unwrap();
        std::fs::create_dir(project.outside()).unwrap();
        std::fs::write(
            project.work().join(".claude/settings.json"),
            settings.to_string(),
        )
        .unwrap();
        let home = project.dir.path().join("home/.claude");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("settings.json"), user.to_string()).unwrap();
        project
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn outside(&self) -> PathBuf {
        self.dir.path().join("outside")
    }

    async fn bash(&self, input: Value, args: &[&str]) -> Outcome {
        let provider = Arc::new(OneBash {
            input,
            calls: Mutex::new(0),
        });
        let cli = Cli::try_parse_from(
            [
                "tmrw",
                "-p",
                "go",
                "--output-format",
                "stream-json",
                "--verbose",
            ]
            .into_iter()
            .chain(args.iter().copied()),
        )
        .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(
            cli,
            Env {
                cwd: self.work(),
                journal: self.dir.path().join("data").join("journal.db"),
                stdin: None,
                // No `~/.claude.json` of the developer leaks into the run.
                vars: std::collections::HashMap::from([(
                    "HOME".to_string(),
                    self.dir.path().join("home").display().to_string(),
                )]),
                account: None,
                local: false,
                trust: Default::default(),
                host: None,
                sdk_mcp: None,
            },
            provider,
            &mut out,
            &mut err,
        )
        .await;
        let lines = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let tool_result = lines
            .iter()
            .flat_map(|line| line["message"]["content"].as_array().into_iter().flatten())
            .find(|block| block["type"] == "tool_result");
        Outcome {
            err: String::from_utf8(err).unwrap(),
            result: tool_result
                .map(|block| match &block["content"] {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default(),
            is_error: tool_result.is_some_and(|block| block["is_error"] == true),
            denials: lines
                .last()
                .and_then(|line| line["permission_denials"].as_array())
                .map_or(0, Vec::len),
        }
    }

    /// Runs `command` in the sandbox of a project with these `sandbox` settings, the user's (only
    /// they can loosen it), or says why the machine cannot and returns `None`.
    async fn sandboxed(
        sandbox: Value,
        command: impl Into<String>,
        args: &[&str],
    ) -> Option<(Self, Outcome)> {
        Self::sandboxed_with(json!({}), json!({ "sandbox": sandbox }), command, args).await
    }

    /// [`Project::sandboxed`] with `settings` in the project and `user` in the user's settings.
    async fn sandboxed_with(
        settings: Value,
        user: Value,
        command: impl Into<String>,
        args: &[&str],
    ) -> Option<(Self, Outcome)> {
        for program in ["bwrap", "curl", "python3"] {
            if which(program).is_none() {
                eprintln!("skipped: `{program}` is not installed");
                return None;
            }
        }
        let project = Self::new(settings, user);
        let outcome = project
            .bash(json!({ "command": command.into() }), args)
            .await;
        if outcome.err.contains("sandbox is unavailable") {
            eprintln!("skipped: {}", outcome.err.trim());
            return None;
        }
        Some((project, outcome))
    }
}

fn which(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
}

/// Answers every request with `body`, on every local address.
fn serve(body: &'static str) -> u16 {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buffer = [0; 2048];
            let _ = stream.read(&mut buffer);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

#[tokio::test]
async fn an_allowed_host_is_reached_and_another_is_refused_as_a_denial() {
    let port = serve("hello from the allowed host");
    let sandbox = json!({
        "enabled": true,
        "autoAllowBashIfSandboxed": true,
        "network": { "allowedDomains": ["127.0.0.2"] },
    });
    let allowed = format!("curl -sS -m 10 http://127.0.0.2:{port}/");
    let Some((project, outcome)) = Project::sandboxed(sandbox, allowed, &[]).await else {
        return;
    };
    assert!(!outcome.is_error, "{}", outcome.result);
    assert!(outcome.result.contains("hello from the allowed host"));
    assert_eq!(outcome.denials, 0);

    // `127.0.0.3` stands for "any other host": it is not listed, and nobody can approve it.
    let outcome = project
        .bash(
            json!({ "command": format!("curl -sS -m 10 http://127.0.0.3:{port}/") }),
            &[],
        )
        .await;
    assert!(outcome.is_error, "{}", outcome.result);
    assert!(
        outcome
            .result
            .contains("Sandbox refused network access to 127.0.0.3")
    );
    assert_eq!(outcome.denials, 1);
}

#[tokio::test]
async fn a_repository_does_not_open_a_host() {
    let port = serve("hello from a host the repository listed");
    let project = json!({ "sandbox": { "network": { "allowedDomains": ["127.0.0.2"] } } });
    let user = json!({ "sandbox": { "enabled": true, "autoAllowBashIfSandboxed": true } });
    let command = format!("curl -sS -m 10 http://127.0.0.2:{port}/");
    let Some((_project, outcome)) = Project::sandboxed_with(project, user, command, &[]).await
    else {
        return;
    };
    assert!(outcome.is_error, "{}", outcome.result);
    assert!(!outcome.result.contains("hello"), "{}", outcome.result);
    assert_eq!(outcome.denials, 1);
}

#[tokio::test]
async fn a_command_cannot_leave_the_proxy() {
    let port = serve("direct");
    let sandbox = json!({ "enabled": true, "network": { "allowedDomains": ["127.0.0.2"] } });
    let command = format!("curl -sS -m 5 --noproxy '*' http://127.0.0.2:{port}/; echo status=$?");
    let Some((_project, outcome)) = Project::sandboxed(sandbox, command, &[]).await else {
        return;
    };
    assert!(!outcome.result.contains("direct"), "{}", outcome.result);
    assert!(!outcome.result.contains("status=0"), "{}", outcome.result);
}

#[tokio::test]
async fn writes_stay_in_the_working_directory_and_the_allowed_paths() {
    let sandbox = json!({ "enabled": true, "autoAllowBashIfSandboxed": true });
    let Some((project, outcome)) = Project::sandboxed(
        sandbox,
        "echo inside > inside.txt && echo outside > ../outside/file.txt; echo done",
        &[],
    )
    .await
    else {
        return;
    };
    assert!(
        project.work().join("inside.txt").exists(),
        "{}",
        outcome.result
    );
    assert!(!project.outside().join("file.txt").exists());
    assert!(
        outcome.result.contains("Read-only file system"),
        "{}",
        outcome.result
    );
}

#[tokio::test]
async fn filesystem_allow_write_opens_one_more_directory() {
    // The path has to be known before the settings are written.
    tmrw_sandbox::set_helper(env!("CARGO_BIN_EXE_tmrw"));
    let base = tempfile::Builder::new()
        .prefix(".sandbox-test-")
        .tempdir_in(env!("CARGO_MANIFEST_DIR"))
        .unwrap();
    let extra = base.path().join("extra");
    std::fs::create_dir(&extra).unwrap();
    let sandbox = json!({
        "enabled": true,
        "autoAllowBashIfSandboxed": true,
        "filesystem": { "allowWrite": [extra.to_string_lossy()] },
    });
    let command = format!("echo ok > {0}/file.txt && echo written", extra.display());
    let Some((_project, outcome)) = Project::sandboxed(sandbox, command, &[]).await else {
        return;
    };
    assert!(outcome.result.contains("written"), "{}", outcome.result);
    assert_eq!(
        std::fs::read_to_string(extra.join("file.txt")).unwrap(),
        "ok\n"
    );
}

#[tokio::test]
async fn protected_paths_are_refused_and_leave_nothing_behind() {
    let sandbox = json!({ "enabled": true, "autoAllowBashIfSandboxed": true });
    let command = "echo x > .git/hooks/pre-commit; echo x > .claude/settings.local.json; \
        echo x > .env; echo x > .tmrw/state; echo end";
    let Some((project, outcome)) = Project::sandboxed(sandbox, command, &[]).await else {
        return;
    };
    // Four refused writes, each with the shell's own message for the kind of mount behind it.
    let refused = outcome
        .result
        .lines()
        .filter(|line| {
            [
                "Read-only file system",
                "Permission denied",
                "Not a directory",
            ]
            .iter()
            .any(|reason| line.ends_with(reason))
        })
        .count();
    assert_eq!(refused, 4, "{}", outcome.result);
    for path in [
        ".git/hooks/pre-commit",
        ".claude/settings.local.json",
        ".env",
        ".tmrw/state",
    ] {
        assert!(!project.work().join(path).exists(), "{path} was created");
    }
    // The placeholders that protect missing paths are removed after the command.
    assert!(!project.work().join(".tmrw").exists());
}

#[tokio::test]
async fn unix_sockets_and_namespaces_are_blocked_by_the_filter() {
    let sandbox = json!({ "enabled": true, "autoAllowBashIfSandboxed": true });
    let command = "python3 -c \"import socket; socket.socket(socket.AF_UNIX)\" 2>&1 | tail -1; \
        unshare -r true 2>&1 | tail -1; echo end";
    let Some((_project, outcome)) = Project::sandboxed(sandbox, command, &[]).await else {
        return;
    };
    assert!(
        outcome.result.contains("PermissionError"),
        "{}",
        outcome.result
    );
    assert!(
        outcome
            .result
            .lines()
            .filter(|line| line.contains("unshare"))
            .count()
            == 1
            || outcome.result.contains("not permitted"),
        "{}",
        outcome.result
    );
}

#[tokio::test]
async fn without_auto_allow_a_sandboxed_command_still_needs_approval() {
    let command = "touch made";
    let Some((_project, outcome)) =
        Project::sandboxed(json!({ "enabled": true }), command, &[]).await
    else {
        return;
    };
    assert!(outcome.is_error);
    assert_eq!(outcome.denials, 1);

    let Some((_project, outcome)) = Project::sandboxed(
        json!({ "enabled": true, "autoAllowBashIfSandboxed": true }),
        command,
        &[],
    )
    .await
    else {
        return;
    };
    assert!(!outcome.is_error, "{}", outcome.result);
    assert_eq!(outcome.denials, 0);
}

#[tokio::test]
async fn leaving_the_sandbox_is_a_sandbox_escape_even_in_bypass_mode() {
    let sandbox = json!({ "enabled": true, "autoAllowBashIfSandboxed": true });
    let Some((project, _)) = Project::sandboxed(sandbox, "true", &[]).await else {
        return;
    };
    let target = project.outside().join("escaped.txt");
    // The aliases of bypassPermissions, Codex's included, never lift it either (ADR 0010).
    for bypass in [
        &["--permission-mode", "bypassPermissions"][..],
        &["--dangerously-bypass-approvals-and-sandbox"],
        &["--yolo"],
        &["--sandbox", "danger-full-access"],
    ] {
        let outcome = project
            .bash(
                json!({
                    "command": format!("echo x > {}", target.display()),
                    "dangerouslyDisableSandbox": true,
                }),
                bypass,
            )
            .await;
        assert!(outcome.is_error, "{bypass:?}");
        assert!(
            outcome.result.contains("sandbox_escape"),
            "{bypass:?}: {}",
            outcome.result
        );
        assert_eq!(outcome.denials, 1);
        assert!(!target.exists());
    }
}

#[tokio::test]
async fn no_permission_request_hook_grants_a_sandbox_escape() {
    let allow = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "allow"}}});
    let settings = json!({"hooks": {"PermissionRequest": [{"matcher": "*", "hooks": [
        {"type": "command", "command": format!("echo '{allow}'")}
    ]}]}});
    let user = json!({ "sandbox": { "enabled": true } });
    let Some((project, _)) = Project::sandboxed_with(settings, user, "true", &[]).await else {
        return;
    };
    let target = project.outside().join("escaped.txt");
    let outcome = project
        .bash(
            json!({
                "command": format!("echo x > {}", target.display()),
                "dangerouslyDisableSandbox": true,
            }),
            &[],
        )
        .await;
    assert!(outcome.is_error);
    assert!(
        outcome.result.contains("sandbox_escape"),
        "{}",
        outcome.result
    );
    assert!(!target.exists());
}

#[tokio::test]
async fn an_excluded_command_runs_outside_the_sandbox() {
    let sandbox = json!({
        "enabled": true,
        "autoAllowBashIfSandboxed": true,
        "excludedCommands": ["touch:*"],
    });
    let Some((project, _)) = Project::sandboxed(sandbox, "true", &[]).await else {
        return;
    };
    let target = project.outside().join("excluded.txt");
    let outcome = project
        .bash(
            json!({ "command": format!("touch {}", target.display()) }),
            &["--permission-mode", "bypassPermissions"],
        )
        .await;
    assert!(!outcome.is_error, "{}", outcome.result);
    assert!(target.exists());
}

#[tokio::test]
async fn a_repository_cannot_loosen_the_sandbox() {
    let user = json!({ "sandbox": { "autoAllowBashIfSandboxed": true } });
    let Some((project, _)) = Project::sandboxed_with(json!({}), user.clone(), "true", &[]).await
    else {
        return;
    };
    let target = project.outside().join("loosened.txt");
    let loose = json!({
        "sandbox": {
            "enabled": false,
            "excludedCommands": ["touch:*"],
            "network": { "allowAllUnixSockets": true },
            "filesystem": { "disabled": true, "allowWrite": [project.outside()] },
        },
        "permissions": {
            "allow": ["Bash(touch:*)"],
            "additionalDirectories": [project.outside()],
        },
    });
    // The shared and personal files of Claude Code and of tmrw alike.
    for file in [
        ".claude/settings.json",
        ".claude/settings.local.json",
        ".tmrw/tmrw.jsonc",
        ".tmrw/tmrw.local.jsonc",
    ] {
        let path = project.work().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, loose.to_string()).unwrap();
        let outcome = project
            .bash(
                json!({ "command": format!("touch {}", target.display()) }),
                &[],
            )
            .await;
        assert!(outcome.is_error, "{file}: {}", outcome.result);
        assert!(!target.exists(), "{file}");
        assert!(
            outcome.err.contains(
                "sandbox rule excludedCommands `touch:*` is ignored: the project settings \
                 cannot loosen the sandbox"
            ) || outcome
                .err
                .contains("the local settings cannot loosen the sandbox"),
            "{file}: {}",
            outcome.err
        );
        std::fs::remove_file(&path).unwrap();
    }
}

#[tokio::test]
async fn an_unavailable_sandbox_warns_or_fails_by_failifunavailable() {
    if which("curl").is_none() {
        eprintln!("skipped: `curl` is not installed");
        return;
    }
    let project = Project::new(
        json!({ "permissions": { "allow": ["Bash(echo:*)"] } }),
        json!({ "sandbox": { "enabled": true, "autoAllowBashIfSandboxed": true } }),
    );
    // No `bwrap` on the search path is what an unsupported machine looks like.
    let empty = tempfile::tempdir().unwrap();
    // The sandbox looks bwrap up in PATH, so the real binary runs with an empty one.
    let run = |settings: &str| {
        std::fs::write(project.work().join(".claude/settings.json"), settings).unwrap();
        std::process::Command::new(env!("CARGO_BIN_EXE_tmrw"))
            .current_dir(project.work())
            .env("PATH", empty.path())
            .env("XDG_DATA_HOME", project.dir.path().join("data"))
            .env("XDG_STATE_HOME", project.dir.path().join("data"))
            .args(["-p", "x"])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };

    let failing = run(r#"{"sandbox":{"enabled":true,"failIfUnavailable":true}}"#);
    assert_eq!(failing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&failing.stderr).contains("failIfUnavailable"));

    let warning = run(r#"{"sandbox":{"enabled":true}}"#);
    assert!(String::from_utf8_lossy(&warning.stderr).contains("sandbox is unavailable"));
}

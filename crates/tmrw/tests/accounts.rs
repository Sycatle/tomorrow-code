use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use clap::Parser;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw::cli::Cli;
use tmrw::headless::{Env, run};
use tmrw_provider::{
    AccountSwitch, ContentBlock, Message, Provider, ProviderError, Request, Role, StopReason,
    StreamEvent, Usage,
};

/// Strings that must never reach an output: they stand for tokens.
const SECRETS: [&str; 8] = [
    CODEX_ACCESS,
    "rt-codex-refresh",
    "sk-ant-oat-fork-access",
    "sk-ant-ort-fork-refresh",
    "sk-ant-oat-claude-access",
    "sk-ant-ort-claude-refresh",
    "sk-ant-oat-other-access",
    "sk-ant-ort-other-refresh",
];
const FAR: u64 = 4_102_444_800_000;
/// The shape of a ChatGPT access token: a JWT whose claims hold `exp` and the plan `plus`.
const CODEX_ACCESS: &str = "eyJhbGciOiJub25lIn0.eyJleHAiOjQxMDI0NDQ4MDAsImh0dHBzOi8vYXBpLm9wZW5haS5jb20vYXV0aCI6eyJjaGF0Z3B0X3BsYW5fdHlwZSI6InBsdXMiLCJjaGF0Z3B0X2FjY291bnRfaWQiOiJhY2N0LTEifX0.sig";

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["home", "work", "data", "config"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        Self { dir }
    }

    fn path(&self, sub: &str) -> PathBuf {
        self.dir.path().join(sub)
    }

    fn fork_auth(&self) -> PathBuf {
        self.path("data/opencode/auth.json")
    }

    fn registry(&self) -> PathBuf {
        self.path("config/tmrw/accounts.json")
    }

    fn write_fork(&self, access: &str, refresh: &str) {
        let path = self.fork_auth();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = json!({
            "anthropic": { "type": "oauth", "access": access, "refresh": refresh, "expires": FAR },
        });
        std::fs::write(path, file.to_string()).unwrap();
    }

    /// Codex CLI's `auth.json` of a ChatGPT login, in `home/.codex`.
    fn write_codex(&self) {
        let path = self.path("home/.codex/auth.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": null,
            "tokens": {
                "access_token": CODEX_ACCESS,
                "refresh_token": "rt-codex-refresh",
                "id_token": "id.token.codex",
                "account_id": "acct-1",
            },
            "last_refresh": "2026-01-01T00:00:00Z",
        });
        std::fs::write(path, file.to_string()).unwrap();
    }

    /// A Claude Code config directory; `~/.claude` is `home/.claude`.
    fn write_claude(&self, dir: &Path, access: &str, refresh: &str, subscription: Value) {
        std::fs::create_dir_all(dir).unwrap();
        let file = json!({
            "claudeAiOauth": {
                "accessToken": access, "refreshToken": refresh, "expiresAt": FAR,
                "subscriptionType": subscription, "rateLimitTier": "default_claude_max_5x",
            },
            "mcpOAuth": {},
        });
        std::fs::write(dir.join(".credentials.json"), file.to_string()).unwrap();
    }

    fn tmrw(&self, args: &[&str]) -> Done {
        self.tmrw_in(&self.path("work"), args)
    }

    fn tmrw_in(&self, cwd: &Path, args: &[&str]) -> Done {
        let output: Output = Command::new(env!("CARGO_BIN_EXE_tmrw"))
            .args(args)
            .current_dir(cwd)
            .env("HOME", self.path("home"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_STATE_HOME", self.path("data"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let done = Done {
            code: output.status.code(),
            out: String::from_utf8_lossy(&output.stdout).into_owned(),
            err: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        for secret in SECRETS {
            assert!(
                !done.out.contains(secret) && !done.err.contains(secret),
                "a token reached the output of {args:?}"
            );
        }
        done
    }
}

struct Done {
    code: Option<i32>,
    out: String,
    err: String,
}

#[test]
fn list_finds_the_default_sources_then_import_registers_them_without_a_token_in_the_output() {
    let home = Home::new();
    home.write_fork("sk-ant-oat-fork-access", "sk-ant-ort-fork-refresh");
    home.write_claude(
        &home.path("home/.claude"),
        "sk-ant-oat-claude-access",
        "sk-ant-ort-claude-refresh",
        json!("max"),
    );

    let before = home.tmrw(&["auth", "list"]);
    assert_eq!(before.code, Some(0));
    assert!(before.out.contains("No account registered."));
    assert!(before.out.contains("Found, not imported: fork"));
    assert!(before.out.contains("Found, not imported: claude-code"));
    assert!(!home.registry().exists(), "listing registers nothing");

    let imported = home.tmrw(&["auth", "import"]);
    assert_eq!(imported.code, Some(0), "{}", imported.err);
    assert!(imported.out.contains("Imported 'fork'"));
    assert!(imported.out.contains("Imported 'claude-code'"));
    assert!(
        imported.out.contains("tmrw auth failover"),
        "{}",
        imported.out
    );

    let list = home.tmrw(&["auth", "list"]);
    let rows: Vec<&str> = list.out.lines().collect();
    assert!(
        rows[0].starts_with("* fork"),
        "the first account is the default: {rows:?}"
    );
    assert!(rows[1].starts_with("  claude-code"));
    assert!(rows[1].contains("max (default_claude_max_5x)"));
    assert!(rows[1].contains("valid"));
    assert!(list.out.contains("Failover: none declared"));
    assert!(!list.out.contains("Found, not imported"));

    // The registry says where the tokens are and holds none, with the file private to the user.
    let registry = std::fs::read_to_string(home.registry()).unwrap();
    assert!(!registry.contains("sk-ant"));
    assert_eq!(
        std::fs::metadata(home.registry())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn a_claude_config_dir_of_any_name_is_a_source_and_the_same_login_is_flagged() {
    let home = Home::new();
    home.write_fork("sk-ant-oat-fork-access", "sk-ant-ort-fork-refresh");
    let other = home.path("home/.config/syacode-claude");
    // The same refresh token as the fork's: one login stored twice.
    home.write_claude(
        &other,
        "sk-ant-oat-other-access",
        "sk-ant-ort-fork-refresh",
        Value::Null,
    );

    let fork = home.tmrw(&["auth", "import", "--source", "fork"]);
    assert_eq!(fork.code, Some(0), "{}", fork.err);
    let dir = other.to_str().unwrap();
    let claude = home.tmrw(&["auth", "import", "--source", "claude-code", "--path", dir]);
    assert_eq!(claude.code, Some(0), "{}", claude.err);
    assert!(
        claude.out.contains("Imported 'syacode-claude'"),
        "{}",
        claude.out
    );
    assert!(
        claude.out.contains("same login as 'fork'"),
        "{}",
        claude.out
    );

    let again = home.tmrw(&["auth", "import", "--source", "claude-code", "--path", dir]);
    assert!(again.out.contains("Already registered as 'syacode-claude'"));

    // A store without a login is refused when asked for by name.
    let empty = home.path("home/empty");
    std::fs::create_dir(&empty).unwrap();
    let missing = home.tmrw(&[
        "auth",
        "import",
        "--source",
        "claude-code",
        "--path",
        empty.to_str().unwrap(),
    ]);
    assert_eq!(missing.code, Some(1));
    assert!(missing.err.contains("no Claude subscription login"));
}

#[test]
fn default_failover_status_and_logout_leave_the_origin_of_an_import_alone() {
    let home = Home::new();
    home.write_fork("sk-ant-oat-fork-access", "sk-ant-ort-fork-refresh");
    home.write_claude(
        &home.path("home/.claude"),
        "sk-ant-oat-claude-access",
        "sk-ant-ort-claude-refresh",
        json!("max"),
    );
    home.tmrw(&["auth", "import"]);
    let origin = std::fs::read(home.fork_auth()).unwrap();

    assert_eq!(home.tmrw(&["auth", "default", "claude-code"]).code, Some(0));
    let order = home.tmrw(&["auth", "failover", "claude-code", "fork"]);
    assert_eq!(order.code, Some(0));
    let unknown = home.tmrw(&["auth", "default", "nope"]);
    assert_eq!(unknown.code, Some(1));
    assert!(unknown.err.contains("no anthropic account named 'nope'"));

    let list = home.tmrw(&["auth", "list"]);
    assert!(list.out.contains("* claude-code"));
    assert!(list.out.contains("Failover: claude-code -> fork"));

    let status = home.tmrw(&["auth", "status", "--account", "claude-code"]);
    assert_eq!(status.code, Some(0));
    assert!(status.out.contains("claude-code (default)"));
    assert!(
        status
            .out
            .contains("subscription: max (default_claude_max_5x)")
    );
    assert!(status.out.contains("quota: not seen yet"));
    assert!(!status.out.contains("fork"), "one account only");

    let several = home.tmrw(&["auth", "logout"]);
    assert_eq!(several.code, Some(1));
    assert!(several.err.contains("--account"));
    let out = home.tmrw(&["auth", "logout", "--account", "fork"]);
    assert_eq!(out.code, Some(0));
    assert!(
        out.out
            .contains("tmrw never deletes a login it did not make")
    );
    assert_eq!(std::fs::read(home.fork_auth()).unwrap(), origin);
    assert!(
        home.tmrw(&["auth", "list"])
            .out
            .contains("Found, not imported: fork")
    );
}

#[test]
fn the_account_comes_from_the_flag_then_the_project_then_the_user_file() {
    let home = Home::new();
    home.write_fork("sk-ant-oat-fork-access", "sk-ant-ort-fork-refresh");
    home.tmrw(&["auth", "import", "--source", "fork"]);
    let user = home.path("config/tmrw");
    std::fs::create_dir_all(&user).unwrap();
    let nested = home.path("work/src");
    std::fs::create_dir(&nested).unwrap();

    // Every choice below names an account that does not exist, so the run stops before any
    // request and the error shows which file chose.
    let asked = |args: &[&str]| home.tmrw_in(&nested, &[&["-p", "x"], args].concat()).err;
    std::fs::write(
        user.join("tmrw.jsonc"),
        r#"{ // user
        "account": "from-user" }"#,
    )
    .unwrap();
    assert!(asked(&[]).contains("'from-user'"));
    std::fs::write(
        home.path("work/tmrw.jsonc"),
        r#"{ "account": "from-project", }"#,
    )
    .unwrap();
    assert!(asked(&[]).contains("'from-project'"));
    assert!(asked(&["--account", "from-flag"]).contains("'from-flag'"));
    assert!(asked(&["--account", "from-flag"]).contains("known: fork"));
}

/// A provider that answers once and reports a switch of account while doing it.
struct Switching {
    switches: Mutex<Vec<AccountSwitch>>,
}

impl Provider for Switching {
    fn stream(&self, _: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.switches.lock().unwrap().push(AccountSwitch {
            provider: "anthropic".into(),
            from: "ultra".into(),
            to: "max".into(),
            reason: "five_hour window exhausted, resets in 2h14".into(),
        });
        let done = StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "ok".into() }],
            },
            usage: Usage::default(),
            stop_reason: StopReason::EndTurn,
        };
        futures::stream::iter([Ok(done)]).boxed()
    }

    fn take_account_switches(&self) -> Vec<AccountSwitch> {
        std::mem::take(&mut *self.switches.lock().unwrap())
    }
}

#[tokio::test]
async fn the_account_is_in_init_and_the_journal_and_a_switch_is_warned_and_recorded() {
    let home = Home::new();
    let journal = home.path("data/journal.db");
    let cli = Cli::try_parse_from([
        "tmrw",
        "-p",
        "hi",
        "--output-format",
        "stream-json",
        "--verbose",
    ])
    .unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        &cli,
        Env {
            cwd: home.path("work"),
            journal: journal.clone(),
            stdin: None,
            vars: HashMap::from([("HOME".to_string(), home.path("home").display().to_string())]),
            account: Some("ultra".into()),
            local: false,
        },
        Arc::new(Switching {
            switches: Mutex::default(),
        }),
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(code, 0);

    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines[0]["subtype"], "init");
    assert_eq!(lines[0]["account"], "ultra");
    assert_eq!(lines[0]["apiKeySource"], "none");

    let err = String::from_utf8(err).unwrap();
    assert!(
        err.contains("Warning: account 'ultra' of anthropic"),
        "{err}"
    );
    assert!(err.contains("switching to 'max'"), "{err}");

    let journal = tmrw_store::Journal::open(&journal).unwrap();
    let session = lines[0]["session_id"].as_str().unwrap();
    assert_eq!(
        journal.session_account(session).unwrap().as_deref(),
        Some("ultra")
    );
    let switches = journal.account_switches(session).unwrap();
    assert_eq!(switches.len(), 1);
    assert_eq!(
        (switches[0].from.as_str(), switches[0].to.as_str()),
        ("ultra", "max")
    );
}

#[test]
fn a_chatgpt_login_is_an_openai_account_listed_beside_the_anthropic_ones() {
    let home = Home::new();
    home.write_fork("sk-ant-oat-fork-access", "sk-ant-ort-fork-refresh");
    home.write_codex();
    let origin = std::fs::read(home.path("home/.codex/auth.json")).unwrap();

    let before = home.tmrw(&["auth", "list"]);
    assert!(before.out.contains("[anthropic]"), "{}", before.out);
    assert!(before.out.contains("[openai]"), "{}", before.out);
    assert!(before.out.contains("Found, not imported: codex"));

    let wrong = home.tmrw(&[
        "auth",
        "import",
        "--source",
        "codex",
        "--provider",
        "anthropic",
    ]);
    assert_eq!(wrong.code, Some(1));
    assert!(wrong.err.contains("--provider openai"), "{}", wrong.err);

    let imported = home.tmrw(&["auth", "import", "--source", "codex"]);
    assert_eq!(imported.code, Some(0), "{}", imported.err);
    assert!(
        imported.out.contains("Imported 'codex'"),
        "{}",
        imported.out
    );
    assert!(imported.out.contains("chatgpt (plus)"), "{}", imported.out);

    let status = home.tmrw(&["auth", "status", "--account", "codex"]);
    assert_eq!(status.code, Some(0), "{}", status.err);
    assert!(status.out.contains("provider: openai"), "{}", status.out);
    assert!(status.out.contains("subscription: chatgpt (plus)"));

    // The Anthropic side does not see it, and an import without a source finds nothing new.
    let anthropic = home.tmrw(&["auth", "list", "--provider", "anthropic"]);
    assert!(!anthropic.out.contains("codex"), "{}", anthropic.out);
    let openai = home.tmrw(&["auth", "list", "--provider", "openai"]);
    assert!(openai.out.starts_with("* codex"), "{}", openai.out);

    let out = home.tmrw(&["auth", "logout", "--account", "codex"]);
    assert_eq!(out.code, Some(0), "{}", out.err);
    assert_eq!(
        std::fs::read(home.path("home/.codex/auth.json")).unwrap(),
        origin
    );
}

#[test]
fn the_chatgpt_sign_in_is_refused_with_the_way_around_it() {
    let home = Home::new();
    let done = home.tmrw(&["login", "--provider", "openai"]);
    assert_eq!(done.code, Some(1));
    assert!(
        done.err.contains("auth import --source codex"),
        "{}",
        done.err
    );
}

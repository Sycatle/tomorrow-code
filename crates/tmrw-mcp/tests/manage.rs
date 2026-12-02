use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::{Value, json};
mod support;

use tmrw_mcp::{Command, Kind, Scope, Settings, run};

const FAKE: &str = env!("CARGO_BIN_EXE_tmrw-fake-mcp");

struct Project {
    dir: tempfile::TempDir,
}

struct Ran {
    code: i32,
    out: String,
    err: String,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        std::fs::create_dir(dir.path().join("home")).unwrap();
        Self { dir }
    }

    fn cwd(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn user_file(&self) -> PathBuf {
        self.dir.path().join("home/.claude.json")
    }

    fn json(&self, file: PathBuf) -> Value {
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    async fn run(&self, command: Command) -> Ran {
        let env = HashMap::from([(
            "HOME".to_string(),
            self.dir.path().join("home").display().to_string(),
        )]);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(command, Settings::new(self.cwd(), env), &mut out, &mut err)
            .await
            .unwrap();
        Ran {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }

    async fn add(&self, name: &str, scope: Scope) -> Ran {
        self.run(add(name, FAKE, &[], scope, Kind::Stdio)).await
    }
}

fn add(name: &str, command: &str, args: &[&str], scope: Scope, kind: Kind) -> Command {
    Command::Add {
        name: name.into(),
        command_or_url: command.into(),
        args: args.iter().map(ToString::to_string).collect(),
        scope,
        kind,
        env: Vec::new(),
        headers: Vec::new(),
    }
}

#[tokio::test]
async fn add_writes_each_scope_to_the_file_claude_code_uses() {
    let project = Project::new();
    std::fs::write(
        project.user_file(),
        json!({ "numStartups": 7, "projects": { "/other": { "allowedTools": [] } } }).to_string(),
    )
    .unwrap();

    let local = project
        .run(Command::Add {
            name: "db".into(),
            command_or_url: "npx".into(),
            args: vec!["-y".into(), "server".into()],
            scope: Scope::Local,
            kind: Kind::Stdio,
            env: vec!["TOKEN=a=b".into()],
            headers: Vec::new(),
        })
        .await;
    assert_eq!(local.code, 0, "{}", local.err);
    assert!(
        local
            .out
            .starts_with("Added stdio MCP server db with command: npx -y server to local config")
    );

    assert_eq!(project.add("everywhere", Scope::User).await.code, 0);
    assert_eq!(project.add("shared", Scope::Project).await.code, 0);

    let root = project.json(project.user_file());
    let cwd = project.cwd().display().to_string();
    assert_eq!(root["numStartups"], 7);
    assert_eq!(root["projects"]["/other"], json!({ "allowedTools": [] }));
    assert_eq!(
        root["projects"][&cwd]["mcpServers"]["db"],
        json!({ "type": "stdio", "command": "npx", "args": ["-y", "server"], "env": { "TOKEN": "a=b" } })
    );
    assert_eq!(root["mcpServers"]["everywhere"]["command"], FAKE);
    assert!(root["mcpServers"].get("db").is_none());
    let shared = project.json(project.cwd().join(".mcp.json"));
    assert_eq!(shared["mcpServers"]["shared"]["command"], FAKE);
}

#[tokio::test]
async fn a_new_user_file_is_private_and_a_new_project_file_is_shared() {
    let project = Project::new();
    project.add("a", Scope::User).await;
    project.add("b", Scope::Project).await;
    let mode = |file: PathBuf| std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(project.user_file()), 0o600);
    assert_eq!(mode(project.cwd().join(".mcp.json")), 0o644);
}

#[tokio::test]
async fn http_and_sse_servers_keep_their_headers() {
    let project = Project::new();
    let ran = project
        .run(Command::Add {
            name: "web".into(),
            command_or_url: "https://example.test/mcp".into(),
            args: Vec::new(),
            scope: Scope::Project,
            kind: Kind::Http,
            env: Vec::new(),
            headers: vec!["Authorization: Bearer ${TOKEN}".into()],
        })
        .await;
    assert_eq!(ran.code, 0, "{}", ran.err);
    assert_eq!(
        project.json(project.cwd().join(".mcp.json"))["mcpServers"]["web"],
        json!({
            "type": "http",
            "url": "https://example.test/mcp",
            "headers": { "Authorization": "Bearer ${TOKEN}" },
        })
    );

    let sse = project
        .run(add(
            "old",
            "https://example.test/sse",
            &[],
            Scope::Project,
            Kind::Sse,
        ))
        .await;
    assert_eq!(sse.code, 0, "{}", sse.err);
    assert_eq!(
        project.json(project.cwd().join(".mcp.json"))["mcpServers"]["old"]["type"],
        "sse"
    );
}

#[tokio::test]
async fn add_refuses_bad_input_without_writing() {
    let project = Project::new();
    assert_eq!(project.add("db", Scope::Project).await.code, 0);

    let twice = project.add("db", Scope::Project).await;
    assert_eq!(twice.code, 1);
    assert_eq!(
        twice.err,
        "MCP server db already exists in project config\n"
    );

    let name = project.add("bad name", Scope::Project).await;
    assert_eq!(name.code, 1);
    assert!(
        name.err.starts_with("Invalid name bad name"),
        "{}",
        name.err
    );

    let env = project
        .run(Command::Add {
            name: "x".into(),
            command_or_url: "cmd".into(),
            args: Vec::new(),
            scope: Scope::Project,
            kind: Kind::Stdio,
            env: vec!["NOEQUALS".into()],
            headers: Vec::new(),
        })
        .await;
    assert_eq!(env.code, 1);
    assert!(
        env.err
            .contains("Invalid environment variable format: NOEQUALS"),
        "{}",
        env.err
    );

    let args = project
        .run(add(
            "y",
            "https://example.test",
            &["extra"],
            Scope::Project,
            Kind::Http,
        ))
        .await;
    assert_eq!(args.code, 1);
    assert!(args.err.contains("Unexpected arguments"), "{}", args.err);

    let servers = project.json(project.cwd().join(".mcp.json"))["mcpServers"].clone();
    assert_eq!(servers.as_object().unwrap().len(), 1);
}

#[tokio::test]
async fn add_json_validates_then_writes_the_entry_as_given() {
    let project = Project::new();
    let entry =
        json!({ "type": "http", "url": "https://example.test/mcp", "headers": { "X": "1" } });
    let ran = project
        .run(Command::AddJson {
            name: "web".into(),
            json: entry.to_string(),
            scope: Scope::User,
        })
        .await;
    assert_eq!(ran.code, 0, "{}", ran.err);
    assert_eq!(
        project.json(project.user_file())["mcpServers"]["web"],
        entry
    );

    for bad in ["{not json", r#"{"type":"carrier-pigeon"}"#] {
        let ran = project
            .run(Command::AddJson {
                name: "bad".into(),
                json: bad.into(),
                scope: Scope::User,
            })
            .await;
        assert_eq!(ran.code, 1, "{bad}");
        assert!(ran.err.starts_with("Invalid"), "{}", ran.err);
    }
    assert!(
        project.json(project.user_file())["mcpServers"]
            .get("bad")
            .is_none()
    );
}

#[tokio::test]
async fn list_and_get_connect_to_the_servers_and_say_where_they_are_declared() {
    let project = Project::new();
    let empty = project.run(Command::List).await;
    assert_eq!(empty.code, 0);
    assert!(
        empty.out.starts_with("No MCP servers configured"),
        "{}",
        empty.out
    );

    project.add("good", Scope::Project).await;
    project
        .run(add(
            "bad",
            "/nonexistent/tmrw-server",
            &[],
            Scope::User,
            Kind::Stdio,
        ))
        .await;

    let list = project.run(Command::List).await;
    assert_eq!(list.code, 0, "{}", list.err);
    assert!(
        list.out
            .contains("bad: /nonexistent/tmrw-server - ✗ Failed to connect"),
        "{}",
        list.out
    );
    assert!(
        list.out.contains(&format!("good: {FAKE} - ✓ Connected")),
        "{}",
        list.out
    );

    let get = project
        .run(Command::Get {
            name: "good".into(),
        })
        .await;
    assert_eq!(get.code, 0, "{}", get.err);
    assert!(
        get.out
            .contains("Scope: Project config (shared via .mcp.json)"),
        "{}",
        get.out
    );
    assert!(get.out.contains("Status: ✓ Connected"), "{}", get.out);
    assert!(get.out.contains(&format!("Command: {FAKE}")), "{}", get.out);
    assert!(
        get.out.contains("tmrw mcp remove \"good\" -s project"),
        "{}",
        get.out
    );

    let missing = project
        .run(Command::Get {
            name: "nope".into(),
        })
        .await;
    assert_eq!(missing.code, 1);
    assert_eq!(missing.err, "No MCP server found with name: nope\n");
}

#[tokio::test]
async fn remove_needs_a_scope_when_the_name_is_in_several() {
    let project = Project::new();
    project.add("db", Scope::Local).await;
    project.add("db", Scope::User).await;
    project.add("keep", Scope::User).await;

    let ambiguous = project
        .run(Command::Remove {
            name: "db".into(),
            scope: None,
        })
        .await;
    assert_eq!(ambiguous.code, 1);
    assert!(
        ambiguous.err.contains("exists in multiple scopes"),
        "{}",
        ambiguous.err
    );
    assert!(
        ambiguous.err.contains("tmrw mcp remove \"db\" -s local"),
        "{}",
        ambiguous.err
    );
    assert!(
        ambiguous.err.contains("tmrw mcp remove \"db\" -s user"),
        "{}",
        ambiguous.err
    );

    let wrong = project
        .run(Command::Remove {
            name: "db".into(),
            scope: Some(Scope::Project),
        })
        .await;
    assert_eq!(
        wrong.err,
        "No project config MCP server found with name: db\n"
    );

    let local = project
        .run(Command::Remove {
            name: "db".into(),
            scope: Some(Scope::Local),
        })
        .await;
    assert_eq!(local.code, 0, "{}", local.err);
    assert!(
        local
            .out
            .starts_with("Removed MCP server db from local config"),
        "{}",
        local.out
    );

    let only = project
        .run(Command::Remove {
            name: "db".into(),
            scope: None,
        })
        .await;
    assert_eq!(only.code, 0, "{}", only.err);
    let root = project.json(project.user_file());
    assert!(root["mcpServers"].get("db").is_none());
    assert!(root["mcpServers"].get("keep").is_some());

    let gone = project
        .run(Command::Remove {
            name: "db".into(),
            scope: None,
        })
        .await;
    assert_eq!(gone.err, "No MCP server found with name: db\n");
}

#[tokio::test]
async fn reset_project_choices_forgets_the_local_choices_and_names_those_still_rejected() {
    let project = Project::new();
    let cwd = project.cwd();
    std::fs::write(
        cwd.join(".mcp.json"),
        json!({ "mcpServers": {
            "a": { "command": FAKE },
            "b": { "command": FAKE },
            "c": { "command": FAKE },
        } })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir(cwd.join(".claude")).unwrap();
    std::fs::write(
        cwd.join(".claude/settings.local.json"),
        json!({ "disabledMcpjsonServers": ["a"], "enabledMcpjsonServers": ["b"], "model": "x" })
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        cwd.join(".claude/settings.json"),
        json!({ "disabledMcpjsonServers": ["c"] }).to_string(),
    )
    .unwrap();
    let key = cwd.display().to_string();
    std::fs::write(
        project.user_file(),
        json!({ "projects": { key.clone(): {
            "enableAllProjectMcpServers": true,
            "disabledMcpjsonServers": ["b"],
            "disabledMcpServers": ["d"],
        } } })
        .to_string(),
    )
    .unwrap();

    let reset = project.run(Command::ResetProjectChoices).await;
    assert_eq!(reset.code, 0, "{}", reset.err);
    assert_eq!(
        reset.out,
        "Project-scoped (.mcp.json) server approvals and rejections stored for this project have \
         been reset.\n1 server (c) remains rejected by other settings and will not prompt.\n"
    );
    assert_eq!(
        project.json(cwd.join(".claude/settings.local.json")),
        json!({ "model": "x" })
    );
    assert_eq!(
        project.json(project.user_file())["projects"][&key],
        json!({ "disabledMcpServers": ["d"] })
    );
    // Nothing left to forget: the files are not touched.
    let again = project.run(Command::ResetProjectChoices).await;
    assert_eq!(again.code, 0, "{}", again.err);
}

#[tokio::test]
async fn debug_shows_what_a_server_answered_or_why_it_failed() {
    let project = Project::new();
    project.add("good", Scope::Project).await;
    project
        .run(add(
            "bad",
            "/nonexistent/tmrw-server",
            &[],
            Scope::User,
            Kind::Stdio,
        ))
        .await;

    let good = project
        .run(Command::Debug {
            name: "good".into(),
        })
        .await;
    assert_eq!(good.code, 0, "{}", good.err);
    for line in [
        "MCP server good\n",
        "  Scope: Project config (shared via .mcp.json)\n",
        "✓ Connected in ",
        "  Server: fake 1 (protocol ",
        "  Capabilities: tools, resources\n",
        "  Tools (6): echo, pid, crash, big, fail, approve\n",
        "  Resources (3): fake://notes, fake://logo, ui://fake/panel\n",
    ] {
        assert!(good.out.contains(line), "{line:?} in {}", good.out);
    }

    let bad = project.run(Command::Debug { name: "bad".into() }).await;
    assert_eq!(bad.code, 1);
    assert!(
        bad.out
            .contains("✗ Failed to connect: cannot start `/nonexistent/tmrw-server`"),
        "{}",
        bad.out
    );
    let missing = project
        .run(Command::Debug {
            name: "nope".into(),
        })
        .await;
    assert_eq!(missing.err, "No MCP server found with name: nope\n");
}

#[tokio::test]
async fn debug_shows_the_configuration_as_written_not_its_secrets() {
    let project = Project::new();
    let added = project
        .run(Command::AddJson {
            name: "web".into(),
            json: json!({ "type": "http", "url": "http://127.0.0.1:9/mcp",
                          "headers": { "Authorization": "Bearer ${TOKEN}" } })
            .to_string(),
            scope: Scope::Project,
        })
        .await;
    assert_eq!(added.code, 0, "{}", added.err);
    let env = HashMap::from([
        (
            "HOME".to_string(),
            project.dir.path().join("home").display().to_string(),
        ),
        ("TOKEN".to_string(), "s3cret".to_string()),
    ]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut settings = Settings::new(project.cwd(), env);
    settings.env.insert("MCP_TIMEOUT".into(), "2000".into());
    run(
        Command::Debug { name: "web".into() },
        settings,
        &mut out,
        &mut err,
    )
    .await
    .unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("Authorization: Bearer ${TOKEN}"), "{out}");
    assert!(!out.contains("s3cret"), "{out}");
}

/// A browser that follows the authorization at once, as a user who approves.
struct Approving;

impl tmrw_mcp::Browser for Approving {
    fn open(&self, url: &str) -> bool {
        let url = url.to_owned();
        tokio::spawn(async move {
            let _ = reqwest::get(url).await;
        });
        true
    }
}

#[tokio::test]
async fn login_and_logout_keep_and_forget_the_credentials_of_a_server() {
    let server = support::HttpServer::with_oauth().await;
    let project = Project::new();
    project
        .run(Command::AddJson {
            name: "legacy".into(),
            json: json!({ "type": "sse", "url": format!("{}/sse", server.url) }).to_string(),
            scope: Scope::Project,
        })
        .await;
    project.add("local", Scope::Project).await;
    let home = project.dir.path().join("home");
    let ran = |command: Command| {
        let env = HashMap::from([("HOME".to_string(), home.display().to_string())]);
        let mut settings = Settings::new(project.cwd(), env);
        settings.browser = std::sync::Arc::new(Approving);
        async move {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = run(command, settings, &mut out, &mut err).await.unwrap();
            (
                code,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            )
        }
    };

    let before = ran(Command::Get {
        name: "legacy".into(),
    })
    .await;
    assert!(
        before.1.contains("Status: ! Needs authentication"),
        "{}",
        before.1
    );
    let login = ran(Command::Login {
        name: "legacy".into(),
        open_browser: true,
    })
    .await;
    assert_eq!(login.0, 0, "{login:?}");
    assert!(
        login
            .1
            .starts_with("Starting authentication for \"legacy\"\u{2026}\n"),
        "{}",
        login.1
    );
    assert!(
        login
            .1
            .ends_with("Authenticated with \"legacy\". Its tools are now available in tmrw.\n"),
        "{}",
        login.1
    );
    let after = ran(Command::Get {
        name: "legacy".into(),
    })
    .await;
    assert!(after.1.contains("Status: ✓ Connected"), "{}", after.1);
    let debug = ran(Command::Debug {
        name: "legacy".into(),
    })
    .await;
    assert!(debug.1.contains("OAuth: credentials kept"), "{}", debug.1);
    assert!(!debug.1.contains(support::TOKEN), "{}", debug.1);

    let logout = ran(Command::Logout {
        name: "legacy".into(),
    })
    .await;
    assert_eq!(
        logout.1,
        "Signed out of \"legacy\". Run `tmrw mcp login legacy` to authenticate again.\n"
    );
    let gone = ran(Command::Get {
        name: "legacy".into(),
    })
    .await;
    assert!(gone.1.contains("Needs authentication"), "{}", gone.1);
    let stdio = ran(Command::Logout {
        name: "local".into(),
    })
    .await;
    assert_eq!(
        stdio.2,
        "\"local\" doesn't use OAuth \u{2014} there are no stored credentials to clear.\n"
    );
    let unsupported = ran(Command::Login {
        name: "local".into(),
        open_browser: false,
    })
    .await;
    assert_eq!(unsupported.0, 1);
}

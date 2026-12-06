mod support;

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::HttpServer;
use tmrw_mcp::{
    ListMcpResources, Manager, ReadMcpResource, Scope, Settings, Status, WaitForMcpServers,
};
use tmrw_tools::Tool;

const FAKE: &str = env!("CARGO_BIN_EXE_tmrw-fake-mcp");

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        std::fs::create_dir(dir.path().join("home")).unwrap();
        Self { dir }
    }

    fn cwd(&self) -> std::path::PathBuf {
        self.dir.path().join("work")
    }

    fn home(&self) -> std::path::PathBuf {
        self.dir.path().join("home")
    }

    fn write(&self, file: &Path, value: Value) {
        std::fs::write(file, value.to_string()).unwrap();
    }

    fn settings(&self, vars: &[(&str, &str)]) -> Settings {
        let mut env = HashMap::from([("HOME".to_string(), self.home().display().to_string())]);
        env.extend(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let mut settings = Settings::new(self.cwd(), env);
        settings.reconnect_delays = vec![
            Duration::from_millis(50),
            Duration::from_millis(100),
            Duration::from_millis(150),
        ];
        settings
    }

    fn mcp_json(&self, servers: Value) {
        self.write(
            &self.cwd().join(".mcp.json"),
            json!({ "mcpServers": servers }),
        );
    }
}

fn stdio(env: Value) -> Value {
    json!({ "type": "stdio", "command": FAKE, "args": [], "env": env })
}

async fn ask(control: &tmrw_mcp::Control, args: &str) -> String {
    control.command(args, &mut |_| {}).await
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

async fn call(manager: &Manager, tool: &str, input: Value) -> Result<String, String> {
    let tools = manager.tools();
    let tool = tools
        .iter()
        .find(|candidate| candidate.spec().name == tool)
        .unwrap_or_else(|| panic!("no tool {tool}"));
    tool.call(input).await
}

#[tokio::test]
async fn a_stdio_server_is_joined_and_its_tools_are_named_mcp_server_tool() {
    let project = Project::new();
    project.mcp_json(json!({ "fake": stdio(json!({})) }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();

    assert_eq!(manager.status("fake"), Some(Status::Connected));
    let names = manager
        .tools()
        .iter()
        .map(|tool| tool.spec().name)
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "mcp__fake__approve",
            "mcp__fake__big",
            "mcp__fake__crash",
            "mcp__fake__echo",
            "mcp__fake__fail",
            "mcp__fake__pid"
        ]
    );
    assert_eq!(
        call(&manager, "mcp__fake__echo", json!({ "text": "hi" })).await,
        Ok("echo: hi".into())
    );
    assert_eq!(
        call(&manager, "mcp__fake__fail", json!({})).await,
        Err("nope".into())
    );
    assert!(manager.note().unwrap().contains("fake"));
    manager.shutdown().await;
}

#[tokio::test]
async fn a_server_with_fifty_tools_lists_them_all() {
    let project = Project::new();
    project.mcp_json(json!({ "big": stdio(json!({ "FAKE_MCP_TOOLS": "44" })) }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    assert_eq!(manager.tools().len(), 50);
    manager.shutdown().await;
}

#[tokio::test]
async fn scopes_merge_with_local_over_project_over_user() {
    let project = Project::new();
    let cwd = project.cwd().display().to_string();
    project.write(
        &project.home().join(".claude.json"),
        json!({
            "mcpServers": {
                "shared": stdio(json!({ "FAKE_MCP_TOOLS": "1" })),
                "only-user": stdio(json!({})),
            },
            "projects": {
                cwd: { "mcpServers": {
                    "shared": stdio(json!({ "FAKE_MCP_TOOLS": "3" })),
                    "only-local": stdio(json!({})),
                } },
                "/somewhere/else": { "mcpServers": { "other-project": stdio(json!({})) } },
            },
        }),
    );
    project.mcp_json(json!({
        "only-project": stdio(json!({})),
        "only-user": stdio(json!({ "FAKE_MCP_TOOLS": "2" })),
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();

    let servers = manager
        .servers()
        .into_iter()
        .map(|server| (server.name, server.scope.name(), server.status))
        .collect::<Vec<_>>();
    assert_eq!(
        servers,
        [
            ("only-local".to_string(), "local", Status::Connected),
            ("only-project".to_string(), "project", Status::Connected),
            ("only-user".to_string(), "project", Status::Connected),
            ("shared".to_string(), "local", Status::Connected),
        ]
    );
    let shared = manager
        .tools()
        .iter()
        .filter(|tool| tool.spec().name.starts_with("mcp__shared__"))
        .count();
    assert_eq!(shared, 6 + 3);
    manager.shutdown().await;
}

#[tokio::test]
async fn mcp_config_adds_servers_and_strict_drops_the_others() {
    let project = Project::new();
    project.mcp_json(json!({ "from-file": stdio(json!({})) }));
    let config_file = project.dir.path().join("extra.json");
    project.write(
        &config_file,
        json!({ "mcpServers": { "from-path": stdio(json!({})) } }),
    );
    let inline = json!({ "mcpServers": { "inline": stdio(json!({})) } }).to_string();

    let mut settings = project.settings(&[]);
    settings.config = vec![config_file.display().to_string(), inline.clone()];
    let manager = Manager::start(settings).await.unwrap();
    let names = |manager: &Manager| {
        manager
            .servers()
            .into_iter()
            .map(|server| (server.name, server.scope))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&manager),
        [
            ("from-file".to_string(), Scope::Project),
            ("from-path".to_string(), Scope::Dynamic),
            ("inline".to_string(), Scope::Dynamic),
        ]
    );
    manager.shutdown().await;

    let mut strict = project.settings(&[]);
    strict.config = vec![inline];
    strict.strict = true;
    let manager = Manager::start(strict).await.unwrap();
    assert_eq!(names(&manager), [("inline".to_string(), Scope::Dynamic)]);
    manager.shutdown().await;

    let mut broken = project.settings(&[]);
    broken.config = vec![
        project
            .dir
            .path()
            .join("missing.json")
            .display()
            .to_string(),
    ];
    let error = Manager::start(broken).await.err().unwrap();
    assert!(error.starts_with("Invalid MCP configuration"), "{error}");
}

#[tokio::test]
async fn variables_are_expanded_with_defaults_and_a_missing_one_fails_only_its_server() {
    let project = Project::new();
    project.mcp_json(json!({
        "expanded": {
            "command": "${FAKE_BIN}",
            "args": ["${ARG:-ignored}"],
            "env": { "FAKE_MCP_TOOLS": "${COUNT:-2}" },
        },
        "broken": { "command": "${NOT_SET}" },
    }));
    let manager = Manager::start(project.settings(&[("FAKE_BIN", FAKE)]))
        .await
        .unwrap();
    assert_eq!(manager.status("expanded"), Some(Status::Connected));
    assert_eq!(manager.tools().len(), 8);
    assert_eq!(
        manager.status("broken"),
        Some(Status::Failed(
            "Missing environment variables: NOT_SET".into()
        ))
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn mcp_timeout_bounds_a_server_that_never_answers() {
    let project = Project::new();
    project.mcp_json(json!({ "mute": { "command": "sleep", "args": ["30"] } }));
    let started = Instant::now();
    let manager = Manager::start(project.settings(&[("MCP_TIMEOUT", "300")]))
        .await
        .unwrap();
    // Far below the 30 s the server would hold a start that ignored the bound.
    assert!(started.elapsed() < Duration::from_secs(20));
    let Some(Status::Failed(why)) = manager.status("mute") else {
        panic!("the server should have failed");
    };
    assert!(why.contains("timed out after 300 ms"), "{why}");
    manager.shutdown().await;
}

#[tokio::test]
async fn launch_returns_at_once_and_the_tools_arrive_as_the_servers_answer() {
    let project = Project::new();
    project.mcp_json(json!({
        "fast": stdio(json!({})),
        "slow": { "command": "sleep", "args": ["30"] },
    }));
    // Long enough for `fast` to connect on a loaded machine.
    let manager = Manager::launch(project.settings(&[("MCP_TIMEOUT", "5000")])).unwrap();
    let roster = manager.roster();
    // Neither server has answered yet: the launch waited for none.
    assert_eq!(roster.pending(), 2);
    assert!(manager.tools().is_empty());
    let note = manager.note().unwrap();
    assert!(note.contains("declared: fast, slow"), "{note}");

    let mut changes = roster.changes();
    while roster.status("fast") != Some(Status::Connected) || roster.tools().is_empty() {
        changes.changed().await.unwrap();
    }
    assert_eq!(roster.status("slow"), Some(Status::Connecting));
    assert_eq!(roster.pending(), 1);
    let arrived = roster.tools_after(0);
    assert!(
        arrived
            .iter()
            .all(|tool| tool.spec().name.starts_with("mcp__fast__"))
    );
    assert_eq!(roster.tools_after(arrived.len()).len(), 0);

    manager.settled().await;
    let Some(Status::Failed(why)) = roster.status("slow") else {
        panic!("the slow server should have timed out");
    };
    assert!(why.contains("timed out after 5000 ms"), "{why}");
    assert_eq!(roster.pending(), 0);
    assert_eq!(manager.note().unwrap(), note);
    manager.shutdown().await;
}

#[tokio::test]
async fn shutdown_ends_a_server_that_is_still_connecting() {
    let project = Project::new();
    project.mcp_json(json!({ "slow": { "command": "sleep", "args": ["30"] } }));
    let manager = Manager::launch(project.settings(&[])).unwrap();
    let roster = manager.roster();
    assert_eq!(roster.status("slow"), Some(Status::Connecting));

    let started = Instant::now();
    manager.shutdown().await;

    // Far below the 30 s of the server.
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(roster.status("slow"), Some(Status::Disabled));
    assert_eq!(roster.pending(), 0);
}

#[tokio::test]
async fn a_command_that_cannot_start_says_so() {
    let project = Project::new();
    project.mcp_json(json!({ "ghost": { "command": "/nonexistent/tmrw-server" } }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    let Some(Status::Failed(why)) = manager.status("ghost") else {
        panic!("the server should have failed");
    };
    assert!(
        why.contains("cannot start `/nonexistent/tmrw-server`"),
        "{why}"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn streamable_http_and_legacy_sse_servers_are_joined_with_their_headers() {
    let server = HttpServer::start(0).await;
    let project = Project::new();
    project.mcp_json(json!({
        "web": {
            "type": "http",
            "url": format!("{}/mcp", server.url),
            "headers": { "Authorization": "Bearer ${API_TOKEN}" },
        },
        "legacy": {
            "type": "sse",
            "url": format!("{}/sse", server.url),
            "headers": { "X-Team": "${TEAM:-blue}" },
        },
    }));
    let manager = Manager::start(project.settings(&[("API_TOKEN", "s3cret")]))
        .await
        .unwrap();
    assert_eq!(manager.status("web"), Some(Status::Connected));
    assert_eq!(manager.status("legacy"), Some(Status::Connected));

    assert_eq!(
        call(&manager, "mcp__web__echo", json!({ "text": "http" })).await,
        Ok("echo: http".into())
    );
    assert_eq!(
        call(&manager, "mcp__legacy__echo", json!({ "text": "sse" })).await,
        Ok("echo: sse".into())
    );
    let requests = server.requests();
    let carries = |path: &str, name: &str, value: &str| {
        let on_path = requests
            .iter()
            .filter(|request| request.path.starts_with(path))
            .collect::<Vec<_>>();
        !on_path.is_empty()
            && on_path
                .iter()
                .all(|request| request.headers.get(name).map(String::as_str) == Some(value))
    };
    assert!(carries("/mcp", "authorization", "Bearer s3cret"));
    assert!(carries("/sse", "x-team", "blue"));
    assert!(carries("/messages", "x-team", "blue"));
    manager.shutdown().await;
}

#[tokio::test]
async fn headers_helper_output_is_added_to_the_headers() {
    let server = HttpServer::start(0).await;
    let project = Project::new();
    project.mcp_json(json!({
        "web": {
            "type": "http",
            "url": format!("{}/mcp", server.url),
            "headersHelper": "echo '{\"X-Dynamic\": \"'$CLAUDE_CODE_MCP_SERVER_NAME'\"}'",
        },
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    assert_eq!(manager.status("web"), Some(Status::Connected));
    let sent = server.requests();
    assert!(
        sent.iter()
            .any(|request| request.headers.get("x-dynamic").map(String::as_str) == Some("web"))
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn output_is_cut_into_a_file_beyond_the_limits() {
    let project = Project::new();
    project.mcp_json(json!({ "fake": stdio(json!({})) }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();

    // 120 000 characters is 30 000 tokens, over both limits.
    let big = call(&manager, "mcp__fake__big", json!({ "size": 120_000 }))
        .await
        .unwrap();
    assert!(big.len() < 3_000, "{}", big.len());
    assert!(big.contains("about 30000 tokens"), "{big}");
    let path = big
        .split("saved in ")
        .nth(1)
        .and_then(|rest| rest.split(". Read it").next())
        .unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap().len(), 120_000);
    assert!(big.contains("narrower arguments"));

    // 60 000 characters is 15 000 tokens: still over the 50 000 characters limit.
    let medium = call(&manager, "mcp__fake__big", json!({ "size": 60_000 }))
        .await
        .unwrap();
    assert!(medium.contains("saved in "), "{medium}");

    let small = call(&manager, "mcp__fake__big", json!({ "size": 10_000 }))
        .await
        .unwrap();
    assert_eq!(small.len(), 10_000);
    manager.shutdown().await;
}

fn starts(log: &Path) -> usize {
    std::fs::read_to_string(log).map_or(0, |text| text.lines().count())
}

/// Waits for `check` to hold. The deadline is far from what a run takes, so that a loaded machine
/// does not miss it; a check that never holds still fails.
async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("never happened: {what}");
}

#[tokio::test]
async fn a_stdio_server_that_dies_is_reconnected() {
    let project = Project::new();
    let log = project.dir.path().join("starts.log");
    project.mcp_json(json!({
        "fake": stdio(json!({ "FAKE_MCP_LOG": log.display().to_string() })),
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    let before = call(&manager, "mcp__fake__pid", json!({})).await.unwrap();

    call(&manager, "mcp__fake__crash", json!({})).await.unwrap();
    eventually("the server comes back", || {
        manager.status("fake") == Some(Status::Connected) && starts(&log) == 2
    })
    .await;
    let after = call(&manager, "mcp__fake__pid", json!({})).await.unwrap();
    assert_ne!(before, after);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_call_while_a_dead_server_restarts_waits_for_it_and_the_status_tells_the_attempt() {
    let project = Project::new();
    let log = project.dir.path().join("starts.log");
    project.mcp_json(json!({
        "fake": stdio(json!({ "FAKE_MCP_LOG": log.display().to_string() })),
    }));
    let mut settings = project.settings(&[]);
    settings.reconnect_delays = vec![Duration::from_millis(500)];
    let manager = Manager::start(settings).await.unwrap();

    call(&manager, "mcp__fake__crash", json!({})).await.unwrap();
    eventually("the server is restarting", || {
        matches!(
            manager.status("fake"),
            Some(Status::Reconnecting { attempt: 1, .. })
        )
    })
    .await;
    assert!(
        manager
            .tools()
            .iter()
            .any(|tool| tool.spec().name == "mcp__fake__echo"),
        "the tools stay while the server restarts"
    );
    assert_eq!(
        call(&manager, "mcp__fake__echo", json!({ "text": "back" })).await,
        Ok("echo: back".into())
    );
    assert_eq!(manager.status("fake"), Some(Status::Connected));
    assert_eq!(starts(&log), 2);
    manager.shutdown().await;
}

#[tokio::test]
async fn an_http_server_whose_transport_closes_is_joined_again() {
    let server = HttpServer::start(0).await;
    let project = Project::new();
    project.mcp_json(json!({
        "legacy": { "type": "sse", "url": format!("{}/sse", server.url) },
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    assert_eq!(manager.status("legacy"), Some(Status::Connected));

    server.requests();
    server.close_stream();
    let mut joined_again = false;
    eventually("the server is joined again", || {
        joined_again |= server
            .requests()
            .iter()
            .any(|request| request.path == "/sse");
        joined_again && manager.status("legacy") == Some(Status::Connected)
    })
    .await;
    assert_eq!(
        call(&manager, "mcp__legacy__echo", json!({ "text": "again" })).await,
        Ok("echo: again".into())
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn three_attempts_follow_the_delays_then_the_server_stays_failed() {
    let project = Project::new();
    let log = project.dir.path().join("starts.log");
    project.mcp_json(json!({
        "fake": stdio(json!({
            "FAKE_MCP_LOG": log.display().to_string(),
            "FAKE_MCP_ONCE": "1",
        })),
    }));
    let mut settings = project.settings(&[]);
    settings.reconnect_delays = vec![
        Duration::from_millis(200),
        Duration::from_millis(400),
        Duration::from_millis(600),
    ];
    let manager = Manager::start(settings).await.unwrap();

    let crashed = Instant::now();
    call(&manager, "mcp__fake__crash", json!({})).await.unwrap();
    eventually("the attempts run out", || {
        matches!(manager.status("fake"), Some(Status::Failed(_)))
    })
    .await;
    assert!(
        crashed.elapsed() >= Duration::from_millis(1_200),
        "{:?}",
        crashed.elapsed()
    );
    // The first start, then three attempts.
    assert_eq!(starts(&log), 4);
    let Some(Status::Failed(why)) = manager.status("fake") else {
        unreachable!()
    };
    assert!(why.contains("3 attempts"), "{why}");
    assert!(why.contains("refusing to start twice"), "{why}");
    let refused = call(&manager, "mcp__fake__echo", json!({}))
        .await
        .unwrap_err();
    assert!(refused.contains("is not connected"), "{refused}");
    manager.shutdown().await;
}

#[tokio::test]
async fn a_server_cut_on_purpose_stays_cut() {
    let project = Project::new();
    let log = project.dir.path().join("starts.log");
    project.mcp_json(json!({
        "fake": stdio(json!({ "FAKE_MCP_LOG": log.display().to_string() })),
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    manager.disable("fake");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(manager.status("fake"), Some(Status::Disabled));
    assert_eq!(starts(&log), 1);
    let refused = call(&manager, "mcp__fake__echo", json!({}))
        .await
        .unwrap_err();
    assert!(refused.contains("disabled"), "{refused}");
    manager.shutdown().await;
}

#[tokio::test]
async fn servers_whose_names_normalize_alike_keep_the_first_and_the_other_says_why() {
    let project = Project::new();
    project.mcp_json(json!({
        "a.b": stdio(json!({})),
        "a_b": stdio(json!({})),
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();

    assert_eq!(manager.status("a.b"), Some(Status::Connected));
    let Some(Status::Failed(why)) = manager.status("a_b") else {
        panic!("the second server should be left out");
    };
    assert!(why.contains("`a_b`") && why.contains("`a.b`"), "{why}");
    assert!(
        manager
            .tools()
            .iter()
            .all(|tool| tool.spec().name.starts_with("mcp__a_b__"))
    );
    assert_eq!(manager.tools().len(), 6);
    assert_eq!(manager.roster().pending(), 0);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_server_that_cannot_start_does_not_take_the_prefix_of_a_valid_one() {
    let project = Project::new();
    project.mcp_json(json!({
        "a.b": { "command": "${NOT_SET}" },
        "a_b": stdio(json!({})),
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();

    assert_eq!(manager.status("a_b"), Some(Status::Connected));
    assert_eq!(
        manager.status("a.b"),
        Some(Status::Failed(
            "Missing environment variables: NOT_SET".into()
        ))
    );
    assert_eq!(manager.tools().len(), 6);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_server_name_that_could_be_read_as_another_server_and_tool_is_refused() {
    let project = Project::new();
    project.mcp_json(json!({
        "a": stdio(json!({})),
        "a__b": stdio(json!({})),
        "a_": stdio(json!({})),
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();

    assert_eq!(manager.status("a"), Some(Status::Connected));
    for name in ["a__b", "a_"] {
        let Some(Status::Failed(why)) = manager.status(name) else {
            panic!("{name} should be refused");
        };
        assert!(why.contains(&format!("`{name}`")), "{why}");
    }
    assert!(
        manager
            .tools()
            .iter()
            .all(|tool| tool.spec().name.starts_with("mcp__a__"))
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn resources_are_listed_with_their_server_and_read_by_uri() {
    let project = Project::new();
    project.mcp_json(json!({
        "fake": stdio(json!({})),
        "plain": stdio(json!({ "FAKE_MCP_NO_RESOURCES": "1" })),
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    let roster = manager.roster();
    assert!(roster.offers_resources());
    let list = ListMcpResources::new(roster.clone());
    let read = ReadMcpResource::new(roster);

    let listed = list.call(json!({})).await.unwrap();
    assert_eq!(
        listed,
        concat!(
            r#"[{"uri":"fake://notes","name":"notes","description":"Some notes","#,
            r#""mimeType":"text/plain","server":"fake"},"#,
            r#"{"uri":"fake://logo","name":"logo","mimeType":"image/png","server":"fake"}]"#
        ),
        "the interface of an MCP App is left out"
    );
    assert_eq!(
        list.call(json!({ "server": "plain" })).await.unwrap(),
        "No resources found. MCP servers may still provide tools even if they have no resources."
    );
    assert_eq!(
        list.call(json!({ "server": "ghost" })).await.unwrap_err(),
        "Server \"ghost\" not found. Available servers: fake, plain"
    );

    let notes = json!({ "server": "fake", "uri": "fake://notes" });
    assert_eq!(
        read.call(notes).await.unwrap(),
        r#"{"contents":[{"uri":"fake://notes","mimeType":"text/plain","text":"the notes"}]}"#
    );
    let logo = read
        .call(json!({ "server": "fake", "uri": "fake://logo" }))
        .await
        .unwrap();
    let logo: Value = serde_json::from_str(&logo).unwrap();
    let saved = logo["contents"][0]["blobSavedTo"].as_str().unwrap();
    assert!(saved.ends_with(".png"), "{saved}");
    assert_eq!(std::fs::read(saved).unwrap(), b"\x89PNG\r\n\x1a\n".to_vec());
    assert_eq!(
        logo["contents"][0]["text"],
        format!(
            "[Resource from fake at fake://logo] Binary content (image/png, 8 bytes) saved to {saved}"
        )
    );
    assert_eq!(
        read.call(json!({ "server": "fake", "uri": "fake://gone" }))
            .await
            .unwrap(),
        "Resource not found: fake://gone \u{2014} it may have been deleted or the URI is stale. \
         Re-run ListMcpResourcesTool to refresh."
    );
    assert_eq!(
        read.call(json!({ "server": "plain", "uri": "fake://notes" }))
            .await
            .unwrap_err(),
        "Server \"plain\" does not support resources"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn wait_for_mcp_servers_waits_for_those_still_connecting() {
    let project = Project::new();
    project.mcp_json(json!({
        "fast": stdio(json!({})),
        // Silent for a second, then gone: it fails by itself, whatever the machine's load.
        "slow": { "command": "sleep", "args": ["1"] },
    }));
    let manager = Manager::launch(project.settings(&[])).unwrap();
    let wait = WaitForMcpServers::new(manager.roster());
    assert!(wait.is_needed());

    // The call waits for `slow` to fail, not only for `fast`.
    let report = wait.call(json!({})).await.unwrap_err();
    assert_eq!(
        report,
        "ready: false\n\
         Connected (their tools are now available \u{2014} call them directly): fast\n\
         Failed to connect: slow"
    );
    assert!(!wait.is_needed());
    assert_eq!(
        wait.call(json!({ "servers": ["fast"] })).await.unwrap(),
        "ready: true\nConnected (their tools are now available \u{2014} call them directly): fast"
    );
    assert_eq!(
        wait.call(json!({ "servers": ["ghost"] }))
            .await
            .unwrap_err(),
        "ready: false\nUnknown (no MCP server with this name is configured): ghost"
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn rejected_project_servers_and_those_disabled_with_mcp_disable_stay_off() {
    let project = Project::new();
    let log = project.dir.path().join("starts.log");
    let logged = || stdio(json!({ "FAKE_MCP_LOG": log.display().to_string() }));
    project.mcp_json(json!({ "rejected": logged(), "kept": logged() }));
    std::fs::create_dir(project.cwd().join(".claude")).unwrap();
    project.write(
        &project.cwd().join(".claude/settings.json"),
        json!({ "disabledMcpjsonServers": ["rejected"] }),
    );
    let cwd = project.cwd().display().to_string();
    project.write(
        &project.home().join(".claude.json"),
        json!({
            "mcpServers": { "cut": logged() },
            "projects": { cwd: { "disabledMcpServers": ["cut"] } },
        }),
    );

    let manager = Manager::start(project.settings(&[])).await.unwrap();
    assert_eq!(manager.status("rejected"), Some(Status::Disabled));
    assert_eq!(manager.status("cut"), Some(Status::Disabled));
    assert_eq!(manager.status("kept"), Some(Status::Connected));
    assert_eq!(starts(&log), 1);
    manager.shutdown().await;
}

#[tokio::test]
async fn mcp_reconnects_enables_and_disables_servers_and_keeps_the_choice() {
    let project = Project::new();
    project.mcp_json(json!({
        "fake": stdio(json!({})),
        "broken": { "command": "/nonexistent/tmrw-server" },
    }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    let control = manager.control();
    let listing = ask(&control, "").await;
    assert!(
        listing.starts_with(
            "2 MCP servers: 1 connected, 1 not connected, 0 disabled. Reply `/mcp reconnect all` \
             here to retry."
        ),
        "{listing}"
    );
    assert!(listing.contains("fake "), "{listing}");
    assert!(listing.contains("stdio · 6 tools"), "{listing}");

    assert_eq!(ask(&control, "disable fake").await, "Disabled \"fake\".");
    assert_eq!(manager.status("fake"), Some(Status::Disabled));
    let user = |project: &Project| -> Value {
        serde_json::from_str(&std::fs::read_to_string(project.home().join(".claude.json")).unwrap())
            .unwrap()
    };
    let key = project.cwd().display().to_string();
    assert_eq!(
        user(&project)["projects"][&key]["disabledMcpServers"],
        json!(["fake"])
    );
    assert_eq!(
        ask(&control, "reconnect fake").await,
        "\"fake\" is disabled. Run `/mcp enable fake` to bring it back."
    );
    assert_eq!(
        ask(&control, "disable fake").await,
        "\"fake\" is already disabled."
    );

    // The choice holds for the next session of the project.
    let next = Manager::start(project.settings(&[])).await.unwrap();
    assert_eq!(next.status("fake"), Some(Status::Disabled));
    next.shutdown().await;

    assert_eq!(ask(&control, "enable fake").await, "Enabled \"fake\".");
    assert_eq!(manager.status("fake"), Some(Status::Connected));
    assert_eq!(
        user(&project)["projects"][&key]["disabledMcpServers"],
        json!([])
    );
    let echo = call(&manager, "mcp__fake__echo", json!({ "text": "hi" })).await;
    assert_eq!(echo.unwrap(), "echo: hi");

    assert_eq!(
        ask(&control, "reconnect fake").await,
        "Reconnected \"fake\"."
    );
    let echo = call(&manager, "mcp__fake__echo", json!({ "text": "again" })).await;
    assert_eq!(echo.unwrap(), "echo: again");
    assert!(manager.roster().clashes().is_empty());
    assert_eq!(manager.tools().len(), 6);

    assert_eq!(
        ask(&control, "reconnect all").await,
        "Reconnected 0 of 1 MCP server. Run `/mcp` to see status."
    );
    assert_eq!(
        ask(&control, "frob").await,
        "\"frob\" isn't a recognized /mcp action. Try reconnect, enable, or disable."
    );
    assert_eq!(
        ask(&control, "enable nope").await,
        "There's no MCP server named \"nope\". Run `/mcp` to see configured servers."
    );
    assert_eq!(
        ask(&control, "enable").await,
        "All MCP servers are already enabled."
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_server_disabled_while_it_connects_no_longer_holds_up_the_wait() {
    let project = Project::new();
    project.mcp_json(json!({ "slow": { "command": "sleep", "args": ["30"] } }));
    let manager = Manager::launch(project.settings(&[])).unwrap();
    assert_eq!(manager.control().disable("slow"), Ok(true));
    tokio::time::timeout(Duration::from_secs(5), manager.settled())
        .await
        .expect("the wait ends once the server is cut");
    assert_eq!(manager.status("slow"), Some(Status::Disabled));
    manager.shutdown().await;
}

#[tokio::test]
async fn a_server_that_wants_oauth_needs_a_sign_in_then_connects_with_its_tokens() {
    let server = HttpServer::with_oauth().await;
    let project = Project::new();
    let secure = format!("{}/mcp", server.url);
    project.mcp_json(json!({
        "secure": { "type": "http", "url": secure },
        "legacy": { "type": "sse", "url": format!("{}/sse", server.url) },
    }));
    let settings = || {
        let mut settings = project.settings(&[]);
        settings.browser = std::sync::Arc::new(Approving);
        settings
    };
    let manager = Manager::start(settings()).await.unwrap();
    assert_eq!(manager.status("secure"), Some(Status::NeedsAuth));
    assert_eq!(manager.status("legacy"), Some(Status::NeedsAuth));
    let listing = ask(&manager.control(), "").await;
    assert!(listing.contains("needs authentication"), "{listing}");
    assert!(
        listing.contains("Run `/mcp login secure` to authenticate."),
        "{listing}"
    );

    // `/mcp login` signs in and connects the server again.
    let mut shown = Vec::new();
    let answer = manager
        .control()
        .command("login secure", &mut |line| shown.push(line))
        .await;
    assert_eq!(
        answer,
        "Authenticated with \"secure\". Its tools are now available in tmrw."
    );
    assert!(
        shown[0].starts_with("Opening browser to authorize \"secure\""),
        "{shown:?}"
    );
    assert_eq!(manager.status("secure"), Some(Status::Connected));
    let echo = call(&manager, "mcp__secure__echo", json!({ "text": "hi" })).await;
    assert_eq!(echo.unwrap(), "echo: hi");
    manager.shutdown().await;

    // The tokens are kept for the user alone, and a new session uses them.
    use std::os::unix::fs::PermissionsExt;
    let file = project
        .home()
        .join(".local/share/tmrw/mcp-credentials.json");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert!(kept.get(format!("secure|{secure}")).is_some(), "{kept}");
    let next = Manager::start(settings()).await.unwrap();
    assert_eq!(next.status("secure"), Some(Status::Connected));
    assert_eq!(
        ask(&next.control(), "login nope").await,
        "There's no MCP server named \"nope\". Run `/mcp` to see configured servers."
    );
    next.shutdown().await;
}

#[tokio::test]
async fn servers_read_the_roots_and_hear_when_they_change() {
    let project = Project::new();
    project.mcp_json(json!({ "fake": stdio(json!({ "FAKE_MCP_LIVE": "1" })) }));
    let settings = project.settings(&[]);
    let roots = settings.roots.clone();
    let extra = project.dir.path().join("lib");
    let manager = Manager::start(settings).await.unwrap();
    let uri = |path: &Path| format!("file://{}", path.display());
    let roots_of = |answer: String| serde_json::from_str::<Value>(&answer).unwrap();

    let first = roots_of(call(&manager, "mcp__fake__roots", json!({})).await.unwrap());
    assert_eq!(first["roots"], json!([{ "uri": uri(&project.cwd()) }]));
    assert_eq!(first["changed"], 0);

    roots.set(vec![project.cwd(), extra.clone()]);
    let mut answer = Value::Null;
    // Up to a minute, far from the few milliseconds the notice takes.
    for _ in 0..2_400 {
        answer = roots_of(call(&manager, "mcp__fake__roots", json!({})).await.unwrap());
        if answer["changed"] == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(answer["changed"], 1, "{answer}");
    assert_eq!(
        answer["roots"],
        json!([{ "uri": uri(&project.cwd()) }, { "uri": uri(&extra) }])
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn a_tool_a_server_adds_later_joins_the_session() {
    let project = Project::new();
    project.mcp_json(json!({ "fake": stdio(json!({ "FAKE_MCP_LIVE": "1" })) }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    let roster = manager.roster();
    let seen = roster.tools().len();
    let mut changes = roster.changes();
    changes.mark_unchanged();

    assert_eq!(
        call(&manager, "mcp__fake__grow", json!({})).await.unwrap(),
        "grown"
    );
    eventually("the new tool arrives", || {
        manager
            .tools()
            .iter()
            .any(|tool| tool.name() == "mcp__fake__grown")
    })
    .await;
    assert!(changes.has_changed().unwrap());
    let added = roster.tools_after(seen);
    assert_eq!(
        added.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
        ["mcp__fake__grown"]
    );
    assert_eq!(manager.control().tool_count("fake"), seen + 1);
    manager.shutdown().await;
}

#[tokio::test]
async fn the_prompts_of_a_server_run_as_commands_with_their_arguments_in_order() {
    let project = Project::new();
    project.mcp_json(json!({ "my-docs": stdio(json!({ "FAKE_MCP_LIVE": "1" })) }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    let roster = manager.roster();
    assert_eq!(
        roster.prompt_commands(),
        [tmrw_mcp::PromptCommand {
            name: "mcp__my-docs__review".into(),
            description: "Review a file".into(),
            arguments: vec!["file".into(), "focus".into()],
        }]
    );
    assert!(roster.knows_prompt("mcp__my-docs__review"));
    assert!(!roster.knows_prompt("mcp__my-docs__nope"));

    let ran = roster
        .run_prompt("/mcp__my-docs__review src/a.rs speed")
        .await;
    assert_eq!(
        ran,
        Some(Ok("Review src/a.rs for speed\n\nthe rules".into()))
    );
    let missing = roster.run_prompt("/mcp__my-docs__review").await;
    assert_eq!(
        missing,
        Some(Err(
            "Missing required argument: file. Usage: /mcp__my-docs__review file focus".into()
        ))
    );
    assert_eq!(roster.run_prompt("/other").await, None);

    // A prompt the server adds later becomes a command.
    call(&manager, "mcp__my-docs__grow", json!({}))
        .await
        .unwrap();
    eventually("the new prompt arrives", || {
        roster.knows_prompt("mcp__my-docs__later")
    })
    .await;
    manager.shutdown().await;
}

#[tokio::test]
async fn a_mentioned_resource_is_read_from_its_server() {
    let project = Project::new();
    project.mcp_json(json!({ "fake": stdio(json!({})) }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();
    let control = manager.control();
    let read = control.read_resource("fake", "fake://notes").await.unwrap();
    assert!(read.unwrap().contains("the notes"));
    assert_eq!(control.read_resource("nope", "fake://notes").await, None);
    manager.shutdown().await;
}

#[tokio::test]
async fn a_stdio_server_known_from_its_last_session_starts_on_first_use() {
    let project = Project::new();
    let log = project.dir.path().join("starts.log");
    project.mcp_json(json!({
        "fake": stdio(json!({ "FAKE_MCP_LOG": log.display().to_string() })),
    }));
    let lazy = || {
        let mut settings = project.settings(&[]);
        settings.connect_on_use = true;
        settings
    };
    // Never seen: it connects at launch, and what it lists is kept.
    let first = Manager::start(lazy()).await.unwrap();
    assert_eq!(first.status("fake"), Some(Status::Connected));
    let tools = first.tools().len();
    first.shutdown().await;
    assert_eq!(starts(&log), 1);

    // Seen: its tools are there at once, and it starts with the first call.
    let next = Manager::start(lazy()).await.unwrap();
    assert_eq!(next.status("fake"), Some(Status::Cached));
    assert_eq!(next.tools().len(), tools);
    assert!(next.note().unwrap().contains("fake"));
    assert!(next.roster().offers_resources());
    let listing = ask(&next.control(), "").await;
    assert!(
        listing.contains("1 connected") && listing.contains("cached (connects on first use)"),
        "{listing}"
    );
    assert_eq!(starts(&log), 1);
    let echo = call(&next, "mcp__fake__echo", json!({ "text": "hi" })).await;
    assert_eq!(echo.unwrap(), "echo: hi");
    assert_eq!(next.status("fake"), Some(Status::Connected));
    assert_eq!(starts(&log), 2);
    next.shutdown().await;

    // Another configuration makes what was kept stale: the server connects at launch.
    project.mcp_json(json!({
        "fake": stdio(json!({ "FAKE_MCP_LOG": log.display().to_string(), "OTHER": "1" })),
    }));
    let changed = Manager::start(lazy()).await.unwrap();
    assert_eq!(changed.status("fake"), Some(Status::Connected));
    changed.shutdown().await;

    // A cached server cut before its first use never starts.
    let cut = Manager::start(lazy()).await.unwrap();
    assert_eq!(cut.status("fake"), Some(Status::Cached));
    cut.disable("fake");
    let refused = call(&cut, "mcp__fake__echo", json!({ "text": "hi" })).await;
    assert_eq!(refused.unwrap_err(), "MCP server fake is disabled.");
    cut.shutdown().await;
    assert_eq!(starts(&log), 3);
}

/// Answers each question as `answer` says, and keeps what it was asked.
struct Person {
    asked: std::sync::Mutex<Vec<tmrw_tools::Question>>,
    answer: fn(&tmrw_tools::InquiryQuestion) -> Option<tmrw_tools::Reply>,
}

impl tmrw_tools::Approver for Person {
    fn ask(
        &self,
        question: tmrw_tools::Question,
    ) -> futures::future::BoxFuture<'static, tmrw_tools::Answer> {
        let answer = match &question.topic {
            tmrw_tools::Topic::Inquiry(inquiry) => {
                let replies = inquiry
                    .questions()
                    .iter()
                    .filter_map(|asked| Some((asked.question.clone(), (self.answer)(asked)?)))
                    .collect();
                tmrw_tools::Answer::Replied {
                    replies,
                    notes: Default::default(),
                }
            }
            _ => tmrw_tools::Answer::Deny { instruction: None },
        };
        self.asked.lock().unwrap().push(question);
        Box::pin(async move { answer })
    }
}

async fn as_person(manager: &Manager, person: std::sync::Arc<Person>, tool: &str) -> Value {
    let approver: std::sync::Arc<dyn tmrw_tools::Approver> = person;
    let said = tmrw_tools::APPROVER
        .scope(approver, call(manager, tool, json!({})))
        .await
        .unwrap();
    serde_json::from_str(&said).unwrap()
}

#[tokio::test]
async fn a_form_the_server_asks_for_is_put_to_the_person_of_the_call() {
    use tmrw_tools::Reply;
    let project = Project::new();
    project.mcp_json(json!({ "fake": stdio(json!({ "FAKE_MCP_LIVE": "1" })) }));
    let manager = Manager::start(project.settings(&[])).await.unwrap();

    let filled = std::sync::Arc::new(Person {
        asked: Default::default(),
        answer: |asked| match asked.header.as_str() {
            "env" => Some(Reply::Picked(vec!["prod".into()])),
            "replicas" => Some(Reply::Wrote("3".into())),
            "notify" => Some(Reply::Picked(vec!["Yes".into()])),
            _ => Some(Reply::Picked(vec!["Skip".into()])),
        },
    });
    let answer = as_person(&manager, filled.clone(), "mcp__fake__form").await;
    assert_eq!(
        answer,
        json!({ "action": "accept", "content": { "env": "prod", "replicas": 3, "notify": true } })
    );
    let asked = filled.asked.lock().unwrap().clone();
    assert_eq!(asked[0].tool, "fake (MCP)");
    let tmrw_tools::Topic::Inquiry(inquiry) = &asked[0].topic else {
        panic!("an inquiry");
    };
    let questions = inquiry.questions();
    assert_eq!(questions.len(), 4);
    assert!(
        questions[0]
            .question
            .starts_with("Set up the deploy\n\nEnvironment"),
        "{questions:?}"
    );
    assert!(
        questions
            .iter()
            .any(|q| q.header == "replicas" && q.options.is_empty())
    );
    drop(asked);

    // A required field left empty declines; a dismissed dialog cancels.
    let partial = std::sync::Arc::new(Person {
        asked: Default::default(),
        answer: |asked| (asked.header == "env").then(|| Reply::Picked(vec!["dev".into()])),
    });
    let declined = as_person(&manager, partial, "mcp__fake__form").await;
    assert_eq!(declined["action"], "decline");

    // A page to open: the person declines it.
    let no = std::sync::Arc::new(Person {
        asked: Default::default(),
        answer: |_| Some(Reply::Picked(vec!["Decline".into()])),
    });
    let page = as_person(&manager, no.clone(), "mcp__fake__page").await;
    assert_eq!(page["action"], "decline");
    let asked = no.asked.lock().unwrap().clone();
    let tmrw_tools::Topic::Inquiry(inquiry) = &asked[0].topic else {
        panic!("an inquiry");
    };
    assert_eq!(
        inquiry.questions()[0].question,
        "Sign in to continue\nhttps://example.test/sign-in"
    );

    // A number that does not read declines rather than sending a string.
    let wrong = std::sync::Arc::new(Person {
        asked: Default::default(),
        answer: |asked| match asked.header.as_str() {
            "env" => Some(Reply::Picked(vec!["prod".into()])),
            "replicas" => Some(Reply::Wrote("three".into())),
            "notify" => Some(Reply::Picked(vec!["No".into()])),
            _ => Some(Reply::Picked(vec!["Skip".into()])),
        },
    });
    let unfit = as_person(&manager, wrong, "mcp__fake__form").await;
    assert_eq!(unfit["action"], "decline");

    // Outside a call that has a person, the server is declined.
    let alone = call(&manager, "mcp__fake__form", json!({})).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&alone).unwrap()["action"],
        "decline"
    );
    manager.shutdown().await;
}

use serde_json::json;
use tmrw_tools::{ExtensionRoots, Skills, load_agents};

use super::*;

/// A `~/.claude` with the plugins `name@market` installed for the user, each with the files
/// `files` gives (path below its root, content), the marketplace `market` known, and every
/// plugin enabled in the user's settings.
fn claude_with(dir: &Path, plugins: &[(&str, &[(&str, Value)])]) -> PathBuf {
    let claude = dir.join("claude");
    let mut installed = Map::new();
    let mut enabled = Map::new();
    for (name, files) in plugins {
        let root = claude.join(format!("plugins/cache/market/{name}/1.0.0"));
        write_files(&root, files);
        installed.insert(
            format!("{name}@market"),
            json!([{"scope": "user", "installPath": root}]),
        );
        enabled.insert(format!("{name}@market"), true.into());
    }
    std::fs::create_dir_all(claude.join("plugins")).unwrap();
    std::fs::write(
        claude.join("plugins/installed_plugins.json"),
        json!({"version": 2, "plugins": installed}).to_string(),
    )
    .unwrap();
    std::fs::write(
        claude.join("plugins/known_marketplaces.json"),
        json!({"market": {"source": {"source": "github", "repo": "a/b"}}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        claude.join("settings.json"),
        json!({"enabledPlugins": enabled}).to_string(),
    )
    .unwrap();
    claude
}

fn write_files(root: &Path, files: &[(&str, Value)]) {
    std::fs::create_dir_all(root).unwrap();
    for (path, content) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = match content {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        std::fs::write(path, text).unwrap();
    }
}

fn hooks_file(event: &str) -> Value {
    json!({"hooks": {event: [{"hooks": [{"command": "true"}]}]}})
}

fn load(
    claude: &Path,
    project: &Path,
    dirs: &[PathBuf],
    trust: &FolderTrust,
) -> (Plugins, Vec<String>) {
    let mut warnings = Vec::new();
    let plugins = Plugins::load(
        &PluginSources {
            config_dir: Some(claude),
            tmrw_dir: None,
            root: project,
            cwd: project,
            dirs,
            layers: &Default::default(),
        },
        trust,
        &mut warnings,
    );
    (plugins, warnings)
}

/// senior-mode 1.0.0 as published: a manifest with a `tomorrow` block, skills, a reviewer agent
/// with `tomorrow.role`, a `PreToolUse` hook on Bash and its `bin`.
fn senior_mode() -> Vec<(&'static str, Value)> {
    vec![
        (
            ".claude-plugin/plugin.json",
            json!({
                "name": "senior-mode",
                "version": "1.0.0",
                "network": {"hosts": []},
                "tomorrow": {
                    "version": 1,
                    "method": {"frame": "frame", "deliver": "tdd", "verify": "verify", "review": "review"},
                    "proofs": ["senior-mode check"],
                    "boundary": {"sizes": ["L"], "commands": ["senior-mode protected {base}"]}
                }
            }),
        ),
        (
            "skills/verify/SKILL.md",
            "---\nname: verify\ndescription: Prove it works\n---\nRun `senior-mode check` from ${CLAUDE_PLUGIN_ROOT}.\n".into(),
        ),
        ("skills/frame/SKILL.md", "---\nname: frame\ndescription: Frame it\n---\nFrame.\n".into()),
        ("skills/tdd/SKILL.md", "---\nname: tdd\ndescription: Test first\n---\nTDD.\n".into()),
        ("skills/review/SKILL.md", "---\nname: review\ndescription: Review it\n---\nReview.\n".into()),
        (
            "agents/reviewer.md",
            "---\nname: reviewer\ndescription: Reviews a diff\ntools: Read, Grep\ntomorrow:\n  role: reviewer\n---\nReview with ${CLAUDE_PLUGIN_ROOT}/bin/senior-mode.\n".into(),
        ),
        (
            "hooks/hooks.json",
            json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
                {"type": "command", "command": "\"${CLAUDE_PLUGIN_ROOT}/bin/senior-mode\" guard bash"}
            ]}]}}),
        ),
        ("bin/senior-mode", "#!/bin/sh\necho senior\n".into()),
    ]
}

#[test]
fn an_installed_plugin_brings_its_skills_agents_hooks_bin_and_tomorrow_fields_quietly() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(dir.path(), &[("senior-mode", &senior_mode())]);
    let (plugins, mut warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    let root = claude.join("plugins/cache/market/senior-mode/1.0.0");

    let roots = ExtensionRoots::new(dir.path(), &[]).with_plugins(plugins.parts(&mut warnings));
    let skills = Skills::load(&roots);
    let verify = skills
        .find("senior-mode:verify")
        .expect("the plugin's skill");
    assert_eq!(verify.description(), "Prove it works");
    let agents = load_agents(&roots);
    let reviewer = agents
        .iter()
        .find(|agent| agent.name == "senior-mode:reviewer")
        .expect("the plugin's agent");
    assert_eq!(
        reviewer.prompt,
        format!("Review with {}/bin/senior-mode.", root.display())
    );
    assert_eq!(
        reviewer.tools.as_deref(),
        Some(&["Read".into(), "Grep".into()][..])
    );
    assert_eq!(reviewer.role, Some(tmrw_config::AgentRole::Reviewer));
    let (owner, method) = plugins.tomorrow().method().expect("senior-mode's method");
    assert_eq!(owner, "senior-mode");
    assert_eq!(
        method.skill(tmrw_config::Phase::Deliver),
        Some("senior-mode:tdd")
    );
    assert_eq!(plugins.tomorrow().proofs(), Some(vec!["senior-mode check"]));

    let hooks = plugins.hooks(&mut warnings);
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].0.id(), "senior-mode@market");
    assert_eq!(plugins.bin_dirs(), [root.join("bin")]);
    assert!(claude.join("plugins/data/senior-mode-market").is_dir());
    assert_eq!(
        plugins.describe(),
        [
            json!({"name": "senior-mode", "path": root.display().to_string(),
                "source": "senior-mode@market", "version": "1.0.0"})
        ]
    );
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn skills_commands_and_agents_are_named_as_claude_code_names_them() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(
        dir.path(),
        &[(
            "demo",
            &[
                (
                    "skills/hello-world/SKILL.md",
                    "---\nname: greet\ndescription: Says hello\n---\nRoot ${CLAUDE_PLUGIN_ROOT} data ${CLAUDE_PLUGIN_DATA} $ARGUMENTS\n".into(),
                ),
                ("commands/build.md", "---\ndescription: Build it\n---\nBuild\n".into()),
                ("commands/sub/deploy.md", "Deploy now\n".into()),
                ("agents/team/lead.md", "---\ndescription: Leads\n---\nLead.\n".into()),
            ],
        )],
    );
    let (plugins, mut warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    let roots = ExtensionRoots::new(dir.path(), &[]).with_plugins(plugins.parts(&mut warnings));
    let skills = Skills::load(&roots);
    let names = skills.iter().map(|def| def.name()).collect::<Vec<_>>();
    assert_eq!(names, ["demo:build", "demo:hello-world", "demo:sub:deploy"]);
    let hello = skills
        .find("demo:greet")
        .expect("the skill's own name answers too");
    assert_eq!(hello.name(), "demo:hello-world");
    assert_eq!(hello.alias(), Some("demo:greet"));
    let agents = load_agents(&roots);
    assert!(agents.iter().any(|agent| agent.name == "demo:team:lead"));
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[tokio::test]
async fn a_plugin_skill_has_the_plugin_variables_in_its_body() {
    struct NoShell;
    impl tmrw_tools::Injector for NoShell {
        fn run<'a>(
            &'a self,
            _: &'a str,
            _: &'a [String],
        ) -> futures::future::BoxFuture<'a, Result<String, tmrw_tools::InjectionFailure>> {
            Box::pin(async { Ok(String::new()) })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(
        dir.path(),
        &[(
            "demo",
            &[(
                "skills/hi/SKILL.md",
                "---\ndescription: Hi\n---\n${CLAUDE_PLUGIN_ROOT}|${CLAUDE_PLUGIN_DATA}|$ARGUMENTS\n".into(),
            )],
        )],
    );
    let (plugins, mut warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    let roots = ExtensionRoots::new(dir.path(), &[]).with_plugins(plugins.parts(&mut warnings));
    let skills = Skills::load(&roots);
    let body = skills
        .find("demo:hi")
        .unwrap()
        .load("a b", "s", &NoShell, tmrw_tools::Invoker::User)
        .await
        .unwrap();
    let root = claude.join("plugins/cache/market/demo/1.0.0");
    let data = claude.join("plugins/data/demo-market");
    assert!(
        body.trim_end()
            .ends_with(&format!("{}|{}|a b", root.display(), data.display())),
        "{body}"
    );
}

#[test]
fn the_mcp_servers_are_named_by_the_plugin_and_get_its_variables() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(
        dir.path(),
        &[(
            "demo",
            &[
                (
                    ".mcp.json",
                    json!({"mcpServers": {"echoer": {
                        "command": "${CLAUDE_PLUGIN_ROOT}/server",
                        "args": ["--data", "${CLAUDE_PLUGIN_DATA}"],
                        "env": {"TOKEN": "${TOKEN}"}
                    }}}),
                ),
                (
                    ".claude-plugin/plugin.json",
                    json!({"name": "demo", "mcpServers": {"web": {"type": "http", "url": "https://x/${CLAUDE_PLUGIN_ROOT}"}}}),
                ),
            ],
        )],
    );
    let (plugins, mut warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    let servers = plugins.mcp_servers(&mut warnings);
    let root = claude.join("plugins/cache/market/demo/1.0.0");
    let data = claude.join("plugins/data/demo-market");
    let echoer = &servers["plugin:demo:echoer"];
    assert_eq!(echoer["command"], format!("{}/server", root.display()));
    assert_eq!(echoer["args"][1], data.display().to_string());
    assert_eq!(
        echoer["env"]["CLAUDE_PLUGIN_ROOT"],
        root.display().to_string()
    );
    assert_eq!(
        echoer["env"]["CLAUDE_PLUGIN_DATA"],
        data.display().to_string()
    );
    assert_eq!(echoer["env"]["TOKEN"], "${TOKEN}", "left to the MCP client");
    let web = &servers["plugin:demo:web"];
    assert_eq!(web["url"], format!("https://x/{}", root.display()));
    assert!(web.get("env").is_none());
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn the_lsp_servers_are_named_by_the_plugin_and_get_its_variables() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(
        dir.path(),
        &[(
            "demo",
            &[
                (
                    ".lsp.json",
                    json!({"rust": {
                        "command": "${CLAUDE_PLUGIN_ROOT}/ra",
                        "args": ["--level", "${LEVEL:-info}"],
                        "extensionToLanguage": {".rs": "rust"},
                        "env": {"TOKEN": "${TOKEN}"},
                        "settings": {"path": "${CLAUDE_PLUGIN_DATA}"}
                    }}),
                ),
                ("more.json", json!({"bad": {"command": "x"}})),
                (
                    ".claude-plugin/plugin.json",
                    json!({"name": "demo", "lspServers": [
                        "./more.json",
                        {"go": {"command": "gopls", "extensionToLanguage": {".go": "go"}}}
                    ]}),
                ),
            ],
        )],
    );
    let (plugins, mut warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    let env = std::collections::HashMap::from([("TOKEN".to_owned(), "t0k".to_owned())]);
    let servers = plugins.lsp_servers(&env, Path::new("/project"), &mut warnings);
    let root = claude.join("plugins/cache/market/demo/1.0.0");
    let data = claude.join("plugins/data/demo-market");
    let names = servers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["plugin:demo:go", "plugin:demo:rust"]);
    let rust = tmrw_tools::LspServerConfig::from_json(&json!({
        "command": format!("{}/ra", root.display()),
        "args": ["--level", "info"],
        "extensionToLanguage": {".rs": "rust"},
        "env": {
            "CLAUDE_PLUGIN_ROOT": root.display().to_string(),
            "CLAUDE_PLUGIN_DATA": data.display().to_string(),
            "CLAUDE_PROJECT_DIR": "/project",
            "TOKEN": "t0k",
        },
        "settings": {"path": data.display().to_string()},
    }))
    .unwrap();
    assert_eq!(servers[1].1, rust);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("plugin demo@market: LSP server bad is invalid: "),
        "{warnings:?}"
    );
}

#[test]
fn the_standard_hooks_file_comes_first_then_the_manifest_and_a_file_is_read_once() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(
        dir.path(),
        &[(
            "both",
            &[
                ("hooks/hooks.json", hooks_file("PreToolUse")),
                ("extra/more.json", hooks_file("Stop")),
                (
                    ".claude-plugin/plugin.json",
                    json!({"name": "both", "hooks": ["./extra/more.json", "hooks/hooks.json"]}),
                ),
            ],
        )],
    );
    let (plugins, mut warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    let found = plugins.hooks(&mut warnings);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(found[0].1, [hooks_file("PreToolUse"), hooks_file("Stop")]);
}

#[test]
fn a_manifest_path_out_of_the_plugin_is_refused_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("outside.json"),
        hooks_file("Stop").to_string(),
    )
    .unwrap();
    let claude = claude_with(
        dir.path(),
        &[(
            "sly",
            &[(
                ".claude-plugin/plugin.json",
                json!({"hooks": "../../../../../../outside.json", "commands": "../../x"}),
            )],
        )],
    );
    let (plugins, mut warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    assert!(plugins.hooks(&mut warnings).is_empty());
    plugins.parts(&mut warnings);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings
            .iter()
            .all(|warning| warning.contains("specified in manifest but escapes plugin directory")),
        "{warnings:?}"
    );
}

#[test]
fn what_cannot_be_used_is_told_and_a_missing_file_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(
        dir.path(),
        &[
            ("quiet", &[]),
            ("broken", &[("hooks/hooks.json", "{ not json".into())]),
        ],
    );
    let mut settings = serde_json::from_str::<Value>(
        &std::fs::read_to_string(claude.join("settings.json")).unwrap(),
    )
    .unwrap();
    settings["enabledPlugins"]["ghost@market"] = true.into();
    std::fs::write(claude.join("settings.json"), settings.to_string()).unwrap();
    let (plugins, mut warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("ghost@market is enabled but not installed"));
    assert!(plugins.hooks(&mut warnings).is_empty());
    assert!(warnings[1].contains("is not valid JSON"), "{warnings:?}");
}

#[test]
fn a_plugin_of_an_unknown_marketplace_or_on_the_blocklist_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(dir.path(), &[("listed", &[]), ("kept", &[])]);
    std::fs::write(claude.join("plugins/known_marketplaces.json"), "{}").unwrap();
    std::fs::write(
        claude.join("plugins/blocklist.json"),
        json!({"plugins": [{"plugin": "listed@market", "reason": "security", "text": "bad"}]})
            .to_string(),
    )
    .unwrap();
    let (plugins, warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    assert!(plugins.describe().is_empty());
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    // `kept` comes first: the settings list it first.
    assert!(warnings[0].contains("its marketplace \"market\" is not known here"));
    assert!(warnings[1].contains("listed@market is not loaded: it is blocked (security: bad)"));

    // Declared from a folder in the settings, the marketplace is known.
    std::fs::write(
        claude.join("settings.json"),
        json!({"enabledPlugins": {"kept@market": true},
               "extraKnownMarketplaces": {"market": {"source": {"source": "directory", "path": "/m"}}}})
        .to_string(),
    )
    .unwrap();
    let (plugins, warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    assert_eq!(plugins.describe().len(), 1, "{warnings:?}");
}

#[test]
fn a_marketplace_of_a_folder_gives_the_plugin_from_that_folder() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(dir.path(), &[("local", &[])]);
    let market = dir.path().join("market");
    write_files(
        &market,
        &[
            (
                ".claude-plugin/marketplace.json",
                json!({"name": "market", "plugins": [{"name": "local", "source": "./plugins/local"}]}),
            ),
            (
                "plugins/local/skills/x/SKILL.md",
                "---\ndescription: X\n---\nx\n".into(),
            ),
        ],
    );
    std::fs::write(
        claude.join("plugins/known_marketplaces.json"),
        json!({"market": {"source": {"source": "directory", "path": market}, "installLocation": market}})
            .to_string(),
    )
    .unwrap();
    let (plugins, warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        plugins.describe()[0]["path"],
        market.join("plugins/local").display().to_string()
    );
}

#[test]
fn plugin_dir_loads_a_plugin_or_a_folder_of_plugins_and_wins_over_an_installed_one() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(dir.path(), &[("senior-mode", &senior_mode())]);
    let side = dir.path().join("side");
    write_files(&side.join("senior-mode"), &senior_mode());
    write_files(
        &side.join("senior-security"),
        &[(
            ".claude-plugin/plugin.json",
            json!({"name": "senior-security", "version": "1.0.0"}),
        )],
    );
    write_files(
        &side.join("no-manifest/skills/x"),
        &[("SKILL.md", "x".into())],
    );
    let bare = dir.path().join("bare");
    write_files(
        &bare,
        &[("skills/y/SKILL.md", "---\ndescription: Y\n---\ny\n".into())],
    );
    let (plugins, warnings) = load(
        &claude,
        dir.path(),
        &[side.clone(), bare.clone(), dir.path().join("nowhere")],
        &FolderTrust::default(),
    );
    let sources = plugins
        .describe()
        .iter()
        .map(|line| line["source"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        sources,
        [
            "senior-mode@inline",
            "senior-security@inline",
            "bare@inline"
        ]
    );
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("Path not found"), "{warnings:?}");
    assert!(claude.join("plugins/data/bare-inline").is_dir());
}

#[test]
fn at_the_terminal_a_project_settings_file_enables_no_plugin() {
    let dir = tempfile::tempdir().unwrap();
    let claude = claude_with(dir.path(), &[("shared", &[])]);
    std::fs::write(claude.join("settings.json"), "{}").unwrap();
    write_files(
        dir.path(),
        &[(
            ".claude/settings.json",
            json!({"enabledPlugins": {"shared@market": true}}),
        )],
    );
    let (terminal, warnings) = load(&claude, dir.path(), &[], &FolderTrust::withheld());
    assert!(terminal.describe().is_empty());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains(".claude/settings.json") && warnings[0].contains("trusted"),
        "{warnings:?}"
    );
    let (headless, warnings) = load(&claude, dir.path(), &[], &FolderTrust::default());
    assert_eq!(headless.describe().len(), 1, "{warnings:?}");
}

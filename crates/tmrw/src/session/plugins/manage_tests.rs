//! `tmrw plugin` against the files Claude Code 2.1.330 wrote and the outputs it printed.

use std::path::Path;

use clap::Parser;
use serde_json::{Value, json};

use super::PluginHome;
use crate::cli::{Cli, Command};

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    /// `demo@mk` installed for the user from the folder marketplace `mk`, and `gh@hub` from a
    /// GitHub one, both enabled in the user's settings.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Self { dir };
        let market = fixture.path("market");
        std::fs::create_dir_all(market.join("demo/.claude-plugin")).unwrap();
        fixture.write(
            "market/.claude-plugin/marketplace.json",
            json!({"name": "mk", "plugins": [{"name": "demo", "source": "./demo"}]}),
        );
        fixture.write(
            "market/demo/.claude-plugin/plugin.json",
            json!({"name": "demo", "version": "1.0.0"}),
        );
        let cache = fixture.path("claude/plugins/cache/hub/gh/2.0.0");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(fixture.path("claude/plugins/marketplaces/hub")).unwrap();
        std::fs::create_dir_all(fixture.path("claude/plugins/data/demo-mk")).unwrap();
        std::fs::create_dir_all(fixture.path("claude/plugins/data/gh-hub")).unwrap();
        std::fs::create_dir_all(fixture.path("work/.git")).unwrap();
        let install = |path: &Path, version: &str| {
            json!([{"scope": "user", "installPath": path, "version": version,
                    "installedAt": "2026-12-01T00:00:00.000Z",
                    "lastUpdated": "2026-12-01T00:00:00.000Z"}])
        };
        fixture.write(
            "claude/plugins/installed_plugins.json",
            json!({"version": 2, "plugins": {
                "demo@mk": install(&fixture.path("claude/plugins/cache/mk/demo/1.0.0"), "1.0.0"),
                "gh@hub": install(&cache, "2.0.0"),
            }}),
        );
        fixture.write(
            "claude/plugins/known_marketplaces.json",
            json!({
                "mk": {"source": {"source": "directory", "path": market},
                       "installLocation": market},
                "hub": {"source": {"source": "github", "repo": "a/hub"},
                        "installLocation": fixture.path("claude/plugins/marketplaces/hub")},
            }),
        );
        std::fs::write(
            fixture.path("claude/settings.json"),
            "{\n  \"theme\": \"dark\",\n  \"enabledPlugins\": {\n    \"gh@hub\": true,\n    \
             \"demo@mk\": true\n  }\n}\n",
        )
        .unwrap();
        fixture
    }

    fn path(&self, relative: &str) -> std::path::PathBuf {
        self.dir.path().join(relative)
    }

    fn write(&self, relative: &str, value: Value) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    }

    fn read(&self, relative: &str) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.path(relative)).unwrap()).unwrap()
    }

    /// The exit code, stdout and stderr of `tmrw plugin <args>` in the project `work`.
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let cli = Cli::try_parse_from(["tmrw", "plugin"].iter().chain(args)).unwrap();
        let Some(Command::Plugin(command)) = cli.command else {
            panic!("a plugin command");
        };
        let home = PluginHome::new(&self.path("claude"), &self.path("work"));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = home.run(command, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }
}

#[test]
fn disable_then_enable_writes_the_user_settings_in_their_order() {
    let fixture = Fixture::new();

    let (code, out, _) = fixture.run(&["disable", "demo@mk"]);
    assert_eq!(code, 0);
    assert_eq!(out, "✔ Successfully disabled plugin: demo (scope: user)\n");
    assert_eq!(
        std::fs::read_to_string(fixture.path("claude/settings.json")).unwrap(),
        "{\n  \"theme\": \"dark\",\n  \"enabledPlugins\": {\n    \"gh@hub\": true,\n    \
         \"demo@mk\": false\n  }\n}\n"
    );

    let (code, out, err) = fixture.run(&["disable", "demo@mk", "--json"]);
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "{\"command\":\"disable\",\"outcome\":\"failed\",\"plugin\":\"demo@mk\",\"message\":\
         \"Plugin \\\"demo@mk\\\" is already disabled\",\"failureCode\":\"already_in_goal_state\",\
         \"alreadyInGoalState\":true}\n"
    );
    assert_eq!(
        err,
        "✘ Failed to disable plugin \"demo@mk\": Plugin \"demo@mk\" is already disabled\n"
    );

    let (code, out, _) = fixture.run(&["enable", "demo", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "{\"command\":\"enable\",\"outcome\":\"ok\",\"plugin\":\"demo\",\"pluginId\":\"demo@mk\",\
         \"scope\":\"user\",\"message\":\"Successfully enabled plugin: demo (scope: user)\"}\n"
    );
}

#[test]
fn a_plugin_the_project_enables_is_disabled_in_the_project() {
    let fixture = Fixture::new();
    fixture.write(
        "work/.claude/settings.json",
        json!({"enabledPlugins": {"demo@mk": true}}),
    );

    let (code, out, _) = fixture.run(&["disable", "demo@mk"]);

    assert_eq!(code, 0);
    assert_eq!(
        out,
        "✔ Successfully disabled plugin: demo (scope: project)\n"
    );
    assert_eq!(
        fixture.read("work/.claude/settings.json"),
        json!({"enabledPlugins": {"demo@mk": false}})
    );
    assert_eq!(
        fixture.read("claude/settings.json")["enabledPlugins"]["demo@mk"],
        true
    );
}

#[test]
fn a_bare_name_no_settings_mention_is_refused() {
    let fixture = Fixture::new();

    let (code, out, err) = fixture.run(&["enable", "nope"]);

    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(
        err,
        "✘ Failed to enable plugin \"nope\": Plugin \"nope\" not found in any editable settings \
         scope. Use plugin@marketplace format.\n"
    );
    let (_, out, _) = fixture.run(&["disable"]);
    assert!(out.is_empty());
}

#[test]
fn disable_all_turns_every_enabled_plugin_off() {
    let fixture = Fixture::new();

    let (_, out, _) = fixture.run(&["disable", "-a", "--json"]);
    assert_eq!(
        out,
        "{\"command\":\"disable\",\"outcome\":\"ok\",\"all\":true,\"message\":\"Disabled 2 \
         plugins\"}\n"
    );
    let (_, out, _) = fixture.run(&["disable", "--all"]);
    assert_eq!(out, "✔ No enabled plugins to disable\n");
}

#[test]
fn uninstall_drops_the_record_the_setting_and_the_data() {
    let fixture = Fixture::new();

    let (code, out, err) = fixture.run(&["uninstall", "gh@hub", "-s", "project", "--json"]);
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "{\"command\":\"uninstall\",\"outcome\":\"failed\",\"plugin\":\"gh@hub\",\"scope\":\
         \"project\",\"message\":\"Plugin \\\"gh@hub\\\" is installed in user scope, not \
         project. Use --scope user to uninstall.\",\"failureCode\":\"not_installed_at_scope\",\
         \"installedScope\":\"user\"}\n"
    );
    assert!(err.starts_with("✘ Failed to uninstall plugin \"gh@hub\": "));

    let (code, out, _) = fixture.run(&["uninstall", "gh"]);
    assert_eq!(code, 0);
    assert_eq!(out, "✔ Successfully uninstalled plugin: gh (scope: user)\n");
    let installed = fixture.read("claude/plugins/installed_plugins.json");
    assert!(installed["plugins"].get("gh@hub").is_none());
    assert!(installed["plugins"].get("demo@mk").is_some());
    assert!(
        fixture.read("claude/settings.json")["enabledPlugins"]
            .get("gh@hub")
            .is_none()
    );
    assert!(!fixture.path("claude/plugins/data/gh-hub").exists());
    assert!(fixture.path("claude/plugins/cache/hub/gh/2.0.0").is_dir());

    let (code, out, _) = fixture.run(&["remove", "demo@mk", "--keep-data", "--json"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("\"scope\":\"user\",\"keptData\":true,\"message\""),
        "{out}"
    );
    assert!(fixture.path("claude/plugins/data/demo-mk").is_dir());

    let (code, _, err) = fixture.run(&["uninstall", "nope@mk"]);
    assert_eq!(code, 1);
    assert_eq!(
        err,
        "✘ Failed to uninstall plugin \"nope@mk\": Plugin \"nope@mk\" not found in installed \
         plugins\n"
    );
}

#[test]
fn list_shows_each_install_as_claude_code_does() {
    let fixture = Fixture::new();
    fixture.run(&["disable", "gh@hub"]);
    let market = fixture.path("market/demo").display().to_string();

    let (code, out, _) = fixture.run(&["list"]);

    assert_eq!(code, 0);
    assert_eq!(
        out,
        format!(
            "Installed plugins:\n\n  ❯ demo@mk\n    Version: 1.0.0\n    Read from: {market}\n    \
             Scope: user\n    Status: ✔ enabled\n\n  ❯ gh@hub\n    Version: 2.0.0\n    Scope: \
             user\n    Status: ✘ disabled\n\n"
        )
    );
    let (_, out, _) = fixture.run(&["list", "--json"]);
    let listed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(listed[0]["readFromFolder"], market);
    assert_eq!(listed[0]["folderVersion"], "1.0.0");
    assert_eq!(listed[0]["projectEnabled"], false);
    assert_eq!(listed[1]["enabled"], false);
}

#[test]
fn an_enabled_plugin_whose_folder_is_gone_fails_to_load() {
    let fixture = Fixture::new();
    std::fs::remove_dir_all(fixture.path("claude/plugins/cache/hub")).unwrap();

    let (_, out, _) = fixture.run(&["list"]);

    let cache = fixture.path("claude/plugins/cache/hub/gh/2.0.0");
    assert!(
        out.contains(&format!(
            "    Status: ✘ failed to load\n    Error: Plugin directory not found at path: {}. \
             Check that the marketplace entry has the correct path.\n",
            cache.display()
        )),
        "{out}"
    );
    let (_, out, _) = fixture.run(&["list", "--json"]);
    let listed: Value = serde_json::from_str(&out).unwrap();
    assert!(
        listed[1]["errors"][0]
            .as_str()
            .unwrap()
            .contains("not found")
    );
}

#[test]
fn removing_a_marketplace_uninstalls_its_plugins() {
    let fixture = Fixture::new();
    fixture.write(
        "work/.claude/settings.json",
        json!({"enabledPlugins": {"gh@hub": true},
               "extraKnownMarketplaces": {"hub": {"source": {"source": "github", "repo": "a/hub"}}}}),
    );

    let (code, out, _) = fixture.run(&["marketplace", "remove", "hub"]);

    assert_eq!(code, 0);
    assert_eq!(
        out,
        "✔ Successfully removed marketplace: hub\nAlso uninstalled 1 plugin from this \
         marketplace:\n  gh@hub\nThe removal also deletes their saved options, secrets and data \
         where it can.\nTo use a plugin again, add the marketplace back and reinstall the \
         plugin.\n"
    );
    assert!(
        fixture
            .read("claude/plugins/known_marketplaces.json")
            .get("hub")
            .is_none()
    );
    assert!(
        fixture.read("claude/plugins/installed_plugins.json")["plugins"]
            .get("gh@hub")
            .is_none()
    );
    assert_eq!(
        fixture.read("work/.claude/settings.json"),
        json!({"enabledPlugins": {}, "extraKnownMarketplaces": {}})
    );
    assert!(!fixture.path("claude/plugins/marketplaces/hub").exists());
    assert!(!fixture.path("claude/plugins/data/gh-hub").exists());

    let (code, out, err) = fixture.run(&["marketplace", "rm", "hub", "--json"]);
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "{\"command\":\"marketplace-remove\",\"marketplace\":\"hub\",\"outcome\":\"failed\",\
         \"message\":\"Marketplace 'hub' not found\",\"failureCode\":\"not_configured\"}\n"
    );
    assert_eq!(
        err,
        "✘ Failed to remove marketplace: Marketplace 'hub' not found\n"
    );
}

#[test]
fn marketplace_list_names_each_source() {
    let fixture = Fixture::new();
    let market = fixture.path("market").display().to_string();

    let (_, out, _) = fixture.run(&["marketplace", "list"]);

    assert_eq!(
        out,
        format!(
            "Configured marketplaces:\n\n  ❯ hub\n    Source: GitHub (a/hub)\n\n  ❯ mk\n    \
             Source: Folder ({market})\n\n"
        )
    );
    let (_, out, _) = fixture.run(&["marketplace", "list", "--json"]);
    let listed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(listed[0]["name"], "hub");
    assert_eq!(listed[0]["repo"], "a/hub");
    assert_eq!(listed[1]["path"], market);
}

/// A folder marketplace `gm`, a git repository, whose plugin `demo` 1.2.0 has a skill.
fn folder_market(fixture: &Fixture) -> std::path::PathBuf {
    let repo = fixture.path("gm");
    fixture.write(
        "gm/.claude-plugin/marketplace.json",
        json!({"name": "gm", "owner": {"name": "t"},
               "plugins": [{"name": "demo", "source": "./plugins/demo", "version": "0.9.0"}]}),
    );
    fixture.write(
        "gm/plugins/demo/.claude-plugin/plugin.json",
        json!({"name": "demo", "version": "1.2.0"}),
    );
    std::fs::create_dir_all(repo.join("plugins/demo/skills/hi")).unwrap();
    std::fs::write(repo.join("plugins/demo/skills/hi/SKILL.md"), "hi\n").unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "--quiet"]);
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "init"]);
    repo
}

#[test]
fn a_folder_marketplace_is_added_and_its_plugin_installed_from_it() {
    let fixture = Fixture::new();
    let repo = folder_market(&fixture);
    let dir = repo.display().to_string();

    let (code, out, _) = fixture.run(&["marketplace", "add", &dir]);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "Adding marketplace…✔ Successfully added marketplace: gm (declared in user settings)\n"
    );
    let known = fixture.read("claude/plugins/known_marketplaces.json");
    assert_eq!(
        known["gm"]["source"],
        json!({"source": "directory", "path": dir})
    );
    assert_eq!(known["gm"]["installLocation"], dir);
    assert_eq!(
        fixture.read("claude/settings.json")["extraKnownMarketplaces"]["gm"],
        json!({"source": {"source": "directory", "path": dir}})
    );

    let (code, out, _) = fixture.run(&["install", "demo@gm"]);
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "Installing plugin \"demo@gm\"...✔ Successfully installed plugin: demo@gm (scope: user)\n"
    );
    let cache = fixture.path("claude/plugins/cache/gm/demo/1.2.0");
    assert!(cache.join("skills/hi/SKILL.md").is_file());
    assert!(!cache.join(".git").exists());
    let record = &fixture.read("claude/plugins/installed_plugins.json")["plugins"]["demo@gm"][0];
    assert_eq!(record["installPath"], cache.display().to_string());
    assert_eq!(record["version"], "1.2.0");
    assert_eq!(record["gitCommitSha"].as_str().unwrap().len(), 40);
    assert_eq!(
        fixture.read("claude/settings.json")["enabledPlugins"]["demo@gm"],
        true
    );

    let (code, out, _) = fixture.run(&["install", "demo", "-s", "project", "--json"]);
    assert_eq!(code, 0);
    assert!(
        out.contains("\"pluginId\":\"demo@gm\",\"scope\":\"project\""),
        "{out}"
    );
    let records = fixture.read("claude/plugins/installed_plugins.json");
    assert_eq!(
        records["plugins"]["demo@gm"][1]["projectPath"],
        fixture.path("work").display().to_string()
    );
    assert_eq!(
        fixture.read("work/.claude/settings.json"),
        json!({"enabledPlugins": {"demo@gm": true}})
    );

    let (code, out, _) = fixture.run(&["install", "demo@gm", "--json"]);
    assert_eq!(code, 0);
    assert!(
        out.contains(&format!(
            "is already installed (scope: user) — it loads in place from {dir}/plugins/demo"
        )),
        "{out}"
    );
    assert!(out.contains("\"installedVersion\":\"1.2.0\",\"availableVersion\":\"1.2.0\""));
}

#[test]
fn what_cannot_be_added_or_installed_is_said_as_claude_code_says_it() {
    let fixture = Fixture::new();

    let (code, out, err) = fixture.run(&["install", "nope"]);
    assert_eq!(code, 1);
    assert_eq!(out, "Installing plugin \"nope\"...\n");
    assert_eq!(
        err,
        "✘ Failed to install plugin \"nope\": Plugin \"nope\" not found in any configured \
         marketplace\n"
    );
    let (_, out, _) = fixture.run(&["install", "nope@zz", "--json"]);
    assert_eq!(
        out,
        "{\"command\":\"install\",\"outcome\":\"failed\",\"plugin\":\"nope@zz\",\"scope\":\"user\",\
         \"message\":\"Plugin \\\"nope\\\" not found in marketplace \\\"zz\\\". Your local copy \
         may be out of date — try `claude plugin marketplace update zz`.\",\"failureCode\":\
         \"not_found\"}\n"
    );
    let (code, out, err) = fixture.run(&["marketplace", "add", "file://x"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert_eq!(
        err,
        "✘ Invalid marketplace source format. Try: owner/repo, https://..., or ./path\n"
    );
    let work = fixture.path("work").display().to_string();
    let (_, out, err) = fixture.run(&["marketplace", "add", &work]);
    assert_eq!(out, "Adding marketplace…\n");
    assert_eq!(
        err,
        format!(
            "✘ Failed to add marketplace: Marketplace file not found at \
             {work}/.claude-plugin/marketplace.json\n"
        )
    );
}

#[test]
fn a_version_that_is_a_path_never_names_a_folder_outside_the_cache() {
    let fixture = Fixture::new();
    let repo = folder_market(&fixture);
    fixture.write(
        "gm/plugins/demo/.claude-plugin/plugin.json",
        json!({"name": "demo", "version": "../../../../settings"}),
    );
    fixture.run(&["marketplace", "add", &repo.display().to_string()]);

    let (code, _, err) = fixture.run(&["install", "demo@gm"]);

    assert_eq!(code, 1);
    assert!(
        err.contains("cannot name a folder of the plugin cache"),
        "{err}"
    );
    assert!(fixture.path("claude/settings.json").is_file());
}

#[test]
fn a_command_source_runs_only_once_its_sha_is_accepted() {
    let fixture = Fixture::new();
    let made = fixture.path("made");
    let command = format!(
        "mkdir -p {made}/.claude-plugin && echo '{{\"name\":\"made\",\"version\":\"2.0.0\"}}' > \
         {made}/.claude-plugin/plugin.json && echo {made}",
        made = made.display()
    );
    fixture.write(
        "cm/.claude-plugin/marketplace.json",
        json!({"name": "cm", "owner": {"name": "t"},
               "plugins": [{"name": "made", "source": {"source": "command", "command": command}}]}),
    );
    let dir = fixture.path("cm").display().to_string();
    assert_eq!(fixture.run(&["marketplace", "add", &dir]).0, 0);

    let (code, out, _) = fixture.run(&["install", "made@cm", "--json"]);
    assert_eq!(code, 1);
    assert!(!made.exists(), "the command did not run");
    let result: Value = serde_json::from_str(out.lines().last().unwrap()).unwrap();
    assert_eq!(result["failureCode"], "command_source_refused");
    assert_eq!(result["shownCommand"]["command"], command.as_str());
    let sha = result["shownCommand"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();

    let (code, out, _) = fixture.run(&["install", "made@cm", "--accept-command", &sha]);
    if std::env::var("CLAUDECODE").is_ok_and(|value| value == "1") {
        // Under an agent, only the person's terminal accepts.
        assert_eq!(code, 1);
        return;
    }
    assert_eq!(code, 0, "{out}");
    let cache = fixture.path("claude/plugins/cache/cm/made/2.0.0");
    assert!(cache.join(".claude-plugin/plugin.json").is_file());
    let record = &fixture.read("claude/plugins/installed_plugins.json")["plugins"]["made@cm"][0];
    assert_eq!(record["sourceCommand"].as_str().unwrap().len(), 64);
}

#[test]
fn slash_plugin_lists_the_plugins_and_marketplaces_and_runs_the_subcommands() {
    let fixture = Fixture::new();
    let home = PluginHome::new(&fixture.path("claude"), &fixture.path("work")).in_session();

    let listed = home.slash("");
    assert!(listed.contains("demo@mk"), "{listed}");
    assert!(listed.contains("Configured marketplaces:"), "{listed}");
    assert_eq!(
        home.slash("disable demo@mk"),
        "✔ Successfully disabled plugin: demo (scope: user)"
    );
    assert!(home.slash("frobnicate").contains("frobnicate"));
}

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Value, json};
use tmrw_policy::SettingsFiles;
use tmrw_tui::TrustChange;

use super::*;

/// A home with a project in `work`, and the variables of a run there.
struct Setup {
    home: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        let setup = Self {
            home: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(setup.work().join(".claude")).unwrap();
        setup
    }

    fn work(&self) -> PathBuf {
        self.home.path().join("work")
    }

    fn vars(&self) -> HashMap<String, String> {
        HashMap::from([("HOME".into(), self.home.path().display().to_string())])
    }

    fn write(&self, relative: &str, value: &Value) {
        std::fs::write(self.work().join(relative), value.to_string()).unwrap();
    }

    fn settings(&self, hook: &str) {
        self.write(
            ".claude/settings.json",
            &json!({
                "model": "opus",
                "hooks": { "PostToolUse": [{ "matcher": "Edit", "hooks": [{ "type": "command", "command": hook }] }] },
                "permissions": { "allow": ["Bash(make:*)"], "deny": ["Read(.env)"], "additionalDirectories": ["../docs"] },
                "statusLine": { "type": "command", "command": "./line.sh" },
                "enabledPlugins": { "lint@market": true, "off@market": false },
            }),
        );
        self.write(
            ".mcp.json",
            &json!({ "mcpServers": { "db": { "command": "npx", "args": ["db-mcp"] } } }),
        );
    }

    fn folder(&self) -> Folder {
        Folder::new(&self.work(), &self.vars())
    }

    fn claude_trusts(&self, dir: &Path) {
        let projects = json!({ dir.display().to_string(): { "hasTrustDialogAccepted": true } });
        std::fs::write(
            self.home.path().join(".claude.json"),
            json!({ "projects": projects }).to_string(),
        )
        .unwrap();
    }
}

fn ask(opening: Opening) -> Question {
    match opening {
        Opening::Ask(question) => question,
        Opening::Trusted(_) => panic!("the folder opened without asking"),
    }
}

fn texts(prompt: &tmrw_tui::TrustPrompt) -> Vec<(String, String, TrustChange)> {
    prompt
        .groups
        .iter()
        .flat_map(|group| {
            group
                .items
                .iter()
                .map(|item| (group.title.clone(), item.text.clone(), item.change))
        })
        .collect()
}

#[test]
fn the_inventory_names_what_runs_and_its_fingerprint_ignores_the_rest() {
    let setup = Setup::new();
    setup.settings("pnpm prettier --write");
    let inventory = Inventory::read(&setup.work(), &setup.work());
    let keys = inventory
        .keys()
        .iter()
        .map(Key::to_string)
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            "hook:PostToolUse:Edit:pnpm prettier --write",
            "mcp:db:npx db-mcp",
            "helper:statusLine:./line.sh",
            "allow:Bash(make:*)",
            "directory:../docs",
            "plugin:lint@market",
        ]
    );
    let fingerprint = inventory.fingerprint();
    let mut settings: Value = serde_json::from_str(
        &std::fs::read_to_string(setup.work().join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    settings["model"] = json!("sonnet");
    setup.write(".claude/settings.json", &settings);
    assert_eq!(
        Inventory::read(&setup.work(), &setup.work()).fingerprint(),
        fingerprint
    );
}

#[test]
fn a_folder_is_asked_once_then_again_with_the_changes_alone() {
    let setup = Setup::new();
    setup.settings("pnpm prettier --write");
    let question = ask(setup.folder().open());
    let prompt = question.prompt();
    assert!(!prompt.changed && !prompt.home);
    assert!(texts(&prompt).contains(&(
        "Hooks".into(),
        "PostToolUse Edit → pnpm prettier --write".into(),
        TrustChange::Kept
    )));
    assert!(texts(&prompt).contains(&(
        "MCP servers".into(),
        "db → npx db-mcp".into(),
        TrustChange::Kept
    )));
    let (trust, warning) = question.answer(true);
    assert!(trust.trusts_all() && warning.is_none());
    assert!(matches!(setup.folder().open(), Opening::Trusted(_)));

    setup.settings("./guard.sh");
    let question = ask(setup.folder().open());
    let prompt = question.prompt();
    assert!(prompt.changed);
    assert_eq!(
        texts(&prompt),
        [
            (
                "Hooks".into(),
                "PostToolUse Edit → ./guard.sh".into(),
                TrustChange::Added
            ),
            (
                "Hooks".into(),
                "PostToolUse Edit → pnpm prettier --write".into(),
                TrustChange::Removed
            ),
        ]
    );
    // No keeps what was trusted: the new hook is taken out, the rest stays.
    let (trust, _) = question.answer(false);
    let mut files = SettingsFiles::read_project(&setup.work());
    let sifted = trust.sift(&mut files, &[Kind::Hook]);
    assert_eq!(sifted, [setup.work().join(".claude/settings.json")]);
    let settings: Value = serde_json::from_str(files.files()[0].json()).unwrap();
    assert!(
        settings
            .get("hooks")
            .unwrap()
            .as_object()
            .unwrap()
            .is_empty()
    );
    assert_eq!(settings["permissions"]["allow"], json!(["Bash(make:*)"]));
    assert!(trust.runs_status_line("./line.sh"));
    assert!(trust.withheld_servers().is_empty());
    // The folder asks again next time.
    assert!(matches!(setup.folder().open(), Opening::Ask(_)));
}

#[test]
fn a_folder_not_trusted_runs_nothing_of_its_own() {
    let setup = Setup::new();
    setup.settings("./hook.sh");
    let (trust, _) = ask(setup.folder().open()).answer(false);
    assert!(!trust.trusts_all());
    let mut files = SettingsFiles::read_project(&setup.work());
    trust.sift(&mut files, &[]);
    let settings: Value = serde_json::from_str(files.files()[0].json()).unwrap();
    assert_eq!(settings["permissions"]["allow"], json!([]));
    assert_eq!(settings["permissions"]["deny"], json!(["Read(.env)"]));
    assert_eq!(settings["permissions"]["additionalDirectories"], json!([]));
    assert!(settings.get("statusLine").is_none());
    assert_eq!(settings["enabledPlugins"], json!({ "off@market": false }));
    assert!(!trust.runs_status_line("./line.sh"));
    assert_eq!(trust.withheld_servers(), BTreeSet::from(["db".to_owned()]));
}

#[test]
fn a_folder_claude_code_trusted_opens_and_is_noted() {
    let setup = Setup::new();
    setup.settings("./hook.sh");
    // Trusting a folder above counts, as in Claude Code.
    setup.claude_trusts(setup.home.path());
    assert!(matches!(setup.folder().open(), Opening::Trusted(_)));
    assert!(setup.folder().headless().untrusted_ran().is_empty());
    setup.settings("./other.sh");
    assert!(matches!(setup.folder().open(), Opening::Ask(_)));
}

#[test]
fn the_home_folder_is_trusted_for_the_session_only() {
    let setup = Setup::new();
    let home = Folder::new(setup.home.path(), &setup.vars());
    let question = ask(home.open());
    assert!(question.prompt().home);
    let (trust, _) = question.answer(true);
    assert!(trust.trusts_all());
    let home = Folder::new(setup.home.path(), &setup.vars());
    assert!(matches!(home.open(), Opening::Ask(_)));
}

#[test]
fn headless_runs_everything_and_lists_what_was_never_approved() {
    let setup = Setup::new();
    setup.settings("./hook.sh");
    let trust = setup.folder().headless();
    assert!(trust.trusts_all());
    assert_eq!(trust.untrusted_ran().len(), 6);
    ask(setup.folder().open()).answer(true);
    assert!(setup.folder().headless().untrusted_ran().is_empty());
    setup.settings("./new.sh");
    assert_eq!(
        setup.folder().headless().untrusted_ran(),
        ["hook:PostToolUse:Edit:./new.sh"]
    );
}

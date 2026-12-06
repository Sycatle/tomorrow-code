use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;
use tmrw_provider::ToolContent;

use super::*;
use crate::Tool;

fn write(root: &Path, folder: &str, text: &str) {
    let dir = root.join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), text).unwrap();
}

fn command(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// Runs nothing: answers each command with `ran <command>`.
struct Echo;

impl Injector for Echo {
    fn run<'a>(
        &'a self,
        command: &'a str,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<String, InjectionFailure>> {
        Box::pin(async move { Ok(format!("ran {command}")) })
    }
}

fn names(skills: &Skills) -> Vec<&str> {
    skills.iter().map(SkillDef::name).collect()
}

#[test]
fn skills_come_from_the_user_and_the_project_with_the_project_first_on_a_clash() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let user = home.path().join("skills");
    let local = project.path().join(".claude/skills");
    write(
        &user,
        "pdf",
        "---\nname: pdf\ndescription: Read PDFs\n---\nUser pdf.\n",
    );
    write(
        &user,
        "zeta",
        "---\ndescription: Last one\nwhen_to_use: When asked\n---\nZ\n",
    );
    write(
        &local,
        "pdf",
        "---\ndescription: Project PDFs\n---\nProject pdf.\n",
    );
    write(&local, "plain", "# Title\n\nNo frontmatter here.\n");
    write(
        &local,
        "secret",
        "---\ndisable-model-invocation: true\n---\nOnly the user.\n",
    );
    std::fs::write(local.join("not-a-skill"), "x").unwrap();

    let skills = Skills::load(&ExtensionRoots::new(
        project.path(),
        &[home.path().to_path_buf()],
    ));

    assert_eq!(names(&skills), ["pdf", "plain", "secret", "zeta"]);
    let description = |name: &str| skills.find(name).unwrap().description().to_owned();
    assert_eq!(description("pdf"), "Project PDFs");
    assert_eq!(description("plain"), "# Title");
    assert_eq!(description("zeta"), "Last one When asked");
    let tool = Skill::new(skills, Arc::new(Echo), SkillTurns::default());
    let description = tool.spec().description;
    assert!(
        description.starts_with("Invoke a skill.\n\n"),
        "{description}"
    );
    assert!(
        description.contains(
            "\nThe following skills are available for use with the Skill tool:\n\n- pdf: Project PDFs\n"
        ),
        "{description}"
    );
    assert!(!description.contains("secret"), "{description}");
}

#[test]
fn on_a_clash_tmrw_wins_over_agents_which_wins_over_claude_and_the_project_over_the_user() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let skill = |root: &Path, name: &str, description: &str| {
        write(
            &root.join("skills"),
            name,
            &format!("---\ndescription: {description}\n---\nbody\n"),
        );
    };
    let user = [
        home.path().join("tmrw"),
        home.path().join("agents"),
        home.path().join("claude"),
    ];
    for root in &user {
        skill(
            root,
            "all-user",
            &root.file_name().unwrap().to_string_lossy(),
        );
    }
    skill(&user[2], "only-claude", "user claude");
    skill(&user[1], "only-agents", "user agents");
    skill(&user[2], "both", "user claude");
    let at = |name: &str| project.path().join(name);
    skill(&at(".claude"), "layered", "project claude");
    skill(&at(".agents"), "layered", "project agents");
    skill(&at(".claude"), "layered-two", "project claude");
    skill(&at(".tmrw"), "layered-two", "project tmrw");
    skill(&at(".agents"), "both", "project agents");
    skill(&at(".claude"), "all-user", "project claude");
    skill(&at(".tmrw"), "all-three", "project tmrw");
    skill(&at(".agents"), "all-three", "project agents");
    skill(&at(".claude"), "all-three", "project claude");

    let skills = Skills::load(&ExtensionRoots::new(project.path(), &user));

    let description = |name: &str| {
        skills
            .find(name)
            .unwrap_or_else(|| panic!("{name} is loaded"))
            .description()
            .to_owned()
    };
    assert_eq!(description("layered"), "project agents");
    assert_eq!(description("layered-two"), "project tmrw");
    assert_eq!(description("all-three"), "project tmrw");
    assert_eq!(description("both"), "project agents");
    assert_eq!(description("all-user"), "project claude");
    assert_eq!(description("only-claude"), "user claude");
    assert_eq!(description("only-agents"), "user agents");

    // Without the project, the user's three folders settle among themselves.
    let user_only = Skills::load(&ExtensionRoots::new(Path::new("/nonexistent"), &user));
    assert_eq!(user_only.find("all-user").unwrap().description(), "tmrw");
}

#[test]
fn an_added_directory_gives_its_claude_skills_and_the_first_of_a_name_wins() {
    let tree = tempfile::tempdir().unwrap();
    let skill = |root: &Path, name: &str, description: &str| {
        write(
            root,
            &format!("skills/{name}"),
            &format!("---\ndescription: {description}\n---\nbody\n"),
        );
    };
    let (project, user, a, b) = (
        tree.path().join("project"),
        tree.path().join("user"),
        tree.path().join("a"),
        tree.path().join("b"),
    );
    skill(&project.join(".claude"), "shared", "project");
    skill(&user, "mine", "user");
    skill(&a.join(".claude"), "shared", "a");
    skill(&a.join(".claude"), "mine", "a");
    skill(&a.join(".claude"), "both", "a");
    skill(&b.join(".claude"), "both", "b");
    skill(&b.join(".claude"), "only-b", "b");
    skill(&b.join(".agents"), "not-read", "b");
    command(&b.join(".claude"), "commands/not-read.md", "Hello.");

    let roots = ExtensionRoots::new(&project, std::slice::from_ref(&user)).with_added(&[a, b]);
    let skills = Skills::load(&roots);

    let description = |name: &str| skills.find(name).map(|def| def.description().to_owned());
    assert_eq!(description("shared").as_deref(), Some("project"));
    assert_eq!(description("mine").as_deref(), Some("user"));
    assert_eq!(description("both").as_deref(), Some("a"));
    assert_eq!(description("only-b").as_deref(), Some("b"));
    assert_eq!(description("not-read"), None);
}

#[test]
fn commands_are_named_by_their_path_and_a_skill_wins_over_a_command_of_its_name() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let user = home.path().join("claude");
    command(
        &user,
        "commands/hello.md",
        "---\ndescription: Say hello\nargument-hint: <who>\n---\nHello $1.\n",
    );
    command(&user, "commands/notes.txt", "not a command");
    let local = project.path().join(".claude");
    command(
        &local,
        "commands/frontend/build.md",
        "Build the frontend.\nSecond line.\n",
    );
    command(&local, "commands/deploy.md", "Command deploy.\n");
    write(
        &local.join("skills"),
        "deploy",
        "---\ndescription: Skill deploy\nallowed-tools: Bash(git add:*) Read, Grep\n---\nGo.\n",
    );
    write(
        &local.join("skills"),
        "hidden",
        "---\ndescription: Only the model\nuser-invocable: false\n---\nH.\n",
    );

    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[user]));

    assert_eq!(
        names(&skills),
        ["deploy", "frontend:build", "hello", "hidden"]
    );
    let deploy = skills.find("deploy").unwrap();
    assert_eq!(deploy.description(), "Skill deploy");
    assert_eq!(
        deploy.allowed_tools,
        ["Bash(git add:*)", "Read", "Grep"].map(String::from)
    );
    assert!(deploy.needs_approval());
    assert_eq!(
        skills.find("frontend:build").unwrap().description(),
        "Build the frontend."
    );
    assert_eq!(skills.skill_names(), ["deploy"]);
    assert_eq!(
        skills.command_names(),
        ["deploy", "frontend:build", "hello"]
    );
    assert_eq!(skills.gated(), ["deploy"]);
    assert!(skills.offers_tool());
    assert!(Skills::from_defs(Vec::new()).offers_tool());
    assert!(!Skills::default().offers_tool());
}

#[tokio::test]
async fn a_call_returns_the_instructions_with_the_arguments() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude/skills");
    write(
        &local,
        "fix",
        "---\ndescription: Fix an issue\n---\nFix issue $ARGUMENTS now.\n",
    );
    write(&local, "plain", "---\ndescription: Plain\n---\nDo it.\n");
    write(
        &local,
        "secret",
        "---\ndisable-model-invocation: true\n---\nHidden.\n",
    );
    command(
        &project.path().join(".claude"),
        "commands/status.md",
        "Status: !`git status`\n",
    );
    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[]));
    let tool = Skill::new(skills, Arc::new(Echo), SkillTurns::default());

    let fix = tool
        .call_content(json!({ "skill": "/fix", "args": "42" }))
        .await
        .unwrap();
    let plain = tool
        .call(json!({ "skill": "plain", "args": "x y" }))
        .await
        .unwrap();
    let status = tool.call(json!({ "skill": "status" })).await.unwrap();
    let unknown = tool.call(json!({ "skill": "nope" })).await.unwrap_err();
    let hidden = tool.call(json!({ "skill": "secret" })).await.unwrap_err();

    let loaded = LoadedSkill::of(&fix).unwrap();
    assert_eq!(loaded.name, "fix");
    assert!(loaded.instructions.ends_with("Fix issue 42 now.\n"));
    assert_eq!(LoadedSkill::of(&ToolContent::Text("Done.".into())), None);
    let ToolContent::Blocks(blocks) = fix else {
        panic!("{fix:?}")
    };
    let texts = blocks
        .iter()
        .map(|block| block.text().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        texts,
        [
            "Launching skill: fix".to_owned(),
            format!(
                "Base directory for this skill: {}\n\nFix issue 42 now.\n",
                local.join("fix").display()
            )
        ]
    );
    assert!(plain.ends_with("Do it.\n\n\nARGUMENTS: x y"), "{plain}");
    assert_eq!(status, "Launching skill: status\nStatus: ran git status\n");
    assert!(
        unknown.contains("Available skills: fix, plain, status."),
        "{unknown}"
    );
    assert!(
        hidden.starts_with(
            "Skill secret cannot be used with Skill tool due to disable-model-invocation."
        ),
        "{hidden}"
    );
}

#[tokio::test]
async fn a_prompt_that_names_a_command_loads_it_in_its_frame() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude");
    write(
        &local.join("skills"),
        "greet",
        "---\narguments: [who]\n---\nHello $who in ${CLAUDE_SESSION_ID}.\n",
    );
    write(
        &local.join("skills"),
        "inner",
        "---\nuser-invocable: false\n---\nModel only.\n",
    );
    command(&local, "commands/hello.md", "Hi.\n");
    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[]));

    let greet = skills.expand("/greet Bob", "s-1", &Echo).await;
    let hello = skills.expand("  /hello", "s-1", &Echo).await;
    let inner = skills.expand("/inner", "s-1", &Echo).await;
    let unknown = skills.expand("/nope do it", "s-1", &Echo).await;
    let path = skills.expand("/tmp/x is a path", "s-1", &Echo).await;

    assert_eq!(
        greet,
        Expansion::Prompt(format!(
            "<command-message>greet</command-message>\n<command-name>/greet</command-name>\n\
             <command-args>Bob</command-args>\nBase directory for this skill: {}\n\n\
             Hello Bob in s-1.\n",
            local.join("skills/greet").display()
        ))
    );
    assert_eq!(
        hello,
        Expansion::Prompt(
            "<command-message>hello</command-message>\n<command-name>/hello</command-name>\nHi.\n"
                .into()
        )
    );
    assert_eq!(
        inner,
        Expansion::Local(
            "This skill can only be invoked by Claude, not directly by users. Ask Claude to use \
             the \"inner\" skill for you."
                .into()
        )
    );
    let Expansion::Prompt(unknown) = unknown else {
        panic!("{unknown:?}")
    };
    assert!(
        unknown.starts_with(
            "<system-reminder>\nThe user's message starts with the slash command /nope, but no"
        ),
        "{unknown}"
    );
    assert!(
        unknown.contains("Slash commands available in this session: /greet, /hello. Treat"),
        "{unknown}"
    );
    assert!(
        unknown.ends_with("</system-reminder>\n/nope do it"),
        "{unknown}"
    );
    assert_eq!(path, Expansion::Prompt("/tmp/x is a path".into()));
}

#[test]
fn hooks_of_a_definition_under_a_folder_are_held_back() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude/skills");
    write(
        &local,
        "guard",
        "---\nhooks:\n  Stop:\n    - hooks:\n        - type: command\n          command: \"true\"\n---\nG.\n",
    );
    write(&local, "plain", "---\ndescription: P\n---\nP.\n");
    let mut skills = Skills::load(&ExtensionRoots::new(project.path(), &[]));
    assert!(skills.find("guard").unwrap().hooks().is_some());

    let held = skills.hold_back_hooks(project.path(), &|hooks| {
        hooks.take();
        true
    });

    assert_eq!(held, [local.join("guard/SKILL.md")]);
    assert!(skills.find("guard").unwrap().hooks().is_none());
    assert!(skills.gated().is_empty());
}

#[test]
fn a_skill_in_context_fork_names_its_agent_general_purpose_by_default() {
    let parse = |text: &str| SkillDef::parse(text, "s", PathBuf::from("SKILL.md"), Form::Skill);
    let explore = parse("---\ndescription: d\ncontext: fork\nagent: Explore\n---\nbody");
    assert_eq!(explore.fork_agent(), Some("Explore"));
    let general = parse("---\ndescription: d\ncontext: fork\n---\nbody");
    assert_eq!(general.fork_agent(), Some("general-purpose"));
    let inline = parse("---\ndescription: d\nagent: Explore\n---\nbody");
    assert_eq!(inline.fork_agent(), None, "agent alone does not fork");
}

#[tokio::test]
async fn a_typed_skill_in_context_fork_goes_to_its_agent_with_its_steering() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude/skills");
    write(
        &local,
        "survey",
        "---\ncontext: fork\nagent: Explore\nmodel: opus\neffort: low\n---\nSurvey $ARGUMENTS.\n",
    );
    write(&local, "bare", "---\ncontext: fork\n---\nLook.\n");
    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[]));

    let survey = skills.expand("/survey src lib", "s-1", &Echo).await;
    let bare = skills.expand("/bare", "s-1", &Echo).await;

    assert_eq!(
        survey,
        Expansion::Fork(ForkedSkill {
            typed: "/survey src lib".into(),
            agent: "Explore".into(),
            prompt: format!(
                "Base directory for this skill: {}\n\nSurvey src lib.\n",
                local.join("survey").display()
            ),
            steering: Steering {
                effort: Some(tmrw_provider::Effort::Low),
                model: Some("opus".into()),
            },
        })
    );
    let Expansion::Fork(bare) = bare else {
        panic!("{bare:?}")
    };
    assert_eq!(bare.typed, "/bare");
    assert_eq!(bare.agent, "general-purpose");
    assert_eq!(bare.steering, Steering::default());
}

#[tokio::test]
async fn a_loaded_skill_grants_its_tools_effort_and_model_for_the_turn() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude/skills");
    write(
        &local,
        "ship",
        "---\nallowed-tools: Bash(git push:*) Read\ndisallowed-tools: [Write]\neffort: LOW\n\
         model: haiku\nshell: powershell\n---\nShip: !`git status`\n",
    );
    write(
        &local,
        "inherit",
        "---\ndisallowedTools: Edit\neffort: 31999\nmodel: inherit\n---\nGo.\n",
    );
    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[]));
    let turns = SkillTurns::default();
    let tool = Skill::new(skills.clone(), Arc::new(Echo), turns.clone());

    let ship = skills.find("ship").unwrap().for_the_turn();
    assert_eq!(ship.allowed(), ["Bash(git push:*)", "Read"]);
    assert_eq!(ship.disallowed(), ["Write"]);
    assert_eq!(ship.steering().effort, Some(tmrw_provider::Effort::Low));
    assert_eq!(ship.steering().model.as_deref(), Some("haiku"));
    let inherit = skills.find("inherit").unwrap().for_the_turn();
    assert_eq!(inherit.disallowed(), ["Edit"]);
    assert_eq!(inherit.steering(), &Steering::default());

    // `shell: powershell` runs through Bash, as Claude Code does without its PowerShell tool.
    let text = crate::CALLER
        .scope(
            crate::Caller {
                session: "s1".into(),
                ..crate::Caller::default()
            },
            tool.call(json!({ "skill": "ship" })),
        )
        .await
        .unwrap();
    assert!(text.ends_with("Ship: ran git status\n"), "{text}");
    assert_eq!(turns.current("s1"), ship);
    assert_eq!(turns.current("s2"), TurnGrants::default());
}

#[test]
fn a_skill_with_paths_is_offered_once_the_session_touches_a_file_they_match() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude/skills");
    write(
        &local,
        "rust",
        "---\ndescription: Rust rules\npaths:\n  - src/**/*.rs\n---\nR.\n",
    );
    write(&local, "plain", "---\ndescription: P\n---\nP.\n");
    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[]));
    assert!(skills.find("rust").is_none());
    assert_eq!(skills.listing(), "- plain: P");

    let nothing = skills.touched(Path::new("README.md"), project.path());
    let arrived = skills.touched(&project.path().join("src/lib/a.rs"), project.path());
    let again = skills.touched(Path::new("src/b.rs"), project.path());

    assert_eq!(nothing.reminder(), None);
    assert_eq!(
        arrived.reminder().unwrap(),
        format!("{}\n- rust: Rust rules", arrivals::ALSO_AVAILABLE)
    );
    assert!(skills.find("rust").is_some());
    assert_eq!(again.reminder(), None);
    assert_eq!(
        skills.listing(),
        "- plain: P",
        "the listing does not change"
    );
}

#[test]
fn the_skills_of_a_subfolder_arrive_when_a_file_under_it_is_touched_and_come_back_on_resume() {
    let project = tempfile::tempdir().unwrap();
    write(
        &project.path().join("packages/web/.claude/skills"),
        "deploy",
        "---\ndescription: Ship the web app\n---\nD.\n",
    );
    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[]));
    assert!(skills.find("packages/web:deploy").is_none());

    let arrived = skills.touched(Path::new("packages/web/src/app.ts"), project.path());

    let notice = arrived.reminder().unwrap();
    assert_eq!(
        notice,
        format!(
            "New skills discovered in packages/web/.claude/skills, now available via the Skill \
             tool:\n- packages/web:deploy\n\n{}\n- packages/web:deploy: Ship the web app",
            arrivals::ALSO_AVAILABLE
        )
    );
    assert!(skills.find("packages/web:deploy").is_some());
    let resumed = Skills::load(&ExtensionRoots::new(project.path(), &[]));
    resumed.recall(&notice, project.path());
    assert!(resumed.find("packages/web:deploy").is_some());
    let again = resumed.touched(Path::new("packages/web/src/app.ts"), project.path());
    assert_eq!(
        again.reminder(),
        None,
        "a folder found before is not told again"
    );
}

#[test]
fn overrides_show_a_skill_by_name_only_or_hide_it_and_the_first_settings_win() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude/skills");
    for name in ["a", "b", "c"] {
        write(
            &local,
            name,
            &format!("---\ndescription: About {name}\n---\nX.\n"),
        );
    }
    let local_settings = json!({ "b": "name-only", "c": "bogus" });
    let user_settings = json!({ "b": "off", "c": "user-invocable-only" });

    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[])).with_overrides(
        SkillOverrides::from_settings([&local_settings, &user_settings]),
    );

    assert_eq!(skills.listing(), "- a: About a\n- b");
    let c = skills.find("c").unwrap();
    assert_eq!(skills.visibility(&c), Visibility::UserInvocableOnly);
    assert_eq!(skills.command_names(), ["a", "b", "c"]);
}

#[test]
fn a_reload_takes_the_skills_of_the_disk_and_tells_the_new_ones_once() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude/skills");
    write(&local, "old", "---\ndescription: Old\n---\nO.\n");
    write(&local, "gone", "---\ndescription: Gone\n---\nG.\n");
    let roots = ExtensionRoots::new(project.path(), &[]);
    let skills = Skills::load(&roots);
    std::fs::remove_dir_all(local.join("gone")).unwrap();
    write(&local, "new", "---\ndescription: New\n---\nN.\n");

    let reloaded = skills.reload(Skills::load(&roots)).unwrap();

    assert_eq!(
        reloaded.message(),
        "Reloaded skills: 2 skills available (1 added, 1 removed)."
    );
    assert!(skills.find("new").is_some());
    assert!(skills.find("gone").is_none());
    assert_eq!(
        skills.listing(),
        "- gone: Gone\n- old: Old",
        "the listing stays"
    );
    assert_eq!(
        skills.untold().unwrap(),
        format!("{}\n- new: New", arrivals::ALSO_AVAILABLE)
    );
    assert_eq!(skills.untold(), None);
    assert_eq!(
        skills.reload(Skills::load(&roots)).unwrap().message(),
        "Reloaded skills: 2 skills available (none added or removed)."
    );
}

#[tokio::test]
async fn an_agent_preloads_its_skills_once_each_under_the_frame_of_claude_code() {
    let project = tempfile::tempdir().unwrap();
    let local = project.path().join(".claude/skills");
    write(
        &local,
        "style",
        "---\ndescription: Style\n---\nUse tabs. !`date`\n",
    );
    command(
        &project.path().join(".claude"),
        "commands/check.md",
        "Run the checks for $ARGUMENTS.\n",
    );
    let skills = Skills::load(&ExtensionRoots::new(project.path(), &[]));
    let names = ["style", "missing", "check", "style"].map(String::from);

    let preloads = skills.preload("reviewer", &names, "child", &Echo).await;

    let blocks = preloads
        .loaded
        .iter()
        .map(Preloaded::blocks)
        .collect::<Vec<_>>();
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert_eq!(
        blocks[0][0],
        "<command-message>style</command-message>\n<command-name>style</command-name>\n\
         <skill-format>true</skill-format>"
    );
    assert!(blocks[0][1].starts_with("Base directory for this skill: "));
    assert!(
        blocks[0][1].ends_with("Use tabs. ran date\n"),
        "{}",
        blocks[0][1]
    );
    assert_eq!(blocks[1][1], "Run the checks for .\n");
    assert_eq!(
        preloads.warnings,
        ["[Agent: reviewer] Warning: Skill 'missing' specified in frontmatter was not found"]
    );

    let many = (0..40).map(|n| format!("s{n}")).collect::<Vec<_>>();
    let capped = skills.preload("reviewer", &many, "child", &Echo).await;
    assert_eq!(
        capped.warnings[0],
        "[Agent: reviewer] Warning: the skills list has 40 different names; only the first 32 \
         are preloaded"
    );
    assert_eq!(capped.warnings.len(), 33);
}

#[test]
fn the_folder_of_the_group_comes_between_the_user_and_the_project() {
    let tree = tempfile::tempdir().unwrap();
    let skill = |root: &Path, name: &str, description: &str| {
        write(
            root,
            &format!("skills/{name}"),
            &format!("---\ndescription: {description}\n---\nbody\n"),
        );
    };
    let (group, user) = (tree.path().join("dev"), tree.path().join("user"));
    let project = group.join("app");
    skill(&user, "shared", "user");
    skill(&user, "mine", "user");
    skill(&group.join(".claude"), "shared", "group");
    skill(&group.join(".claude"), "team", "group");
    skill(&project.join(".claude"), "team", "project");

    let roots = ExtensionRoots::new(&project, std::slice::from_ref(&user)).with_group(&group);
    let skills = Skills::load(&roots);
    let description = |name: &str| skills.find(name).map(|def| def.description().to_owned());
    assert_eq!(description("shared").as_deref(), Some("group"));
    assert_eq!(description("team").as_deref(), Some("project"));
    assert_eq!(description("mine").as_deref(), Some("user"));
    let at_group = ExtensionRoots::new(&group, std::slice::from_ref(&user)).with_group(&group);
    assert_eq!(at_group.dirs("skills").count(), 4, "the group folder once");
}

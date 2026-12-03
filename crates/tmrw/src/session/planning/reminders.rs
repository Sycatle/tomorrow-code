//! What the model is told of plan mode as the turns go on, in Claude Code's words and at its
//! pace: the full rules when the mode starts, a short reminder every fifth prompt after that and
//! the full rules again every fifth reminder, a note when the mode ends, and another when it
//! starts again over a plan already written.

use std::path::Path;
use std::sync::Arc;

use tmrw_core::{Recalled, Reminders, Step};

use super::Plans;

/// The prompts of the person between two reminders, as Claude Code
/// (`TURNS_BETWEEN_ATTACHMENTS`).
const PROMPTS_BETWEEN: u32 = 5;
/// One reminder in this many holds the full rules (`FULL_REMINDER_EVERY_N_ATTACHMENTS`).
const FULL_EVERY: u32 = 5;

const ACTIVE: &str = "Plan mode is active. The user indicated that they do not want you to \
execute yet -- you MUST NOT make any edits (with the exception of the plan file mentioned \
below), run any non-readonly tools (including changing configs or making commits), or otherwise \
make any changes to the system. This supercedes any other instructions you have received.";

const BUILD: &str = "You should build your plan incrementally by writing to or editing this \
file. NOTE that this is the only file you are allowed to edit - other than this you are only \
allowed to take READ-ONLY actions.";

const STILL_ACTIVE: &str =
    "Plan mode still active (see full instructions earlier in conversation).";

const EXITED: &str = "## Exited Plan Mode";

const WORKFLOW: &str = include_str!("workflow.md");
const REENTRY: &str = include_str!("reentry.md");

/// The bytes of the prompt kept to name a plan file: more than its name takes.
const SEED_BYTES: usize = 64;

/// The reminders of plan mode for one conversation. The mode is the permissions', which
/// Shift+Tab, `--permission-mode` and the plan tools change: the reminders follow it.
pub struct PlanReminders {
    plans: Arc<Plans>,
    session: String,
    /// The start of the last prompt of the person, which names the plan file.
    seed: String,
    /// Reminders given since plan mode last ended.
    given: u32,
    /// Prompts since the last reminder.
    prompts: u32,
    /// The model was told the mode is on, and not yet that it ended.
    told: bool,
    /// The mode ended since the model was last told of it: a new start says so.
    exited: bool,
}

impl PlanReminders {
    /// The reminders of `session`, taken up from what its past told the model: the plan file it
    /// named is the session's again, and the pace goes on from the last reminder.
    pub fn new(plans: Arc<Plans>, session: String, past: &[Recalled]) -> Self {
        let mut reminders = Self {
            plans,
            session,
            seed: String::new(),
            given: 0,
            prompts: 0,
            told: false,
            exited: false,
        };
        for item in past {
            match item {
                Recalled::Prompt => reminders.prompts += 1,
                Recalled::Notice(text) => reminders.recall(text),
            }
        }
        reminders
    }

    /// Takes up `text`, a notice of the past, if it is one of plan mode.
    fn recall(&mut self, text: &str) {
        if text.starts_with(EXITED) {
            self.told = false;
            self.given = 0;
            self.prompts = 0;
            self.exited = true;
        } else if text.contains(ACTIVE) || text.starts_with(STILL_ACTIVE) {
            self.told = true;
            self.given += 1;
            self.prompts = 0;
            self.exited &= !text.starts_with("## Re-entering Plan Mode");
            if let Some(file) = announced(text) {
                self.plans.resume(&self.session, Path::new(file));
            }
        }
    }

    /// The reminder of a session in plan mode, if one is due after `step`.
    fn planning(&mut self, step: Step<'_>) -> Vec<String> {
        let prompt = matches!(step, Step::Prompt(_));
        if self.told && !(prompt && self.prompts >= PROMPTS_BETWEEN) {
            self.prompts += u32::from(prompt);
            return Vec::new();
        }
        let file = self.plans.file(&self.session, &self.seed);
        let exists = file.as_deref().is_some_and(Path::is_file);
        let mut parts = Vec::new();
        if let Some(file) = file
            .as_deref()
            .filter(|_| !self.told && self.exited && exists)
        {
            parts.push(REENTRY.replace("{plan_file}", &file.to_string_lossy()));
            self.exited = false;
        }
        parts.push(match self.given % FULL_EVERY {
            0 => full(file.as_deref(), exists),
            _ => sparse(file.as_deref()),
        });
        self.given += 1;
        self.prompts = 0;
        self.told = true;
        parts
    }

    /// The note that the mode ended, if the model was told it was on.
    fn left(&mut self) -> Vec<String> {
        if !self.told {
            return Vec::new();
        }
        self.told = false;
        self.given = 0;
        self.prompts = 0;
        self.exited = true;
        let file = self
            .plans
            .named(&self.session)
            .filter(|file| file.is_file());
        let mut note = format!(
            "{EXITED}\n\nYou have exited plan mode. You can now make edits, run tools, and take \
             actions."
        );
        if let Some(file) = file {
            note.push_str(&format!(
                " The plan file is located at {} if you need to reference it.",
                file.display()
            ));
        }
        vec![note]
    }
}

impl Reminders for PlanReminders {
    /// The rules told before the summary are gone from the history: the next step tells them
    /// whole again, as Claude Code does after a compaction.
    fn summarized(&mut self) {
        if self.told {
            self.told = false;
            self.given = 0;
            self.prompts = 0;
            self.exited = false;
        }
    }

    fn after(&mut self, step: Step<'_>) -> Option<String> {
        if let Step::Prompt(text) = step {
            self.seed.clear();
            self.seed.push_str(prefix(text, SEED_BYTES));
        }
        // Out of plan mode with nothing to close: no lock, no work.
        let planning = self.plans.permissions().planning();
        if !planning && !self.told {
            return None;
        }
        let parts = match planning {
            true => self.planning(step),
            false => self.left(),
        };
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }
}

/// Plan mode as a subagent is told of it, in Claude Code's words: once, after its task, when
/// the mode it runs in is `plan`, and again after a compaction. Its plan file is its own, named
/// after its task.
pub struct SubagentPlanReminders {
    plans: Arc<Plans>,
    session: String,
    told: bool,
}

impl SubagentPlanReminders {
    pub fn new(plans: Arc<Plans>, session: String) -> Self {
        Self {
            plans,
            session,
            told: false,
        }
    }
}

impl Reminders for SubagentPlanReminders {
    fn after(&mut self, step: Step<'_>) -> Option<String> {
        let Step::Prompt(task) = step else {
            return None;
        };
        if self.told || !self.plans.permissions().planning_in(&self.session) {
            return None;
        }
        self.told = true;
        let file = self.plans.file(&self.session, prefix(task, SEED_BYTES));
        Some(subagent(file.as_deref()))
    }

    fn summarized(&mut self) {
        self.told = false;
    }
}

const SUBAGENT_ACTIVE: &str = "Plan mode is active. The user indicated that they do not want \
you to execute yet -- you MUST NOT make any edits, run any non-readonly tools (including changing \
configs or making commits), or otherwise make any changes to the system. This supercedes any \
other instructions you have received (for example, to make edits).";

/// The rules of the mode for a subagent, with its plan file when it has one.
fn subagent(file: Option<&Path>) -> String {
    let Some(file) = file else {
        return format!(
            "{SUBAGENT_ACTIVE} Answer the query you were given comprehensively in your final \
             message, and do not write a plan or anything else to a file."
        );
    };
    let exists = file.is_file();
    let file = file.display();
    let info = match exists {
        true => format!(
            "A plan file already exists at {file}. You can read it and make incremental edits \
             using the Edit tool if you need to."
        ),
        false => format!(
            "No plan file exists yet. You should create your plan at {file} using the Write tool \
             if you need to."
        ),
    };
    format!(
        "{SUBAGENT_ACTIVE} Instead, you should:\n## Plan File Info:\n{info}\n{BUILD}\nAnswer the \
         user's query comprehensively, using the AskUserQuestion tool if you need to ask the user \
         clarifying questions. If you do use the AskUserQuestion, make sure to ask all \
         clarifying questions you need to fully understand the user's intent before proceeding."
    )
}

/// The first `bytes` bytes of `text` at most, cut on a character.
fn prefix(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The plan file a reminder of the past named.
fn announced(text: &str) -> Option<&str> {
    [
        ("create your plan at ", " using the Write tool."),
        ("A plan file already exists at ", ". You can read it"),
        ("Read-only except plan file (", "). Follow"),
    ]
    .into_iter()
    .find_map(|(before, after)| {
        let start = text.find(before)? + before.len();
        let len = text[start..].find(after)?;
        Some(&text[start..start + len])
    })
}

/// The rules of the mode, where the plan goes and how to work to it.
fn full(file: Option<&Path>, exists: bool) -> String {
    let Some(file) = file else {
        // No directory of the user's to keep a plan in.
        return format!(
            "{ACTIVE}\n\n## Plan File Info:\nThis session has no plan file. Give your plan to \
             the user as text in your reply, and do not write it to a file.\n\n{WORKFLOW}"
        );
    };
    let file = file.display();
    let info = match exists {
        true => format!(
            "A plan file already exists at {file}. You can read it and make incremental edits \
             using the Edit tool."
        ),
        false => format!(
            "No plan file exists yet. You should create your plan at {file} using the Write tool."
        ),
    };
    format!("{ACTIVE}\n\n## Plan File Info:\n{info}\n{BUILD}\n\n{WORKFLOW}")
}

/// The short reminder between two full ones.
fn sparse(file: Option<&Path>) -> String {
    let except = match file {
        Some(file) => format!("Read-only except plan file ({})", file.display()),
        None => "Read-only, and there is no plan file".to_owned(),
    };
    format!(
        "{STILL_ACTIVE} {except}. Follow 5-phase workflow. End turns with AskUserQuestion (for \
         clarifications) or ExitPlanMode (for plan approval). Never ask about plan approval via \
         text or AskUserQuestion."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::PermissionMode;
    use crate::session::Audience;
    use crate::session::permissions::Permissions;

    struct Setup {
        _dir: tempfile::TempDir,
        permissions: Permissions,
        plans: Arc<Plans>,
    }

    fn setup(mode: PermissionMode) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let permissions = Permissions::bare(dir.path(), mode, Audience::Terminal);
        let plans = Arc::new(Plans::new(
            Some(dir.path().join("plans")),
            permissions.clone(),
        ));
        Setup {
            _dir: dir,
            permissions,
            plans,
        }
    }

    fn reminders(setup: &Setup) -> PlanReminders {
        PlanReminders::new(setup.plans.clone(), "s".into(), &[])
    }

    #[test]
    fn plan_mode_is_told_in_full_then_briefly_every_sixth_prompt_and_in_full_every_fifth_time() {
        let setup = setup(PermissionMode::Plan);
        let mut reminders = reminders(&setup);

        let first = reminders.after(Step::Prompt("fix the login")).unwrap();
        let file = setup.plans.named("s").unwrap();
        assert!(first.starts_with("Plan mode is active."), "{first}");
        assert!(first.contains(&format!(
            "## Plan File Info:\nNo plan file exists yet. You should create your plan at {} \
             using the Write tool.\nYou should build",
            file.display()
        )));
        assert!(first.contains("### Phase 5: Call ExitPlanMode"));
        assert!(first.ends_with("tie any loose ends before implementation begins."));
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("fix-the-login-"), "{name}");
        assert_eq!(
            reminders.after(Step::Results),
            None,
            "within the turn: told already"
        );

        let mut told = vec![first];
        for at in 2..=31 {
            if let Some(text) = reminders.after(Step::Prompt("go on")) {
                told.push(format!("{at}: {text}"));
            }
        }
        let at = |text: &String| text.split(':').next().unwrap().to_owned();
        assert_eq!(
            told[1..].iter().map(at).collect::<Vec<_>>(),
            ["7", "13", "19", "25", "31"]
        );
        let sparse = format!(
            "7: Plan mode still active (see full instructions earlier in conversation). \
             Read-only except plan file ({}). Follow 5-phase workflow. End turns with \
             AskUserQuestion (for clarifications) or ExitPlanMode (for plan approval). Never ask \
             about plan approval via text or AskUserQuestion.",
            file.display()
        );
        assert_eq!(told[1], sparse);
        assert!(
            told[5].starts_with("31: Plan mode is active."),
            "the sixth is full"
        );
        assert_eq!(setup.plans.named("s"), Some(file), "one file per session");
    }

    #[test]
    fn leaving_plan_mode_is_told_once_and_coming_back_to_a_plan_says_so() {
        let setup = setup(PermissionMode::Default);
        let mut reminders = reminders(&setup);
        assert_eq!(reminders.after(Step::Prompt("hello")), None);
        assert_eq!(
            reminders.after(Step::Prompt("again")),
            None,
            "never in plan mode, never told it ended"
        );

        // `EnterPlanMode` within a turn: the rules follow its result.
        setup.permissions.enter_plan();
        let entered = reminders.after(Step::Results).unwrap();
        assert!(entered.starts_with("Plan mode is active."));
        let file = setup.plans.named("s").unwrap();
        assert!(
            file.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("again-")
        );
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "# Plan\n").unwrap();

        setup.permissions.leave_plan(None);
        assert_eq!(
            reminders.after(Step::Results).unwrap(),
            format!(
                "## Exited Plan Mode\n\nYou have exited plan mode. You can now make edits, run \
                 tools, and take actions. The plan file is located at {} if you need to \
                 reference it.",
                file.display()
            )
        );
        assert_eq!(reminders.after(Step::Prompt("do it")), None);

        // Shift+Tab back into plan mode, over the plan written before.
        setup.permissions.enter_plan();
        let back = reminders.after(Step::Prompt("change it")).unwrap();
        assert!(
            back.starts_with(&format!(
                "## Re-entering Plan Mode\n\nYou are returning to plan mode after having \
                 previously exited it. A plan file exists at {} from your previous planning \
                 session.",
                file.display()
            )),
            "{back}"
        );
        assert!(back.contains(
            "Do not assume the existing plan is relevant without evaluating it first.\n\nPlan \
             mode is active."
        ));
        assert!(back.contains(&format!(
            "A plan file already exists at {}. You can read it and make incremental edits using \
             the Edit tool.",
            file.display()
        )));
    }

    #[test]
    fn the_plan_file_may_be_written_in_plan_mode_and_nothing_else() {
        let setup = setup(PermissionMode::Plan);
        let mut reminders = reminders(&setup);
        reminders.after(Step::Prompt("plan it"));
        let file = setup.plans.named("s").unwrap();
        let write = |path: &Path| {
            setup
                .permissions
                .check_as("s", "Write", &serde_json::json!({ "file_path": path }))
        };
        assert_eq!(write(&file), Ok(()));
        let other = write(&file.with_file_name("other.md")).unwrap_err();
        assert!(
            other.contains("while in plan mode"),
            "only the file itself: {other}"
        );
        let inside = setup._dir.path().join("src.rs");
        assert_eq!(
            write(&inside).unwrap_err(),
            format!("Cannot write to {} while in plan mode.", inside.display())
        );
    }

    #[test]
    fn a_resumed_conversation_takes_up_its_plan_file_and_its_pace() {
        let setup = setup(PermissionMode::Plan);
        let mut first = reminders(&setup);
        let told = first.after(Step::Prompt("fix the login")).unwrap();
        let file = setup.plans.named("s").unwrap();
        let mut past = vec![Recalled::Prompt, Recalled::Notice(told)];
        past.extend([Recalled::Prompt, Recalled::Prompt]);

        // The same harness resumes the session under the same id, after a restart.
        let plans = Arc::new(Plans::new(
            Some(setup._dir.path().join("plans")),
            setup.permissions.clone(),
        ));
        let mut resumed = PlanReminders::new(plans.clone(), "s".into(), &past);

        assert_eq!(
            plans.named("s"),
            Some(file.clone()),
            "the file is the session's again"
        );
        assert_eq!(
            setup
                .permissions
                .check_as("s", "Write", &serde_json::json!({ "file_path": file })),
            Ok(())
        );
        for _ in 0..3 {
            assert_eq!(resumed.after(Step::Prompt("go on")), None);
        }
        let sparse = resumed.after(Step::Prompt("go on")).unwrap();
        assert!(
            sparse.starts_with(STILL_ACTIVE),
            "five prompts since: {sparse}"
        );
    }

    #[test]
    fn out_of_plan_mode_the_prompt_is_cut_and_nothing_is_said() {
        let setup = setup(PermissionMode::Default);
        let mut reminders = reminders(&setup);
        let long = "é".repeat(100);

        assert_eq!(reminders.after(Step::Prompt(&long)), None);
        assert_eq!(reminders.seed.len(), SEED_BYTES);
        assert_eq!(setup.plans.named("s"), None, "no file is named");
    }

    #[test]
    fn without_a_directory_of_the_user_there_is_no_plan_file() {
        let dir = tempfile::tempdir().unwrap();
        let permissions = Permissions::bare(dir.path(), PermissionMode::Plan, Audience::Terminal);
        let plans = Arc::new(Plans::new(None, permissions));
        let mut reminders = PlanReminders::new(plans, "s".into(), &[]);

        let told = reminders.after(Step::Prompt("plan")).unwrap();

        assert!(told.contains("This session has no plan file."), "{told}");
    }
}

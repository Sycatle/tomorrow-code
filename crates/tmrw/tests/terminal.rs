//! The session the terminal client drives, without a terminal: the channels of the core under a
//! scripted provider. What the screen does with the events is tested in `tmrw-tui`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use clap::Parser;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use serde_json::json;
use tmrw::cli::Cli;
use tmrw::options::RunOptions;
use tmrw::session::{
    Audience, Connection, Env, Harness, Progress, SessionInfo, SessionPlan, Started, Startup,
};
use tmrw_core::{Answer, Command, Event};
use tmrw_provider::{
    CacheMode, Capabilities, ContentBlock, Message, Provider, ProviderError, Request, Role,
    StopReason, StreamEvent, Usage,
};
use tmrw_store::Journal;
use tokio::sync::watch;

#[path = "../../tmrw-mcp/tests/support/mod.rs"]
mod support;

type Script = Vec<Result<StreamEvent, ProviderError>>;

/// One script per model call; a script marked `hang` never ends, as a model that is still
/// answering when the user interrupts.
struct Scripted {
    scripts: Mutex<VecDeque<(Script, bool)>>,
    requests: Mutex<Vec<Request>>,
}

impl Scripted {
    fn new(scripts: Vec<(Script, bool)>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Provider for Scripted {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.requests.lock().unwrap().push(request);
        let (script, hang) = self.scripts.lock().unwrap().pop_front().unwrap_or_default();
        let events = stream::iter(script);
        if hang {
            events.chain(stream::pending()).boxed()
        } else {
            events.boxed()
        }
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            cache: CacheMode::Breakpoints,
            ..Capabilities::default()
        }
    }
}

fn answer(text: &str) -> (Script, bool) {
    let message = Message {
        role: Role::Assistant,
        content: vec![ContentBlock::text(text)],
    };
    (
        vec![
            Ok(StreamEvent::TextDelta { text: text.into() }),
            Ok(StreamEvent::MessageDone {
                message,
                usage: Usage::default(),
                stop_reason: StopReason::EndTurn,
            }),
        ],
        false,
    )
}

fn tool_use(id: &str, name: &str, input: serde_json::Value) -> (Script, bool) {
    let message = Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
        }],
    };
    (
        vec![Ok(StreamEvent::MessageDone {
            message,
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
        })],
        false,
    )
}

/// Starts the answer, then waits for ever.
fn unfinished(text: &str) -> (Script, bool) {
    (vec![Ok(StreamEvent::TextDelta { text: text.into() })], true)
}

/// A session that started, with what a client shows of it.
struct Live {
    harness: Harness,
    connection: Connection,
    info: SessionInfo,
    past: Vec<Message>,
    progress: watch::Receiver<Progress>,
}

struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        Self { dir }
    }

    fn work(&self) -> std::path::PathBuf {
        self.dir.path().join("work")
    }

    fn home(&self) -> std::path::PathBuf {
        self.dir.path().join("home")
    }

    fn journal(&self) -> std::path::PathBuf {
        self.dir.path().join("data").join("journal.db")
    }

    async fn start(
        &self,
        args: &[&str],
        audience: Audience,
        provider: &Arc<Scripted>,
    ) -> Result<Live, String> {
        // Boxed: the session future is large, and a test that starts two would overflow the stack.
        Box::pin(self.launch(args, audience, Startup::Settled, &[], provider)).await
    }

    async fn launch(
        &self,
        args: &[&str],
        audience: Audience,
        startup: Startup,
        vars: &[(&str, &str)],
        provider: &Arc<Scripted>,
    ) -> Result<Live, String> {
        let cli = Cli::try_parse_from(["tmrw"].into_iter().chain(args.iter().copied()))
            .expect("the test arguments parse");
        // The judge of the gray zone would ask the scripted model too.
        let mut env_vars = HashMap::from([
            ("HOME".to_string(), self.home().display().to_string()),
            ("TMRW_JUDGE".to_string(), "off".to_string()),
        ]);
        env_vars.extend(vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
        let env = Env {
            cwd: self.work(),
            journal: self.journal(),
            stdin: None,
            vars: env_vars,
            account: None,
            local: false,
            trust: Default::default(),
            host: None,
            sdk_mcp: None,
        };
        let options = RunOptions::from_cli(cli)?;
        let plan = SessionPlan::resolve(&options, &env)?;
        let past = plan.past();
        let Started {
            harness,
            connection,
            info,
            progress,
            ..
        } = Harness::start(&options, env, plan, provider.clone(), audience, startup)
            .await
            .map_err(|failure| failure.message)?;
        Ok(Live {
            harness,
            connection,
            info,
            past,
            progress,
        })
    }

    /// The `(role, json)` rows of the one session in the journal.
    fn rows(&self, session_id: &str) -> Vec<(Role, String)> {
        Journal::open(self.journal())
            .unwrap()
            .messages(session_id)
            .unwrap()
            .into_iter()
            .map(|row| (row.role, row.json))
            .collect()
    }
}

/// The next event. The bound only stops a session that hangs: it is far from the milliseconds an
/// event takes, so that a loaded machine does not miss it.
async fn next(connection: &mut Connection) -> Event {
    tokio::time::timeout(Duration::from_secs(60), connection.events.recv())
        .await
        .expect("an event arrives")
        .expect("the session is open")
}

/// The events up to and including the one that ends the turn.
async fn turn(connection: &mut Connection) -> Vec<Event> {
    let mut events = Vec::new();
    loop {
        let event = next(connection).await;
        let last = matches!(event, Event::TurnEnd { .. } | Event::Interrupted { .. });
        events.push(event);
        if last {
            return events;
        }
    }
}

async fn say(connection: &mut Connection, text: &str) -> Vec<Event> {
    connection
        .commands
        .send(Command::Prompt {
            text: text.into(),
            images: Vec::new(),
        })
        .await
        .unwrap();
    turn(connection).await
}

#[tokio::test]
async fn an_interrupt_ends_the_turn_and_the_journal_keeps_the_prompt_without_a_partial_answer() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![unfinished("I was sa")]);
    let Live {
        harness,
        mut connection,
        info,
        ..
    } = sandbox
        .start(&[], Audience::Terminal, &provider)
        .await
        .unwrap();
    connection
        .commands
        .send(Command::Prompt {
            text: "say something long".into(),
            images: Vec::new(),
        })
        .await
        .unwrap();
    // The answer has begun: the turn is running.
    loop {
        if let Event::TextDelta { .. } = next(&mut connection).await {
            break;
        }
    }

    connection.commands.send(Command::Interrupt).await.unwrap();

    assert!(matches!(
        next(&mut connection).await,
        Event::Interrupted { .. }
    ));
    let session_id = info.id;
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
    let rows = sandbox.rows(&session_id);
    assert_eq!(
        rows.len(),
        3,
        "the context, the prompt and the names of the deferred tools: {rows:?}"
    );
    assert_eq!(rows[1].0, Role::User);
    assert!(rows[1].1.contains("say something long"));

    // The next start picks the interrupted session up where it stopped.
    let provider = Scripted::new(vec![answer("Fine.")]);
    let Live {
        harness,
        mut connection,
        info,
        past,
        ..
    } = sandbox
        .start(&["-c"], Audience::Terminal, &provider)
        .await
        .unwrap();
    assert_eq!(info.id, session_id);
    assert_eq!(past.len(), 1);
    say(&mut connection, "and now?").await;
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
}

#[tokio::test]
async fn continuing_shows_the_past_and_the_model_gets_it_back() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![answer("Four.")]);
    let Live {
        harness,
        mut connection,
        info,
        past,
        ..
    } = sandbox
        .start(&[], Audience::Terminal, &provider)
        .await
        .unwrap();
    assert!(past.is_empty());
    say(&mut connection, "2+2?").await;
    let session_id = info.id;
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;

    let provider = Scripted::new(vec![answer("Six.")]);
    let Live {
        harness,
        mut connection,
        info,
        past,
        ..
    } = sandbox
        .start(&["-c"], Audience::Terminal, &provider)
        .await
        .unwrap();

    assert_eq!(info.id, session_id, "resuming keeps the id");
    assert_eq!(past.len(), 2);
    assert_eq!(past[0].role, Role::User);
    assert_eq!(past[1].role, Role::Assistant);
    assert_eq!(past[1].content, vec![ContentBlock::text("Four.")]);
    say(&mut connection, "and 3+3?").await;
    assert_eq!(provider.requests()[0].messages.len(), 3);
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
}

#[tokio::test]
async fn resuming_by_id_works_and_an_unknown_id_is_an_error() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![answer("Hi.")]);
    let Live {
        harness,
        mut connection,
        info,
        ..
    } = sandbox
        .start(&[], Audience::Terminal, &provider)
        .await
        .unwrap();
    say(&mut connection, "hello").await;
    let session_id = info.id;
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;

    let provider = Scripted::new(vec![]);
    let Live {
        harness,
        connection,
        past,
        ..
    } = sandbox
        .start(&["--resume", &session_id], Audience::Terminal, &provider)
        .await
        .unwrap();
    assert_eq!(past.len(), 2);
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;

    let error = sandbox
        .start(&["--resume", "nope"], Audience::Terminal, &provider)
        .await
        .err()
        .expect("the session does not exist");
    assert!(error.contains("No conversation found"), "{error}");
}

#[tokio::test]
async fn the_plan_gives_the_id_and_the_past_before_anything_starts() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![answer("Hi.")]);
    let Live {
        harness,
        mut connection,
        info,
        ..
    } = sandbox
        .start(&[], Audience::Headless, &provider)
        .await
        .unwrap();
    say(&mut connection, "hello").await;
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;

    let cli = Cli::try_parse_from(["tmrw", "-c"]).unwrap();
    let env = Env {
        cwd: sandbox.work(),
        journal: sandbox.journal(),
        stdin: None,
        vars: HashMap::from([
            ("HOME".to_string(), sandbox.home().display().to_string()),
            ("TMRW_JUDGE".to_string(), "off".to_string()),
        ]),
        account: None,
        local: false,
        trust: Default::default(),
        host: None,
        sdk_mcp: None,
    };
    let plan = SessionPlan::resolve(&RunOptions::from_cli(cli).unwrap(), &env).unwrap();

    assert_eq!(plan.id(), info.id);
    assert_eq!(plan.past().len(), 2);
}

/// What a turn that asks for a write shows: the questions put to the user and the result of the call.
struct Asked {
    questions: Vec<tmrw_core::Question>,
    /// `(text, is_error, denied)` of the first tool result.
    result: (String, bool, bool),
}

/// Sends the prompt, answers every permission question with `reply`, and runs the turn to its end.
async fn say_and_reply(connection: &mut Connection, text: &str, reply: &Answer) -> Asked {
    connection
        .commands
        .send(Command::Prompt {
            text: text.into(),
            images: Vec::new(),
        })
        .await
        .unwrap();
    let mut questions = Vec::new();
    let mut result = None;
    loop {
        match next(connection).await {
            Event::PermissionRequest { id, question, .. } => {
                questions.push(question);
                connection
                    .commands
                    .send(Command::Permission {
                        id,
                        answer: reply.clone(),
                    })
                    .await
                    .unwrap();
            }
            Event::ToolResult {
                content,
                is_error,
                refusal,
                ..
            } => {
                result.get_or_insert((content.text(), is_error, refusal.is_some()));
            }
            Event::TurnEnd { .. } | Event::Interrupted { .. } => break,
            _ => {}
        }
    }
    Asked {
        questions,
        result: result.expect("the call has a result"),
    }
}

fn write_marker(sandbox: &Sandbox) -> (std::path::PathBuf, Arc<Scripted>) {
    let marker = sandbox.work().join("marker");
    let provider = Scripted::new(vec![
        tool_use(
            "t1",
            "Write",
            json!({"file_path": marker.display().to_string(), "content": "x"}),
        ),
        answer("Done."),
    ]);
    (marker, provider)
}

#[tokio::test]
async fn a_call_that_would_ask_waits_for_the_user_and_runs_when_allowed() {
    let sandbox = Sandbox::new();
    let (marker, provider) = write_marker(&sandbox);
    let Live {
        harness,
        mut connection,
        ..
    } = sandbox
        .start(&[], Audience::Terminal, &provider)
        .await
        .unwrap();

    let asked = say_and_reply(&mut connection, "write the marker", &Answer::Allow).await;

    assert_eq!(asked.questions.len(), 1);
    assert_eq!(asked.questions[0].tool, "Write");
    assert_eq!(asked.questions[0].agent, None);
    assert!(!asked.result.1 && !asked.result.2, "{:?}", asked.result);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x");
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
}

#[tokio::test]
async fn a_call_the_user_refuses_does_not_run_and_the_model_gets_the_instruction() {
    let sandbox = Sandbox::new();
    let (marker, provider) = write_marker(&sandbox);
    let Live {
        harness,
        mut connection,
        ..
    } = sandbox
        .start(&[], Audience::Terminal, &provider)
        .await
        .unwrap();
    let no = Answer::Deny {
        instruction: Some("print it instead".into()),
    };

    let asked = say_and_reply(&mut connection, "write the marker", &no).await;

    assert!(asked.result.1, "{:?}", asked.result);
    assert!(
        asked.result.2,
        "the event says the call was refused: {:?}",
        asked.result
    );
    assert!(
        asked.result.0.contains("print it instead"),
        "{:?}",
        asked.result
    );
    assert!(!marker.exists());
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
}

#[tokio::test]
async fn a_rule_remembered_during_the_session_stops_the_questions_and_is_saved_in_the_project() {
    let sandbox = Sandbox::new();
    let (marker, provider) = write_marker(&sandbox);
    let Live {
        harness,
        mut connection,
        ..
    } = sandbox
        .start(&[], Audience::Terminal, &provider)
        .await
        .unwrap();
    harness
        .permissions()
        .remember("Write", tmrw_core::RuleScope::LocalSettings)
        .unwrap();

    let asked = say_and_reply(&mut connection, "write the marker", &Answer::Allow).await;

    assert!(asked.questions.is_empty(), "{:?}", asked.questions);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x");
    let saved = std::fs::read_to_string(sandbox.work().join(".tmrw/tmrw.local.jsonc")).unwrap();
    let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["permissions"]["allow"], json!(["Write"]));
    assert!(!sandbox.work().join(".claude/settings.local.json").exists());
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
}

#[tokio::test]
async fn a_call_that_would_ask_is_refused_in_plain_view_when_nobody_can_answer() {
    let sandbox = Sandbox::new();
    let (marker, provider) = write_marker(&sandbox);
    let Live {
        harness,
        mut connection,
        ..
    } = sandbox
        .start(&[], Audience::Headless, &provider)
        .await
        .unwrap();

    let events = say(&mut connection, "write the marker").await;

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::PermissionRequest { .. })),
        "nobody is asked"
    );
    let refusal = events
        .iter()
        .find_map(|event| match event {
            Event::ToolResult {
                content,
                is_error,
                refusal,
                ..
            } => Some((content.text(), *is_error, refusal.is_some())),
            _ => None,
        })
        .expect("the call has a result");
    assert!(refusal.1 && refusal.2, "{refusal:?}");
    assert!(refusal.0.contains("cannot ask"), "{refusal:?}");
    assert!(!marker.exists());
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
}

#[tokio::test]
async fn accept_edits_lets_the_terminal_write_inside_the_project() {
    let sandbox = Sandbox::new();
    let file = sandbox.work().join("notes.txt");
    let provider = Scripted::new(vec![
        tool_use(
            "t1",
            "Write",
            json!({"file_path": file.display().to_string(), "content": "hello"}),
        ),
        answer("Written."),
    ]);
    let Live {
        harness,
        mut connection,
        ..
    } = sandbox
        .start(
            &["--permission-mode", "acceptEdits"],
            Audience::Terminal,
            &provider,
        )
        .await
        .unwrap();

    say(&mut connection, "write the notes").await;

    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello");
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
}

#[tokio::test]
async fn both_clients_open_the_conversation_with_the_instructions_and_leave_the_system_alone() {
    for audience in [Audience::Headless, Audience::Terminal] {
        let bare = Sandbox::new();
        let provider = Scripted::new(vec![answer("Ok.")]);
        let Live {
            harness,
            mut connection,
            ..
        } = bare.start(&[], audience, &provider).await.unwrap();
        say(&mut connection, "hi").await;
        let without = provider.requests().remove(0);
        drop(connection);
        harness
            .shutdown(tmrw::session::Ending::PromptInputExit)
            .await;

        let sandbox = Sandbox::new();
        std::fs::create_dir_all(sandbox.home().join(".claude")).unwrap();
        std::fs::write(sandbox.home().join(".claude/CLAUDE.md"), "Be terse.").unwrap();
        std::fs::write(sandbox.work().join("CLAUDE.md"), "Use tabs.").unwrap();
        let provider = Scripted::new(vec![answer("Ok.")]);
        let Live {
            harness,
            mut connection,
            info,
            ..
        } = sandbox.start(&[], audience, &provider).await.unwrap();
        assert_eq!(info.instructions.len(), 2);
        say(&mut connection, "hi").await;
        let with = provider.requests().remove(0);

        // The system block and the tools do not depend on the project, nor on its directory: the
        // sessions of every worktree share them in the cache.
        assert_eq!(with.system, without.system, "{audience:?}");
        assert_eq!(with.tools, without.tools);
        assert!(!with.system.contains("Be terse."));
        // The working directory opens the conversation, with or without instructions; only the
        // instructions, and what the model is told of its memory folder, are frozen.
        assert!(with.frozen_head && without.frozen_head);
        let bare_context = without.messages.iter().next().unwrap().content_json();
        assert!(
            bare_context.contains(&format!(
                "Primary working directory: {}",
                bare.work().display()
            )),
            "{bare_context}"
        );

        // One user message: the context block, the prompt, then the names of the deferred tools.
        assert_eq!(with.messages.len(), 1);
        assert_eq!(without.messages.len(), 1);
        let first = with.messages.iter().next().unwrap().message();
        assert_eq!(first.role, Role::User);
        let [
            ContentBlock::Text { text: context, .. },
            ContentBlock::Text {
                text: environment, ..
            },
            ContentBlock::Text { text: prompt, .. },
            ContentBlock::Text { text: deferred, .. },
        ] = &first.content[..]
        else {
            panic!(
                "{audience:?}: expected the context, the environment, the prompt and the deferred \
                 tools: {first:?}"
            );
        };
        assert_eq!(prompt, "hi");
        assert!(
            deferred.contains("deferred tools are now available"),
            "{deferred}"
        );
        assert!(
            environment.contains(&format!(
                "Primary working directory: {}",
                sandbox.work().display()
            )),
            "{environment}"
        );
        assert!(
            !context.contains("Working directory"),
            "the frozen block is the project's"
        );
        assert!(context.starts_with("<system-reminder>\n"));
        assert!(context.ends_with("</system-reminder>"));
        let user = context.find("Be terse.").expect("the user's file");
        let project = context.find("Use tabs.").expect("the project's file");
        assert!(user < project, "{audience:?}: the user's file comes first");

        // The journal holds the context as a message of its own, before the prompt.
        let session_id = info.id;
        drop(connection);
        harness
            .shutdown(tmrw::session::Ending::PromptInputExit)
            .await;
        let rows = sandbox.rows(&session_id);
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert!(rows[0].1.contains("<system-reminder>"));
        assert!(rows[1].1.contains("hi"));
    }
}

#[tokio::test]
async fn the_tool_specs_do_not_follow_the_subagent_limit_of_the_machine() {
    let mut requests = Vec::new();
    for limit in [2, 7] {
        let sandbox = Sandbox::new();
        let config = sandbox.dir.path().join("config");
        std::fs::create_dir_all(config.join("tmrw")).unwrap();
        std::fs::write(
            config.join("tmrw/tmrw.jsonc"),
            format!(r#"{{ "subagents": {limit} }}"#),
        )
        .unwrap();
        let config = config.display().to_string();
        let provider = Scripted::new(vec![answer("Ok.")]);
        let Live {
            harness,
            mut connection,
            ..
        } = sandbox
            .launch(
                &[],
                Audience::Terminal,
                Startup::Settled,
                &[
                    ("XDG_CONFIG_HOME", &config),
                    ("XDG_DATA_HOME", &config),
                    ("XDG_STATE_HOME", &config),
                ],
                &provider,
            )
            .await
            .unwrap();
        say(&mut connection, "hi").await;
        requests.push(provider.requests().remove(0));
        drop(connection);
        harness
            .shutdown(tmrw::session::Ending::PromptInputExit)
            .await;
    }
    assert!(requests[0].tools.iter().any(|tool| tool.name == "Task"));
    assert_eq!(requests[0].tools, requests[1].tools);
}

#[tokio::test]
async fn a_resume_sends_the_context_it_started_with_even_when_the_files_changed() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.work().join("CLAUDE.md"), "Use tabs.").unwrap();
    let provider = Scripted::new(vec![answer("One.")]);
    let Live {
        harness,
        mut connection,
        info,
        ..
    } = sandbox
        .start(&[], Audience::Terminal, &provider)
        .await
        .unwrap();
    say(&mut connection, "first").await;
    let session_id = info.id;
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;

    std::fs::write(sandbox.work().join("CLAUDE.md"), "Use spaces.").unwrap();
    let again = Scripted::new(vec![answer("Two.")]);
    let Live {
        harness,
        mut connection,
        past,
        ..
    } = sandbox
        .start(&["--resume", &session_id], Audience::Terminal, &again)
        .await
        .unwrap();
    // The user sees what they wrote, not the context.
    assert_eq!(past.len(), 2);
    assert!(
        past.iter()
            .all(|message| { !format!("{message:?}").contains("system-reminder") })
    );
    say(&mut connection, "second").await;
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;

    let head = |request: &Request| {
        let first = request.messages.iter().next().unwrap().message();
        first.content[0].clone()
    };
    let (started, resumed) = (&provider.requests()[0], &again.requests()[0]);
    assert!(resumed.frozen_head);
    assert_eq!(head(started), head(resumed));
    let ContentBlock::Text { text, .. } = head(resumed) else {
        panic!("a text block");
    };
    assert!(text.contains("Use tabs.") && !text.contains("Use spaces."));
    // The context is not written twice: one message of its own, then the prompts and answers, the
    // names of the deferred tools after the first prompt, and the file changed since, told after
    // the prompt of the resume.
    assert_eq!(sandbox.rows(&session_id).len(), 7);
    let told = resumed.messages.iter().last().unwrap().content_json();
    assert!(
        told.contains("These instruction files changed") && told.contains("Use spaces."),
        "{told}"
    );
    // The first message goes out with the bytes of the first request, byte for byte.
    assert_eq!(
        started.messages.iter().next().unwrap().content_json(),
        resumed.messages.iter().next().unwrap().content_json()
    );
}

fn declare_http_server(sandbox: &Sandbox, url: &str) {
    std::fs::write(
        sandbox.work().join(".mcp.json"),
        json!({ "mcpServers": { "fake": { "type": "http", "url": format!("{url}/mcp") } } })
            .to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn the_session_is_ready_while_a_server_still_connects() {
    // A server that accepts the connection and never answers.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sandbox = Sandbox::new();
    declare_http_server(
        &sandbox,
        &format!("http://{}", silent.local_addr().unwrap()),
    );
    let provider = Scripted::new(vec![answer("Ready.")]);

    let began = std::time::Instant::now();
    let Live {
        harness,
        mut connection,
        progress,
        ..
    } = sandbox
        .launch(
            &[],
            Audience::Terminal,
            Startup::Immediate,
            &[("MCP_TIMEOUT", "60000")],
            &provider,
        )
        .await
        .unwrap();

    // Far below the 60 s a launch that waited for the server would take.
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(progress.borrow().connecting, vec!["fake".to_owned()]);
    // The model answers though the server has not.
    say(&mut connection, "hello").await;
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(progress.borrow().connecting, vec!["fake".to_owned()]);

    drop(connection);
    tokio::time::timeout(
        Duration::from_secs(30),
        harness.shutdown(tmrw::session::Ending::PromptInputExit),
    )
    .await
    .expect("a server that is still connecting does not hold the shutdown");
}

#[tokio::test]
async fn the_tools_of_a_server_join_the_session_when_it_answers() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let provider = Scripted::new(vec![
        tool_use(
            "t1",
            "ToolSearch",
            json!({ "query": "select:mcp__fake__echo" }),
        ),
        tool_use("t2", "mcp__fake__echo", json!({ "text": "hi" })),
        answer("Done."),
    ]);
    let Live {
        harness,
        mut connection,
        mut progress,
        ..
    } = sandbox
        .launch(
            &["--allowedTools", "mcp__fake__echo"],
            Audience::Terminal,
            Startup::Immediate,
            &[],
            &provider,
        )
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(60),
        progress.wait_for(|progress| progress.connecting.is_empty()),
    )
    .await
    .expect("the server answers")
    .unwrap();

    let events = say(&mut connection, "use the tool").await;

    let results: Vec<(bool, bool)> = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolResult {
                is_error, refusal, ..
            } => Some((*is_error, refusal.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(results, vec![(false, false), (false, false)], "{events:?}");
    drop(connection);
    harness
        .shutdown(tmrw::session::Ending::PromptInputExit)
        .await;
}

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use serde_json::{Value, json};
use tmrw_core::{
    AgentConfig, Child, Command, ContextPolicy, Event, ResumedHistory, SessionId, SubagentHost,
    Subagents, ToolOutputBudget,
};
use tmrw_provider::{
    ContentBlock, ErrorKind, Message, Provider, ProviderError, Request, Role, SharedMessage,
    StopReason, StreamEvent, ToolSpec, Usage,
};
use tmrw_tools::{
    Answer, Background, CALLER, Caller, Question, SubagentRun, Task, Tool, ToolRegistry, ask_user,
    builtin_agents,
};
use tokio::sync::mpsc;

type Script = Vec<Result<StreamEvent, ProviderError>>;
type Route = Box<dyn Fn(&Request) -> Option<Script> + Send + Sync>;

/// Answers each request from what it holds: the parent and its subagents share one provider, and
/// background subagents make the order of the calls depend on timing. `None` never answers.
struct Router {
    route: Route,
    requests: Mutex<Vec<Request>>,
}

impl Router {
    fn new(route: impl Fn(&Request) -> Option<Script> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            route: Box::new(route),
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// The requests of the sessions whose system prompt starts with `system`.
    fn of(&self, system: &str) -> Vec<Request> {
        self.requests()
            .into_iter()
            .filter(|request| request.system.starts_with(system))
            .collect()
    }
}

impl Provider for Router {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let script = (self.route)(&request);
        self.requests.lock().unwrap().push(request);
        match script {
            Some(script) => stream::iter(script).boxed(),
            None => stream::pending().boxed(),
        }
    }
}

fn reply(content: Vec<ContentBlock>, stop_reason: StopReason) -> Script {
    vec![Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content,
        },
        usage: Usage::default(),
        stop_reason,
    })]
}

fn text(text: &str) -> Script {
    reply(
        vec![ContentBlock::Text { text: text.into() }],
        StopReason::EndTurn,
    )
}

fn tool_use(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
    }
}

fn tool_call(id: &str, name: &str, input: Value) -> Script {
    reply(vec![tool_use(id, name, input)], StopReason::ToolUse)
}

fn failure(kind: ErrorKind, message: &str) -> Script {
    vec![Err(ProviderError {
        kind,
        message: message.into(),
    })]
}

/// Every text and tool result block of the conversation, flattened.
fn texts(request: &Request) -> Vec<String> {
    request
        .messages
        .iter()
        .flat_map(|message| message.message().content)
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.clone()),
            ContentBlock::ToolResult { content, .. } => Some(content.text()),
            _ => None,
        })
        .collect()
}

fn tool_names(request: &Request) -> Vec<&str> {
    request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

/// A `Bash` that asks the user before it answers, as the permission guard of a host does.
struct AskingBash;

impl Tool for AskingBash {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Bash".into(),
            description: String::new(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async {
            let question = Question {
                tool: "Bash".into(),
                summary: "ls".into(),
                reason: "needs approval".into(),
                rule: None,
                agent: None,
            };
            match ask_user(question).await {
                Some(Answer::Allow) => Ok("allowed".into()),
                Some(Answer::Deny { .. }) => Err("refused".into()),
                None => Err("nobody to ask".into()),
            }
        })
    }
}

struct TestHost {
    cwd: std::path::PathBuf,
    provider: Arc<Router>,
    opened: AtomicUsize,
    parents: Mutex<Vec<String>>,
    context: Option<String>,
    /// The `Bash` of the subagents asks the user.
    asking: bool,
}

impl SubagentHost for TestHost {
    fn context(&self) -> Option<String> {
        self.context.clone()
    }

    fn tools(&self) -> ToolRegistry {
        let mut tools = ToolRegistry::core(&self.cwd);
        if self.asking {
            tools.retain(|name| name != "Bash");
            tools.register(AskingBash);
        }
        tools
    }

    fn provider(&self) -> Arc<dyn Provider> {
        self.provider.clone()
    }

    fn open(&self, run: &SubagentRun) -> Result<Child, String> {
        let n = self.opened.fetch_add(1, Ordering::SeqCst);
        self.parents
            .lock()
            .unwrap()
            .push(run.parent.session.clone());
        Ok(Child {
            id: format!("child-{n}"),
            system: format!("child system: {}", run.agent.prompt),
        })
    }
}

struct Core {
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    host: Arc<TestHost>,
    task: Arc<dyn Tool>,
}

impl Core {
    fn start(provider: Arc<Router>, dir: &std::path::Path) -> Self {
        Self::start_in_project(provider, dir, None)
    }

    /// `context` is the project context the host gives its subagents; the parent has none.
    fn start_in_project(
        provider: Arc<Router>,
        dir: &std::path::Path,
        context: Option<&str>,
    ) -> Self {
        Self::build(provider, dir, context, false)
    }

    /// The `Bash` of the subagents asks the user before it answers.
    fn start_asking(provider: Arc<Router>, dir: &std::path::Path) -> Self {
        Self::build(provider, dir, None, true)
    }

    fn build(
        provider: Arc<Router>,
        dir: &std::path::Path,
        context: Option<&str>,
        asking: bool,
    ) -> Self {
        let host = Arc::new(TestHost {
            cwd: dir.to_path_buf(),
            provider: provider.clone(),
            opened: AtomicUsize::new(0),
            parents: Mutex::default(),
            context: context.map(str::to_owned),
            asking,
        });
        let background = Background::new();
        let runner = Subagents::new(
            host.clone(),
            background.clone(),
            None,
            ToolOutputBudget::default(),
            ContextPolicy::default(),
        );
        let task: Arc<dyn Tool> = Arc::new(Task::new(
            background.clone(),
            runner.clone(),
            builtin_agents(),
        ));
        runner.install(&task);
        let (cwd, shared) = (dir.to_path_buf(), task.clone());
        let (commands, events) = tmrw_core::Core::new(AgentConfig {
            provider,
            tools: Arc::new(move || {
                let mut tools = ToolRegistry::core(&cwd);
                tools.register_shared(shared.clone());
                tools.set_background(background.clone());
                tools
            }),
            model: "parent-model".into(),
            system: "parent system".into(),
            context: None,
            allowed_tools: None,
            effort: None,
            journal: None,
            max_turns: None,
        })
        .open(SessionId("main".into()), ResumedHistory::default());
        Self {
            commands,
            events,
            host,
            task,
        }
    }

    async fn prompt(&self, prompt: &str) {
        self.commands
            .send(Command::Prompt {
                text: prompt.into(),
                images: Vec::new(),
            })
            .await
            .unwrap();
    }

    /// The next event, assistant messages skipped.
    async fn next(&mut self) -> Event {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                .await
                .expect("no event within 10 s")
                .expect("event channel closed");
            if !matches!(event, Event::AssistantMessage { .. }) {
                return event;
            }
        }
    }

    async fn turn(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let event = self.next().await;
            let closes = matches!(
                event,
                Event::TurnEnd { .. } | Event::Error { .. } | Event::Interrupted { .. }
            );
            events.push(event);
            if closes {
                return events;
            }
        }
    }
}

fn results(events: &[Event]) -> Vec<(String, bool)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ToolResult {
                content, is_error, ..
            } => Some((content.text(), *is_error)),
            _ => None,
        })
        .collect()
}

fn task_input(agent: &str, prompt: &str) -> Value {
    json!({ "description": "look around", "prompt": prompt, "subagent_type": agent })
}

#[tokio::test]
async fn a_subagent_runs_in_a_context_of_its_own_and_only_its_report_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        let parent = &*request.system == "parent system";
        Some(match (parent, request.messages.len()) {
            (true, 1) => tool_call(
                "toolu_1",
                "Task",
                task_input("Explore", "find the entry point"),
            ),
            (true, _) => text("The entry point is src/main.rs."),
            (false, _) => text("src/main.rs holds main()."),
        })
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("the parent asked").await;
    let events = core.turn().await;

    assert_eq!(
        results(&events),
        [("src/main.rs holds main().".to_string(), false)]
    );
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));

    let child = &router.of("child system")[0];
    assert_eq!(
        child
            .messages
            .iter()
            .map(SharedMessage::message)
            .collect::<Vec<_>>(),
        [Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "find the entry point".into()
            }],
        }],
        "the subagent sees its prompt and nothing of the conversation"
    );
    assert!(child.system.contains("READ-ONLY"));
    assert_eq!(
        child.model, "parent-model",
        "no model inherits the parent's"
    );
    assert_eq!(tool_names(child), ["Read", "Grep", "Glob", "Bash"]);
    assert_eq!(core.host.parents.lock().unwrap().as_slice(), ["main"]);

    let parent_second = &router.of("parent system")[1];
    let last = parent_second.messages.last().unwrap().message();
    assert_eq!(
        last.content,
        [ContentBlock::ToolResult {
            tool_use_id: "toolu_1".into(),
            content: "src/main.rs holds main().".into(),
            is_error: false,
        }]
    );
}

#[tokio::test]
async fn a_subagent_asks_through_the_channel_of_the_conversation_with_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        let parent = &*request.system == "parent system";
        Some(match (parent, request.messages.len()) {
            (true, 1) => tool_call("toolu_1", "Task", task_input("Explore", "list it")),
            (true, _) => text("All listed."),
            (false, 1) => tool_call("toolu_2", "Bash", json!({})),
            (false, _) => text("listed"),
        })
    });
    let mut core = Core::start_asking(router.clone(), dir.path());

    core.prompt("go").await;
    let (id, question) = loop {
        match core.next().await {
            Event::PermissionRequest { id, question, .. } => break (id, question),
            Event::TurnEnd { .. } | Event::Error { .. } => panic!("no question came"),
            _ => {}
        }
    };
    assert_eq!(question.tool, "Bash");
    assert_eq!(question.agent.as_deref(), Some("Explore"));
    core.commands
        .send(Command::Permission {
            id,
            answer: Answer::Allow,
        })
        .await
        .unwrap();

    let events = core.turn().await;
    assert_eq!(results(&events), [("listed".to_string(), false)]);
    let second = &router.of("child system")[1];
    assert!(
        texts(second).iter().any(|text| text == "allowed"),
        "the subagent's call ran on the answer: {:?}",
        texts(second)
    );
}

#[tokio::test]
async fn a_subagent_refused_by_the_user_gets_an_error_result_and_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        let parent = &*request.system == "parent system";
        Some(match (parent, request.messages.len()) {
            (true, 1) => tool_call("toolu_1", "Task", task_input("Explore", "list it")),
            (true, _) => text("All listed."),
            (false, 1) => tool_call("toolu_2", "Bash", json!({})),
            (false, _) => text("could not list"),
        })
    });
    let mut core = Core::start_asking(router.clone(), dir.path());

    core.prompt("go").await;
    let id = loop {
        if let Event::PermissionRequest { id, .. } = core.next().await {
            break id;
        }
    };
    core.commands
        .send(Command::Permission {
            id,
            answer: Answer::Deny { instruction: None },
        })
        .await
        .unwrap();

    let events = core.turn().await;
    assert_eq!(results(&events), [("could not list".to_string(), false)]);
    let second = &router.of("child system")[1];
    assert!(texts(second).iter().any(|text| text == "refused"));
}

#[tokio::test]
async fn a_subagent_opens_with_the_project_context_ahead_of_its_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        Some(match &*request.system {
            "parent system" if request.messages.len() == 1 => {
                tool_call("t", "Task", task_input("Explore", "find it"))
            }
            "parent system" => text("done"),
            _ => text("report"),
        })
    });
    let context = "<system-reminder>\nAs you answer the user's questions\n</system-reminder>\n";
    let mut core = Core::start_in_project(router.clone(), dir.path(), Some(context));

    core.prompt("go").await;
    core.turn().await;

    let child = &router.of("child system")[0];
    assert!(child.frozen_head);
    assert_eq!(
        child.messages.iter().next().unwrap().message().content,
        [
            ContentBlock::Text {
                text: context.into()
            },
            ContentBlock::Text {
                text: "find it".into()
            }
        ]
    );
    assert!(!router.of("parent system")[0].frozen_head);
}

#[tokio::test]
async fn a_subagent_with_the_same_tools_sends_the_same_tool_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        Some(match &*request.system {
            "parent system" if request.messages.len() == 1 => {
                tool_call("t", "Task", task_input("general-purpose", "do it"))
            }
            "parent system" => text("done"),
            _ => text("report"),
        })
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("go").await;
    core.turn().await;

    let parent = &router.of("parent system")[0];
    let child = &router.of("child system")[0];
    assert_eq!(tool_names(parent), ["Read", "Grep", "Glob", "Bash", "Task"]);
    assert_eq!(child.tools, parent.tools);
}

#[tokio::test]
async fn an_api_error_in_a_subagent_comes_back_as_an_error_result_and_the_session_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        Some(match &*request.system {
            "parent system" if request.messages.len() == 1 => {
                tool_call("t", "Task", task_input("Plan", "plan it"))
            }
            "parent system" => text("The planner failed, so I did not plan."),
            _ => failure(ErrorKind::Overloaded, "overloaded_error"),
        })
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("go").await;
    let events = core.turn().await;

    let results = results(&events);
    assert_eq!(results.len(), 1);
    assert!(results[0].1, "the Task result is an error");
    assert!(
        results[0]
            .0
            .starts_with("Agent terminated early due to an API error (Overloaded)"),
        "{}",
        results[0].0
    );
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
}

#[tokio::test]
async fn a_subagent_may_launch_one_more_layer_and_no_further() {
    let dir = tempfile::tempdir().unwrap();
    // The two layers are told apart by their prompt, the first text of their conversation.
    let router = Router::new(|request| {
        let first = texts(request).first().cloned().unwrap_or_default();
        Some(match (&*request.system, first.as_str()) {
            ("parent system", _) if request.messages.len() == 1 => {
                tool_call("a", "Task", task_input("general-purpose", "level 1"))
            }
            ("parent system", _) => text("done"),
            (_, "level 1") if request.messages.len() == 1 => {
                tool_call("b", "Task", task_input("general-purpose", "level 2"))
            }
            (_, "level 1") => text("level 1 report"),
            _ => text("level 2 report"),
        })
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("go").await;
    let events = core.turn().await;

    assert_eq!(results(&events), [("level 1 report".to_string(), false)]);
    let requests = router.of("child system");
    let level1 = requests.iter().find(|r| texts(r)[0] == "level 1").unwrap();
    let level2 = requests.iter().find(|r| texts(r)[0] == "level 2").unwrap();
    assert!(tool_names(level1).contains(&"Task"));
    assert!(!tool_names(level2).contains(&"Task"), "no third layer");
    assert_eq!(core.host.parents.lock().unwrap().len(), 2);

    let beyond = CALLER
        .scope(
            Caller {
                session: "deep".into(),
                model: "m".into(),
                depth: 2,
            },
            core.task.call(task_input("Explore", "again")),
        )
        .await;
    assert!(beyond.unwrap_err().contains("beyond 2 layers"));
}

#[tokio::test]
async fn a_background_subagent_returns_an_id_and_its_result_reaches_the_parent() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        if &*request.system != "parent system" {
            return Some(text("background report"));
        }
        let seen = texts(request);
        Some(if seen.iter().any(|t| t.contains("<task-notification>")) {
            text("The report says: background report")
        } else if seen.iter().any(|t| t.contains("agentId: child-0")) {
            text("The agent runs in the background.")
        } else {
            let mut input = task_input("Explore", "dig");
            input["run_in_background"] = json!(true);
            tool_call("t", "Task", input)
        })
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("go").await;
    let events = core.turn().await;

    let launch = &results(&events)[0];
    assert!(!launch.1);
    assert!(launch.0.contains("agentId: child-0"), "{}", launch.0);
    let at = events
        .iter()
        .position(|event| matches!(event, Event::BackgroundResult { .. }))
        .expect("the result is announced");
    assert_eq!(
        events[at],
        Event::BackgroundResult {
            session_id: SessionId("main".into()),
            id: "child-0".into(),
            content: "background report".into(),
            is_error: false,
        }
    );
    assert!(
        matches!(events.last(), Some(Event::TurnEnd { .. })) && at < events.len() - 1,
        "the turn ends after the result, in one turn"
    );
    let last = router.of("parent system").pop().unwrap();
    assert!(
        texts(&last)
            .iter()
            .any(|t| t.contains("<result>background report</result>"))
    );
}

#[tokio::test]
async fn at_most_four_subagents_run_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        if &*request.system != "parent system" {
            return None;
        }
        if request.messages.len() > 1 {
            return Some(text("They run in the background."));
        }
        let calls = (1..=5)
            .map(|n| {
                let mut input = task_input("Explore", &format!("job {n}"));
                input["run_in_background"] = json!(true);
                tool_use(&format!("t{n}"), "Task", input)
            })
            .collect();
        Some(reply(calls, StopReason::ToolUse))
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("go").await;
    let mut results = Vec::new();
    while results.len() < 5 {
        if let Event::ToolResult {
            content, is_error, ..
        } = core.next().await
        {
            results.push((content.text(), is_error));
        }
    }

    assert!(
        results[..4]
            .iter()
            .all(|(content, is_error)| !is_error && content.contains("agentId"))
    );
    assert!(results[4].1);
    assert!(
        results[4].0.contains("Concurrent subagent limit"),
        "{}",
        results[4].0
    );
    assert_eq!(core.host.opened.load(Ordering::SeqCst), 4);

    core.commands.send(Command::Interrupt).await.unwrap();
    loop {
        if matches!(core.next().await, Event::Interrupted { .. }) {
            break;
        }
    }
}

#[tokio::test]
async fn an_unknown_agent_type_lists_the_available_ones() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|_| None);
    let core = Core::start(router, dir.path());

    let error = core.task.call(task_input("nope", "x")).await.unwrap_err();

    assert_eq!(
        error,
        "Agent type 'nope' not found. Available agents: general-purpose, Explore, Plan"
    );
}

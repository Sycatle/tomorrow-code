use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use serde_json::{Value, json};
use tmrw_core::{
    AgentConfig, Child, Command, ContextEdit, ContextPolicy, Event, Inherited, Journal,
    ResumedHistory, SessionId, StoppedBy, SubagentEnd, SubagentHost, Subagents, ToolOutputBudget,
};
use tmrw_provider::{
    AccountSwitch, CacheMode, CacheTurn, Capabilities, ContentBlock, ErrorKind, Message, Provider,
    ProviderError, Request, Role, SharedMessage, StopReason, StreamEvent, ToolSpec, Usage,
};
use tmrw_tools::{
    AgentDef, Answer, Background, CALLER, Caller, ExtensionRoots, InjectionFailure, Injector,
    KeptWorktree, Preloaded, Question, Skills, SubagentLimits, SubagentRun, Task, Tool,
    ToolRegistry, ask_user, builtin_agents,
};
use tokio::sync::mpsc;

type Script = Vec<Result<StreamEvent, ProviderError>>;

/// A model nobody knows the cache of.
const PARENT_MODEL: &str = "parent-model";
type Route = Box<dyn Fn(&Request) -> Option<Script> + Send + Sync>;

/// Answers each request from what it holds: the parent and its subagents share one provider, and
/// background subagents make the order of the calls depend on timing. `None` never answers.
struct Router {
    route: Route,
    requests: Mutex<Vec<Request>>,
    /// With a prompt cache: the prefixes of the subagents in it, each one only once the reply
    /// that wrote it is over, as a cache that is written while the request is read.
    cache: Option<Arc<Mutex<HashSet<String>>>>,
    /// The prefixes of the subagents written, one entry per write.
    writes: Mutex<Vec<String>>,
}

/// How long a reply of a subagent takes, in a router with a cache.
const REPLY: Duration = Duration::from_millis(200);

impl Router {
    fn new(route: impl Fn(&Request) -> Option<Script> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            route: Box::new(route),
            requests: Mutex::default(),
            cache: None,
            writes: Mutex::default(),
        })
    }

    /// A router whose subagents share a prompt cache.
    fn cached(route: impl Fn(&Request) -> Option<Script> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            route: Box::new(route),
            requests: Mutex::default(),
            cache: Some(Arc::default()),
            writes: Mutex::default(),
        })
    }

    fn writes(&self) -> Vec<String> {
        self.writes.lock().unwrap().clone()
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// The requests of the main conversation.
    fn parent(&self) -> Vec<Request> {
        self.requests()
            .into_iter()
            .filter(|request| &*request.system == "parent system")
            .collect()
    }

    /// The requests of the subagents, whose system prompt is their agent's.
    fn children(&self) -> Vec<Request> {
        self.requests()
            .into_iter()
            .filter(|request| &*request.system != "parent system")
            .collect()
    }
}

/// The prefix a subagent shares with its siblings: the system prompt, the tools and the
/// project context that opens the conversation.
fn shared_prefix(request: &Request) -> String {
    let head = request
        .messages
        .first()
        .and_then(|first| match first.message().content.first() {
            Some(ContentBlock::Text { text, .. }) if text.starts_with("<project>") => {
                Some(text.clone())
            }
            _ => None,
        })
        .unwrap_or_default();
    format!(
        "{}|{}|{head}",
        request.system,
        tool_names(request).join(",")
    )
}

impl Provider for Router {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let script = (self.route)(&request);
        let cache = self
            .cache
            .clone()
            .filter(|_| !request.system.starts_with("parent"));
        let prefix = shared_prefix(&request);
        self.requests.lock().unwrap().push(request);
        let Some(mut script) = script else {
            return stream::pending().boxed();
        };
        let Some(cache) = cache else {
            return stream::iter(script).boxed();
        };
        if !cache.lock().unwrap().contains(&prefix) {
            self.writes.lock().unwrap().push(prefix.clone());
        }
        // The entry is written once the request is read, when the answer begins; the answer
        // itself takes its time.
        stream::once(async move {
            cache.lock().unwrap().insert(prefix);
            Ok(StreamEvent::Started {
                usage: Usage::default(),
            })
        })
        .chain(
            stream::once(tokio::time::sleep(REPLY))
                .filter_map(|()| async { None })
                .chain(stream::iter(std::mem::take(&mut script))),
        )
        .boxed()
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            cache: match self.cache {
                Some(_) => CacheMode::Breakpoints,
                None => CacheMode::None,
            },
            ..Capabilities::default()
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
    reply(vec![ContentBlock::text(text)], StopReason::EndTurn)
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
            ContentBlock::Text { text, .. } => Some(text.clone()),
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

/// The `!` commands of the skills: none runs.
struct NoShell;

impl Injector for NoShell {
    fn run<'a>(
        &'a self,
        _: &'a str,
        _: &'a [String],
    ) -> BoxFuture<'a, Result<String, InjectionFailure>> {
        Box::pin(async { Err(InjectionFailure::Failed("no shell".into())) })
    }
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
                agent: None,
                topic: tmrw_core::Topic::Call {
                    summary: "ls".into(),
                    reason: "needs approval".into(),
                    rule: None,
                    caution: None,
                },
            };
            match ask_user(question).await {
                Some(Answer::Allow | Answer::AllowIn { .. }) => Ok("allowed".into()),
                Some(Answer::Deny { .. } | Answer::Replied { .. } | Answer::Edited { .. }) => {
                    Err("refused".into())
                }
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
    /// The subagents whose run is over.
    closed: Mutex<Vec<String>>,
    /// The skills every subagent preloads, by name.
    preloads: Mutex<Option<(Skills, Vec<String>)>>,
    context: Option<String>,
    /// The `Bash` of the subagents asks the user.
    asking: bool,
    /// The subagents send the parent's system prompt.
    shares: bool,
    /// The subagents whose definition asks for a worktree.
    isolated: Mutex<Vec<String>>,
}

impl SubagentHost for TestHost {
    fn system(&self, _model: &str) -> Option<String> {
        self.shares.then(|| "parent system".into())
    }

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

    fn open<'a>(&'a self, run: &'a SubagentRun) -> BoxFuture<'a, Result<Child, String>> {
        Box::pin(async move {
            let n = self.opened.fetch_add(1, Ordering::SeqCst);
            self.parents
                .lock()
                .unwrap()
                .push(run.parent.session.to_string());
            let id = format!("child-{n}");
            if run.agent.isolation.is_some() {
                self.isolated.lock().unwrap().push(id.clone());
            }
            Ok(Child { id })
        })
    }

    fn environment(&self, child: &str) -> Option<String> {
        let isolated = self.isolated.lock().unwrap().iter().any(|id| id == child);
        isolated.then(|| format!("environment of the worktree of {child}"))
    }

    fn finish<'a>(&'a self, child: &'a str) -> BoxFuture<'a, Option<KeptWorktree>> {
        Box::pin(async move {
            let isolated = self.isolated.lock().unwrap().iter().any(|id| id == child);
            isolated.then(|| KeptWorktree::new(std::path::Path::new("/w"), child))
        })
    }

    fn close(&self, child: &str) {
        self.closed.lock().unwrap().push(child.to_owned());
    }

    fn preload<'a>(&'a self, agent: &'a AgentDef, child: &'a str) -> BoxFuture<'a, Vec<Preloaded>> {
        Box::pin(async move {
            let Some((skills, names)) = self.preloads.lock().unwrap().clone() else {
                return Vec::new();
            };
            skills
                .preload(&agent.name, &names, child, &NoShell)
                .await
                .loaded
        })
    }
}

/// What a test session sets beyond the defaults.
#[derive(Default)]
struct Options {
    /// The `allowed_tools` of the main session and of its subagents.
    allowed_tools: Option<Vec<String>>,
    journaled: Option<Journaled>,
}

/// A journal for the session tree, and the model calls each subagent may make.
struct Journaled {
    journal: Arc<dyn Journal>,
    max_turns: Option<u32>,
}

/// Keeps how each subagent's run ended, as it is told.
#[derive(Default)]
struct Ends(Mutex<Vec<(String, SubagentEnd)>>);

impl Ends {
    fn of(&self, child: &str) -> Option<SubagentEnd> {
        let ends = self.0.lock().unwrap();
        ends.iter()
            .find(|(id, _)| id == child)
            .map(|(_, end)| end.clone())
    }

    /// The end of `child`, once its run journaled it.
    async fn awaited(&self, child: &str) -> SubagentEnd {
        for _ in 0..500 {
            if let Some(end) = self.of(child) {
                return end;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no end journaled for {child}");
    }
}

impl Journal for Ends {
    fn append(&self, _: &SessionId, _: &SharedMessage) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn open_child(&self, _: &SessionId, _: &SessionId) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn subagent_end(&self, session: &SessionId, end: &SubagentEnd) -> BoxFuture<'static, ()> {
        // Kept by the call, as the journal of a host queues it.
        self.0
            .lock()
            .unwrap()
            .push((session.0.clone(), end.clone()));
        Box::pin(async {})
    }

    fn account_switch(&self, _: &SessionId, _: &AccountSwitch) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn edit(&self, _: &SessionId, _: &ContextEdit) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn cache_turn(&self, _: &SessionId, _: &CacheTurn) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

struct Core {
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
    host: Arc<TestHost>,
    task: Arc<dyn Tool>,
}

/// The project context of a test session.
enum Project<'a> {
    /// The host gives this one to the subagents; the parent has none.
    Subagents(Option<&'a str>),
    /// The parent opens with it too, and the subagents send the parent's system prompt.
    Shared(&'a str),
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
        Self::build(
            provider,
            dir,
            Project::Subagents(context),
            false,
            PARENT_MODEL,
            Background::new(),
            Options::default(),
        )
    }

    /// The `Bash` of the subagents asks the user before it answers.
    fn start_asking(provider: Arc<Router>, dir: &std::path::Path) -> Self {
        Self::build(
            provider,
            dir,
            Project::Subagents(None),
            true,
            PARENT_MODEL,
            Background::new(),
            Options::default(),
        )
    }

    /// A Claude model, whose cache keeps an entry for a known time, and room for `subagents` at
    /// once.
    fn start_on_claude(
        provider: Arc<Router>,
        dir: &std::path::Path,
        context: &str,
        subagents: usize,
    ) -> Self {
        Self::build(
            provider,
            dir,
            Project::Subagents(Some(context)),
            false,
            "claude-sonnet-5-5",
            Background::with_limit(subagents),
            Options::default(),
        )
    }

    /// Subagents within `limits`.
    fn start_within(provider: Arc<Router>, dir: &std::path::Path, limits: SubagentLimits) -> Self {
        Self::build(
            provider,
            dir,
            Project::Subagents(None),
            false,
            PARENT_MODEL,
            Background::with_limits(limits),
            Options::default(),
        )
    }

    /// `allowed` is the `allowed_tools` of the main session and of its subagents.
    fn start_allowing(provider: Arc<Router>, dir: &std::path::Path, allowed: &[&str]) -> Self {
        let allowed = allowed.iter().map(ToString::to_string).collect();
        Self::build(
            provider,
            dir,
            Project::Subagents(None),
            false,
            PARENT_MODEL,
            Background::new(),
            Options {
                allowed_tools: Some(allowed),
                ..Options::default()
            },
        )
    }

    /// The parent opens with the project context `context` too, and the host gives the subagents
    /// its system prompt: their agent's prompt becomes their role.
    fn start_sharing(provider: Arc<Router>, dir: &std::path::Path, context: &str) -> Self {
        Self::build(
            provider,
            dir,
            Project::Shared(context),
            false,
            PARENT_MODEL,
            Background::new(),
            Options::default(),
        )
    }

    fn build(
        provider: Arc<Router>,
        dir: &std::path::Path,
        project: Project<'_>,
        asking: bool,
        model: &str,
        background: Arc<Background>,
        options: Options,
    ) -> Self {
        let Options {
            allowed_tools,
            journaled,
        } = options;
        let (journal, max_turns) = match journaled {
            Some(Journaled { journal, max_turns }) => (Some(journal), max_turns),
            None => (None, None),
        };
        let (context, shares) = match project {
            Project::Subagents(context) => (context, false),
            Project::Shared(context) => (Some(context), true),
        };
        let host = Arc::new(TestHost {
            cwd: dir.to_path_buf(),
            provider: provider.clone(),
            opened: AtomicUsize::new(0),
            parents: Mutex::default(),
            closed: Mutex::default(),
            preloads: Mutex::default(),
            context: context.map(str::to_owned),
            asking,
            shares,
            isolated: Mutex::default(),
        });
        let runner = Subagents::new(
            host.clone(),
            background.clone(),
            journal.clone(),
            ToolOutputBudget::default(),
            ContextPolicy::default(),
            Inherited {
                allowed_tools: allowed_tools.clone(),
                max_turns,
                ..Inherited::default()
            },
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
            model: model.into(),
            system: "parent system".into(),
            context: context.filter(|_| shares).map(str::to_owned),
            allowed_tools,
            effort: None,
            journal,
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

/// A call that waits for the agent's report.
fn task_input(agent: &str, prompt: &str) -> Value {
    json!({
        "description": "look around",
        "prompt": prompt,
        "subagent_type": agent,
        "run_in_background": false,
    })
}

#[tokio::test]
async fn the_session_tree_is_idle_only_while_its_sessions_wait_for_a_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let background = Background::new();
    let busy = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new({
        let (background, busy) = (background.clone(), busy.clone());
        move |_| {
            busy.lock().unwrap().push(background.idle_for().is_none());
            Some(text("done"))
        }
    });
    let mut core = Core::build(
        router,
        dir.path(),
        Project::Subagents(None),
        false,
        PARENT_MODEL,
        background.clone(),
        Options::default(),
    );
    let idle = async {
        while background.idle_for().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), idle)
        .await
        .expect("the session waits for a prompt");

    core.prompt("go").await;
    core.turn().await;

    assert_eq!(*busy.lock().unwrap(), [true], "not idle during the turn");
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

    let child = &router.children()[0];
    assert_eq!(
        child
            .messages
            .iter()
            .map(SharedMessage::message)
            .collect::<Vec<_>>(),
        [Message {
            role: Role::User,
            content: vec![ContentBlock::text("find the entry point")],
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
    assert_eq!(
        core.host.closed.lock().unwrap().as_slice(),
        ["child-0"],
        "the host hears that the subagent's run is over"
    );

    let parent_second = &router.parent()[1];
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
async fn a_subagent_in_a_worktree_opens_with_its_environment_and_its_report_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        let parent = &*request.system == "parent system";
        let mut call = task_input("Explore", "change it");
        call["isolation"] = json!("worktree");
        Some(match (parent, request.messages.len()) {
            (true, 1) => tool_call("toolu_1", "Task", call),
            (true, _) => text("Changed."),
            (false, _) => text("changed"),
        })
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("the parent asked").await;
    let events = core.turn().await;

    assert_eq!(
        results(&events),
        [(
            "changed\nworktreePath: /w\nworktreeBranch: child-0".to_string(),
            false
        )]
    );
    let child = &router.children()[0];
    let opening = format!("{:?}", child.messages[0].message());
    assert!(
        opening.contains("environment of the worktree of child-0"),
        "{opening}"
    );
    assert_eq!(core.host.closed.lock().unwrap().as_slice(), ["child-0"]);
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
    let second = &router.children()[1];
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
    let second = &router.children()[1];
    assert!(texts(second).iter().any(|text| text == "refused"));
}

#[tokio::test]
async fn a_subagent_opens_with_the_project_context_ahead_of_its_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        Some(match &*request.system {
            "parent system" if request.messages.len() == 1 => reply(
                vec![
                    tool_use("a", "Task", task_input("general-purpose", "find it")),
                    tool_use("b", "Task", task_input("Explore", "look")),
                ],
                StopReason::ToolUse,
            ),
            "parent system" => text("done"),
            _ => text("report"),
        })
    });
    let context = "<system-reminder>\nAs you answer the user's questions\n</system-reminder>\n";
    let mut core = Core::start_in_project(router.clone(), dir.path(), Some(context));

    core.prompt("go").await;
    core.turn().await;

    let children = router.children();
    let child = children
        .iter()
        .find(|child| texts(child).last().is_some_and(|last| last == "find it"))
        .unwrap();
    assert!(child.frozen_head);
    // Explore leaves the project's instructions out, as in Claude Code.
    let explore = children
        .iter()
        .find(|child| texts(child).last().is_some_and(|last| last == "look"))
        .unwrap();
    assert!(!explore.frozen_head);
    assert_eq!(
        explore.messages.iter().next().unwrap().message().content,
        [ContentBlock::text("look")]
    );
    assert_eq!(
        child.messages.iter().next().unwrap().message().content,
        [ContentBlock::text(context), ContentBlock::text("find it")]
    );
    assert!(!router.parent()[0].frozen_head);
}

#[tokio::test]
async fn the_call_names_the_model_and_the_effort_of_its_agent() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        Some(match &*request.system {
            "parent system" if request.messages.len() == 1 => {
                let mut input = task_input("general-purpose", "do it");
                input["model"] = json!("gpt-5-mini");
                input["effort"] = json!("low");
                tool_call("t", "Task", input)
            }
            "parent system" => text("done"),
            _ => text("report"),
        })
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("go").await;
    core.turn().await;

    let child = &router.children()[0];
    assert_eq!(child.model, "gpt-5-mini");
    assert_eq!(child.effort, Some(tmrw_provider::Effort::Low));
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

    let parent = &router.parent()[0];
    let child = &router.children()[0];
    assert_eq!(tool_names(parent), ["Read", "Grep", "Glob", "Bash", "Task"]);
    assert_eq!(child.tools, parent.tools);
}

/// The role block a subagent opens with, when it shares the parent's system prompt.
fn role_of(request: &Request) -> Option<String> {
    texts(request)
        .into_iter()
        .find(|text| text.starts_with("<system-reminder>\n# role\n"))
}

#[tokio::test]
async fn subagents_of_every_role_send_the_prefix_of_the_parent_and_their_role_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::new(|request| {
        Some(match role_of(request) {
            Some(_) => text("report"),
            None if request.messages.len() == 1 => reply(
                vec![
                    tool_use("a", "Task", task_input("general-purpose", "do it")),
                    tool_use("b", "Task", task_input("Explore", "find it")),
                    tool_use("c", "Task", task_input("Plan", "plan it")),
                ],
                StopReason::ToolUse,
            ),
            None => text("done"),
        })
    });
    let context = "<project>rules</project>";
    let mut core = Core::start_sharing(router.clone(), dir.path(), context);

    core.prompt("go").await;
    core.turn().await;

    let parent = &router.parent()[0];
    let children = router.children();
    assert!(
        children.is_empty(),
        "every subagent sends the parent's system"
    );
    let child = |prompt: &str| {
        router
            .requests()
            .into_iter()
            .find(|request| texts(request).last().is_some_and(|last| last == prompt))
            .unwrap()
    };
    let (general, explore, plan) = (child("do it"), child("find it"), child("plan it"));
    // Same tools: the whole prefix the parent wrote, project context included.
    assert_eq!(shared_prefix(&general), shared_prefix(parent));
    assert!(general.frozen_head && parent.frozen_head);
    // A cache routed by key finds it under the same key.
    assert_eq!(general.cache_key, parent.cache_key);
    // Two roles with the same tools share theirs, whatever their prompt.
    assert_eq!(shared_prefix(&explore), shared_prefix(&plan));
    assert_eq!(explore.cache_key, plan.cache_key);
    assert_ne!(explore.cache_key, parent.cache_key, "fewer tools");
    assert_ne!(role_of(&explore), role_of(&plan));
    let first = explore.messages.iter().next().unwrap().message().content;
    let role = role_of(&explore).unwrap();
    assert!(role.contains("READ-ONLY"), "{role}");
    // Explore and Plan leave the project's instructions out, as in Claude Code.
    assert_eq!(
        first,
        [ContentBlock::text(role), ContentBlock::text("find it"),]
    );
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
async fn with_a_depth_of_two_a_subagent_may_launch_one_more_layer_and_no_further() {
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
    let mut core = Core::start_within(router.clone(), dir.path(), SubagentLimits::new(20, 2));

    core.prompt("go").await;
    let events = core.turn().await;

    assert_eq!(results(&events), [("level 1 report".to_string(), false)]);
    let requests = router.children();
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
                call: "toolu_deep".into(),
                ..Caller::default()
            },
            core.task.call(task_input("Explore", "again")),
        )
        .await;
    assert_eq!(
        beyond.unwrap_err(),
        "Subagent nesting limit reached (depth 2 of 2). Complete this task directly using your \
         tools instead of spawning another agent. If the user explicitly requested deeper \
         nesting, ask them to raise CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH."
    );
}

#[tokio::test]
async fn a_subagent_runs_in_the_background_by_default_and_its_result_reaches_the_parent() {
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
            // In the background by default, as in Claude Code 2.1.330.
            let mut input = task_input("Explore", "dig");
            input.as_object_mut().unwrap().remove("run_in_background");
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
    let last = router.parent().pop().unwrap();
    assert!(
        texts(&last)
            .iter()
            .any(|t| t.contains("<result>background report</result>"))
    );
}

#[tokio::test]
async fn a_background_subagent_whose_tool_fails_asks_the_model_again_and_reports() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.txt");
    let router = Router::new(move |request| {
        let seen = texts(request);
        if &*request.system != "parent system" {
            // Its first call fails: the error goes back to the model, which answers again.
            return Some(match request.messages.len() {
                1 => tool_call("r", "Read", json!({ "file_path": missing })),
                _ => text("recovered"),
            });
        }
        Some(if seen.iter().any(|t| t.contains("<task-notification>")) {
            text("done")
        } else if seen.iter().any(|t| t.contains("agentId: child-0")) {
            text("waiting")
        } else {
            let mut input = task_input("Explore", "read it");
            input["run_in_background"] = json!(true);
            tool_call("t", "Task", input)
        })
    });
    let mut core = Core::start(router.clone(), dir.path());

    core.prompt("go").await;
    let events = core.turn().await;

    let result = events.iter().find_map(|event| match event {
        Event::BackgroundResult {
            content, is_error, ..
        } => Some((content.clone(), *is_error)),
        _ => None,
    });
    assert_eq!(result, Some(("recovered".into(), false)));
    let children = router.children();
    assert_eq!(children.len(), 2, "one call after the failed tool");
    assert!(children[1].messages.iter().any(|message| {
        message
            .message()
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolResult { is_error: true, .. }))
    }));
}

#[tokio::test]
async fn beyond_the_concurrent_limit_a_launch_is_refused() {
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
    let mut core = Core::start_within(router.clone(), dir.path(), SubagentLimits::new(4, 3));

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

/// Eight subagents launched together on a prefix that is not in the cache: the first call writes
/// it, the others wait for it to end and read it, instead of eight writes.
#[tokio::test(start_paused = true)]
async fn a_fan_out_on_a_cold_prefix_writes_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let router = Router::cached(|request| {
        if &*request.system != "parent system" {
            return Some(text("found it"));
        }
        if request.messages.len() > 1 {
            return Some(text("All done."));
        }
        let calls = (1..=8)
            .map(|n| {
                tool_use(
                    &format!("t{n}"),
                    "Task",
                    task_input("Explore", &format!("job {n}")),
                )
            })
            .collect();
        Some(reply(calls, StopReason::ToolUse))
    });
    let mut core = Core::start_on_claude(router.clone(), dir.path(), "<project>rules</project>", 8);

    let started = tokio::time::Instant::now();
    core.prompt("go").await;
    let events = core.turn().await;
    assert!(
        matches!(events.last(), Some(Event::TurnEnd { .. })),
        "{events:?}"
    );
    // The siblings go once the first answer begins, not once it ends.
    assert!(
        started.elapsed() < 2 * REPLY,
        "{:?} for the fan-out",
        started.elapsed()
    );
    let reports = results(&events);
    assert_eq!(reports.len(), 8);
    assert!(
        reports
            .iter()
            .all(|(text, is_error)| !is_error && text.contains("found it"))
    );

    assert_eq!(router.writes().len(), 1, "{:?}", router.writes());
    assert_eq!(
        router.children().len(),
        8,
        "the first call writes the prefix, no request is added"
    );
}

#[tokio::test]
async fn allowed_tools_cut_the_registry_of_a_subagent_as_well() {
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
    let mut core = Core::start_allowing(router.clone(), dir.path(), &["Read", "Grep", "Task"]);

    core.prompt("go").await;
    core.turn().await;

    let parent = &router.parent()[0];
    let child = &router.children()[0];
    assert_eq!(tool_names(parent), ["Read", "Grep", "Task"]);
    assert_eq!(tool_names(child), ["Read", "Grep", "Task"]);
}

#[tokio::test]
async fn the_skills_of_an_agent_follow_its_task_under_their_frame() {
    let dir = tempfile::tempdir().unwrap();
    let skill = dir.path().join(".claude/skills/style");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: d\n---\nUse tabs.\n",
    )
    .unwrap();
    let skills = Skills::load(&ExtensionRoots::new(dir.path(), &[]));
    let router = Router::new(|request| {
        let parent = &*request.system == "parent system";
        Some(match (parent, request.messages.len()) {
            (true, 1) => tool_call("toolu_1", "Task", task_input("Explore", "look")),
            (true, _) => text("done"),
            (false, _) => text("report"),
        })
    });
    let mut core = Core::start(router.clone(), dir.path());
    *core.host.preloads.lock().unwrap() = Some((skills, vec!["style".into()]));

    core.prompt("go").await;
    core.turn().await;

    let child = &router.children()[0];
    let messages = child
        .messages
        .iter()
        .map(|message| message.message().content.clone())
        .collect::<Vec<_>>();
    // The request joins the messages of one role that follow each other.
    let [message] = messages.as_slice() else {
        panic!("{messages:?}");
    };
    let texts = message
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text, .. } => text.as_str(),
            other => panic!("{other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(texts.len(), 3, "{texts:?}");
    assert_eq!(texts[0], "look");
    assert!(texts[1].starts_with("<command-message>style</command-message>"));
    assert!(texts[2].ends_with("Use tabs.\n"), "{}", texts[2]);
}

/// The main conversation launches what its last prompt names; each subagent does what its prompt
/// says: `finish`, `fail` with an API error, `loop` on a tool call, or `hang` without an answer.
fn ending_router() -> Arc<Router> {
    Router::new(|request| {
        let seen = texts(request);
        if &*request.system == "parent system" {
            let task = |id: &str, prompt: &str| tool_use(id, "Task", task_input("Explore", prompt));
            return Some(match seen.last().map_or("", String::as_str) {
                "three" => reply(
                    vec![task("a", "finish"), task("b", "fail"), task("c", "loop")],
                    StopReason::ToolUse,
                ),
                "background" => {
                    let mut input = task_input("Explore", "hang");
                    input["run_in_background"] = json!(true);
                    tool_call("d", "Task", input)
                }
                "foreground" => tool_call("e", "Task", task_input("Explore", "hang")),
                _ => text("ok"),
            });
        }
        match seen.first().map_or("", String::as_str) {
            "finish" => Some(text("done")),
            "fail" => Some(failure(ErrorKind::Overloaded, "overloaded_error")),
            "loop" => Some(tool_call("g", "Glob", json!({ "pattern": "*.none" }))),
            _ => None,
        }
    })
}

fn journaled(dir: &std::path::Path, background: Arc<Background>) -> (Core, Arc<Ends>) {
    let ends = Arc::new(Ends::default());
    let core = Core::build(
        ending_router(),
        dir,
        Project::Subagents(None),
        false,
        PARENT_MODEL,
        background,
        Options {
            allowed_tools: None,
            journaled: Some(Journaled {
                journal: ends.clone(),
                max_turns: Some(1),
            }),
        },
    );
    (core, ends)
}

#[tokio::test]
async fn how_each_subagent_ended_is_journaled_beside_its_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let (mut core, ends) = journaled(dir.path(), Background::new());

    core.prompt("three").await;
    core.turn().await;

    let mut seen = Vec::new();
    for child in ["child-0", "child-1", "child-2"] {
        seen.push(ends.awaited(child).await);
    }
    for end in [
        SubagentEnd::Completed,
        SubagentEnd::Error {
            message: "overloaded_error".into(),
        },
        SubagentEnd::MaxTurns,
    ] {
        assert!(seen.contains(&end), "{end:?} in {seen:?}");
    }
}

#[tokio::test]
async fn a_subagent_stopped_by_a_person_or_with_its_parent_journals_who_stopped_it() {
    let dir = tempfile::tempdir().unwrap();
    let background = Background::new();
    let (mut core, ends) = journaled(dir.path(), background.clone());

    core.prompt("background").await;
    loop {
        if let Event::ToolResult { content, .. } = core.next().await {
            assert!(content.text().contains("agentId: child-0"));
            break;
        }
    }
    assert_eq!(background.stop_all(), 1);
    core.turn().await;
    assert_eq!(
        ends.awaited("child-0").await,
        SubagentEnd::Stopped {
            by: StoppedBy::Person
        }
    );

    // A subagent the parent waits for goes with the turn a person interrupts.
    core.prompt("foreground").await;
    while core.host.opened.load(Ordering::SeqCst) < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    core.commands.send(Command::Interrupt).await.unwrap();
    core.turn().await;
    assert_eq!(
        ends.awaited("child-1").await,
        SubagentEnd::Stopped {
            by: StoppedBy::Parent
        }
    );
    assert_eq!(*core.host.closed.lock().unwrap(), ["child-0", "child-1"]);
}

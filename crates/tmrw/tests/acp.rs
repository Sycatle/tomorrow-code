//! `tmrw acp` end to end, as a client sees it: a fake client speaks ACP over a pipe to the agent,
//! which opens a session of the core on a scripted model, and reads its answer from the updates.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw::cli::Cli;
use tmrw::headless::Env;
use tmrw::options::RunOptions;
use tmrw_provider::{
    ContentBlock, Message, Provider, ProviderError, Request, Role, StopReason, StreamEvent, Usage,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Answers every turn with « bonjour ».
struct Hello;

impl Provider for Hello {
    fn stream(&self, _request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        futures::stream::iter(vec![
            Ok(StreamEvent::TextDelta {
                text: "bonjour".into(),
            }),
            Ok(StreamEvent::MessageDone {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::text("bonjour")],
                },
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    ..Usage::default()
                },
                stop_reason: StopReason::EndTurn,
            }),
        ])
        .boxed()
    }
}

/// The client side of the pipe: it sends requests and reads the lines of the agent.
struct Client {
    to_agent: tokio::io::DuplexStream,
    from_agent: tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    /// The notifications read while waiting for a response.
    updates: Vec<Value>,
}

impl Client {
    async fn send(&mut self, id: u64, method: &str, params: Value) {
        let line = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.to_agent
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    /// The result of the response `id`; the notifications before it are kept.
    async fn response(&mut self, id: u64) -> Value {
        loop {
            let line = tokio::time::timeout(Duration::from_secs(30), self.from_agent.next_line())
                .await
                .expect("the agent answers in time")
                .unwrap()
                .expect("the agent keeps the pipe open");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id && message.get("method").is_none() {
                assert!(message["error"].is_null(), "{message}");
                return message["result"].clone();
            }
            self.updates.push(message);
        }
    }
}

#[tokio::test]
async fn a_client_opens_a_session_and_reads_the_answer_of_a_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let cli = Cli::try_parse_from(["tmrw", "acp"]).unwrap();
    let options = RunOptions::from_cli(cli).unwrap();
    let env = Env {
        cwd: work.clone(),
        journal: dir.path().join("data/journal.db"),
        stdin: None,
        vars: HashMap::from([(
            "HOME".to_owned(),
            dir.path().join("home").display().to_string(),
        )]),
        account: None,
        local: false,
        trust: Default::default(),
        host: None,
        sdk_mcp: None,
    };
    let launch = Arc::new(tmrw::acp::agent::Local::new(options, env, Arc::new(Hello)));
    let (to_agent, agent_reads) = tokio::io::duplex(1 << 16);
    let (agent_writes, from_agent) = tokio::io::duplex(1 << 16);
    let served = tokio::spawn(tmrw::acp::agent::serve_on(
        launch,
        BufReader::new(agent_reads),
        agent_writes,
    ));
    let mut client = Client {
        to_agent,
        from_agent: BufReader::new(from_agent).lines(),
        updates: Vec::new(),
    };

    client
        .send(
            1,
            "initialize",
            json!({ "protocolVersion": 1, "clientCapabilities": {} }),
        )
        .await;
    let init = client.response(1).await;
    assert_eq!(init["protocolVersion"], 1);

    client
        .send(2, "session/new", json!({ "cwd": work, "mcpServers": [] }))
        .await;
    let session = client.response(2).await["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned();

    client
        .send(
            3,
            "session/prompt",
            json!({ "sessionId": session, "prompt": [{ "type": "text", "text": "Salut" }] }),
        )
        .await;
    let done = client.response(3).await;
    assert_eq!(done["stopReason"], "end_turn");
    let said: String = client
        .updates
        .iter()
        .filter(|update| update["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|update| update["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert_eq!(said, "bonjour");

    drop(client);
    tokio::time::timeout(Duration::from_secs(30), served)
        .await
        .expect("the agent stops when the client closes the pipe")
        .unwrap()
        .unwrap();
}

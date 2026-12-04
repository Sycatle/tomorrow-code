//! The servers the SDK client hosts in its own process (`sdkMcpServers` of `initialize`, or
//! `{"type": "sdk"}`): each JSON-RPC message goes to the client in a `mcp_message` control
//! request and the server's reply comes back in the answer; what the server sends on its own
//! comes in the client's `mcp_message` requests.

use std::fmt::Debug;
use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::connect::{Client, Failure};
use crate::handler::Handler;
use crate::transport::{Expansion, Remote, ServerTransport};

/// The SDK client, which carries the messages of the servers it hosts.
pub trait SdkHost: Send + Sync + Debug {
    /// Hands `message` to the server `server` as soon as it is called; the future is the
    /// server's JSON-RPC reply (for a notification, an empty one).
    fn deliver(&self, server: &str, message: Value) -> BoxFuture<'static, Result<Value, String>>;

    /// Where the messages the server `server` sends on its own go from now on.
    fn attach(&self, server: &str, messages: mpsc::Sender<Value>);
}

/// The servers the SDK client named in `initialize`, and the client that hosts them.
#[derive(Debug, Clone)]
pub struct SdkServers {
    pub host: Arc<dyn SdkHost>,
    pub names: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct SdkServer {
    name: String,
    host: Option<Arc<dyn SdkHost>>,
}

impl SdkServer {
    pub(crate) fn new(name: String, host: Option<Arc<dyn SdkHost>>) -> Self {
        Self { name, host }
    }
}

impl ServerTransport for SdkServer {
    fn kind(&self) -> &'static str {
        "sdk"
    }

    fn to_json(&self) -> Value {
        json!({ "type": "sdk", "name": self.name })
    }

    fn expand(self: Box<Self>, _vars: &mut Expansion<'_>) -> Box<dyn ServerTransport> {
        self
    }

    fn summary(&self) -> String {
        "SDK client (sdk)".into()
    }

    fn announce(&self, name: &str) -> String {
        format!("sdk MCP server {name}")
    }

    fn details(&self) -> String {
        "  Type: sdk\n".into()
    }

    fn reconnectable(&self) -> bool {
        false
    }

    fn remote(&self) -> Option<&Remote> {
        None
    }

    fn open<'a>(
        &'a self,
        name: &'a str,
        handler: Handler,
    ) -> BoxFuture<'a, Result<Client, Failure>> {
        Box::pin(async move {
            let host = self
                .host
                .clone()
                .ok_or_else(|| Failure::from("no SDK client hosts this server".to_owned()))?;
            handler
                .serve(SdkTransport::new(name, host))
                .await
                .map_err(|error| Failure::Failed(error.to_string()))
        })
    }
}

struct SdkTransport {
    name: String,
    host: Arc<dyn SdkHost>,
    /// The replies and the server's own messages, in the order they come.
    sender: mpsc::Sender<Value>,
    incoming: mpsc::Receiver<Value>,
}

impl SdkTransport {
    fn new(name: &str, host: Arc<dyn SdkHost>) -> Self {
        let (sender, incoming) = mpsc::channel(64);
        host.attach(name, sender.clone());
        Self {
            name: name.to_owned(),
            host,
            sender,
            incoming,
        }
    }
}

impl Transport<RoleClient> for SdkTransport {
    type Error = std::io::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        // Sent now, so that the messages reach the client in their order.
        let prepared = serde_json::to_value(&item).map(|message| {
            let request = message.get("method").is_some() && message.get("id").is_some();
            let id = request.then(|| message["id"].clone());
            (id, self.host.deliver(&self.name, message))
        });
        let sender = self.sender.clone();
        async move {
            let (id, reply) = prepared.map_err(std::io::Error::other)?;
            // Only a request waits for its reply; one that fails gets an error, not silence.
            if let Some(id) = id {
                tokio::spawn(async move {
                    let failed = |error: String| {
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32603, "message": error },
                        })
                    };
                    let reply = match reply.await {
                        Ok(reply) if reply.is_object() => reply,
                        Ok(_) => failed("the SDK client sent no reply".into()),
                        Err(error) => failed(error),
                    };
                    let _ = sender.send(reply).await;
                });
            }
            Ok(())
        }
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        loop {
            let message = self.incoming.recv().await?;
            if let Ok(message) = serde_json::from_value(message) {
                return Some(message);
            }
        }
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.incoming.close();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A client that hosts one server answering `initialize` and `tools/list`.
    #[derive(Debug, Default)]
    struct Echo {
        sent: Mutex<Vec<Value>>,
    }

    impl SdkHost for Echo {
        fn deliver(&self, _: &str, message: Value) -> BoxFuture<'static, Result<Value, String>> {
            self.sent.lock().unwrap().push(message.clone());
            let id = message["id"].clone();
            let result = match message["method"].as_str() {
                Some("initialize") => json!({
                    "protocolVersion": message["params"]["protocolVersion"],
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "echo", "version": "1" },
                }),
                Some("tools/list") => json!({ "tools": [{
                    "name": "shout",
                    "inputSchema": { "type": "object" },
                }] }),
                _ => json!({}),
            };
            Box::pin(async move { Ok(json!({ "jsonrpc": "2.0", "id": id, "result": result })) })
        }

        fn attach(&self, _: &str, _: mpsc::Sender<Value>) {}
    }

    #[tokio::test]
    async fn a_server_of_the_sdk_client_connects_and_lists_its_tools() {
        let host = Arc::new(Echo::default());
        let server = SdkServer::new("echo".into(), Some(host.clone()));
        let roots = crate::handler::Roots::new(Vec::new());
        let client = server
            .open("echo", Handler::probe(roots))
            .await
            .expect("connected");
        let tools = client.peer().list_all_tools().await.expect("tools");
        assert_eq!(tools[0].name, "shout");
        let methods: Vec<String> = host
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|m| m["method"].as_str().map(String::from))
            .collect();
        assert_eq!(
            methods,
            ["initialize", "notifications/initialized", "tools/list"]
        );
    }

    #[tokio::test]
    async fn without_a_client_the_server_fails() {
        let server = SdkServer::new("echo".into(), None);
        let roots = crate::handler::Roots::new(Vec::new());
        let failure = server.open("echo", Handler::probe(roots)).await.err();
        assert!(failure.is_some_and(|f| f.to_string().contains("no SDK client")));
    }
}

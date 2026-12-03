//! The WebSocket transport of MCP (subprotocol `mcp`), which the extensions of IDEs serve: one
//! text frame per JSON-RPC message, in both directions.

use std::future::Future;

use futures::{SinkExt, StreamExt};
use reqwest::header::HeaderMap;
use rmcp::RoleClient;
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::connect::Failure;

pub struct WsTransport {
    outgoing: mpsc::UnboundedSender<String>,
    incoming: mpsc::Receiver<RxJsonRpcMessage<RoleClient>>,
    tasks: [JoinHandle<()>; 2],
}

impl WsTransport {
    /// Opens the socket at `url` with `headers`, which carry the token of an IDE.
    pub async fn connect(url: &str, headers: HeaderMap) -> Result<Self, Failure> {
        let mut request = url
            .into_client_request()
            .map_err(|error| format!("invalid URL {url}: {error}"))?;
        request.headers_mut().extend(headers);
        request
            .headers_mut()
            .insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mcp"));
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|error| format!("cannot reach {url}: {error}"))?;
        let (mut sink, mut source) = socket.split();
        let (outgoing, mut queue) = mpsc::unbounded_channel::<String>();
        let (sender, incoming) = mpsc::channel(64);
        let writer = tokio::spawn(async move {
            while let Some(text) = queue.recv().await {
                if sink.send(Message::text(text)).await.is_err() {
                    return;
                }
            }
            let _ = sink.close().await;
        });
        let reader = tokio::spawn(async move {
            while let Some(Ok(frame)) = source.next().await {
                match frame {
                    Message::Text(text) => {
                        let Ok(message) = serde_json::from_str(text.as_str()) else {
                            continue;
                        };
                        if sender.send(message).await.is_err() {
                            return;
                        }
                    }
                    Message::Close(_) => return,
                    _ => {}
                }
            }
        });
        Ok(Self {
            outgoing,
            incoming,
            tasks: [writer, reader],
        })
    }
}

impl Drop for WsTransport {
    fn drop(&mut self) {
        self.tasks.iter().for_each(JoinHandle::abort);
    }
}

impl Transport<RoleClient> for WsTransport {
    type Error = std::io::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let sent = serde_json::to_string(&item)
            .map_err(std::io::Error::other)
            .and_then(|text| self.outgoing.send(text).map_err(std::io::Error::other));
        std::future::ready(sent)
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        self.incoming.recv()
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.tasks.iter().for_each(JoinHandle::abort);
        Ok(())
    }
}

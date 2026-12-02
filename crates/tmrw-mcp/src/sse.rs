//! The legacy HTTP+SSE transport of MCP (protocol 2024-11-05), which rmcp does not carry: the
//! client opens a `GET` event stream, the first event (`endpoint`) names the URL the client
//! `POST`s its messages to, and the server answers on the stream with `message` events.

use std::future::Future;

use futures::StreamExt;
use reqwest::Url;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use rmcp::RoleClient;
use rmcp::service::{RxJsonRpcMessage, TxJsonRpcMessage};
use rmcp::transport::Transport;
use rmcp::transport::auth::{AuthClient, AuthError};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::connect::Failure;

pub struct SseTransport {
    http: reqwest::Client,
    headers: HeaderMap,
    /// The sign-in of the server, whose access token each request carries, refreshed when it has
    /// expired.
    auth: Option<AuthClient<()>>,
    endpoint: Url,
    incoming: mpsc::Receiver<RxJsonRpcMessage<RoleClient>>,
    reader: JoinHandle<()>,
}

impl SseTransport {
    /// Opens the stream and waits for the `endpoint` event.
    pub async fn connect(
        http: reqwest::Client,
        url: &str,
        headers: HeaderMap,
        auth: Option<AuthClient<()>>,
    ) -> Result<Self, Failure> {
        let base = Url::parse(url).map_err(|error| format!("invalid URL {url}: {error}"))?;
        let mut opening = headers.clone();
        if let Some(auth) = &auth {
            opening.insert(AUTHORIZATION, bearer(auth.get_access_token().await)?);
        }
        let response = http
            .get(base.clone())
            .headers(opening)
            .header(ACCEPT, "text/event-stream")
            .send()
            .await
            .map_err(|error| format!("cannot reach {url}: {error}"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(Failure::NeedsAuth);
        }
        if !response.status().is_success() {
            return Err(format!("{url} answered HTTP {}", response.status()).into());
        }
        let mut events = events(response.bytes_stream());
        let endpoint = loop {
            match events.next().await {
                Some(event) if event.name == "endpoint" => {
                    break base
                        .join(event.data.trim())
                        .map_err(|error| format!("invalid endpoint {:?}: {error}", event.data))?;
                }
                Some(_) => {}
                None => {
                    return Err("the SSE stream closed before the endpoint event"
                        .to_string()
                        .into());
                }
            }
        };
        let (sender, incoming) = mpsc::channel(64);
        let reader = tokio::spawn(async move {
            while let Some(event) = events.next().await {
                if event.name != "message" {
                    continue;
                }
                let Ok(message) = serde_json::from_str(&event.data) else {
                    continue;
                };
                if sender.send(message).await.is_err() {
                    return;
                }
            }
        });
        Ok(Self {
            http,
            headers,
            auth,
            endpoint,
            incoming,
            reader,
        })
    }
}

impl Drop for SseTransport {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl Transport<RoleClient> for SseTransport {
    type Error = std::io::Error;

    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let request = self
            .http
            .post(self.endpoint.clone())
            .headers(self.headers.clone())
            .json(&item);
        let auth = self.auth.clone();
        async move {
            let request = match auth {
                Some(auth) => {
                    let value = bearer(auth.get_access_token().await)
                        .map_err(|_| std::io::Error::other("the sign-in is no longer valid"))?;
                    request.header(AUTHORIZATION, value)
                }
                None => request,
            };
            let response = request.send().await.map_err(std::io::Error::other)?;
            match response.status() {
                status if status.is_success() => Ok(()),
                status => Err(std::io::Error::other(format!(
                    "the server answered HTTP {status}"
                ))),
            }
        }
    }

    fn receive(&mut self) -> impl Future<Output = Option<RxJsonRpcMessage<RoleClient>>> + Send {
        self.incoming.recv()
    }

    async fn close(&mut self) -> Result<(), Self::Error> {
        self.reader.abort();
        Ok(())
    }
}

/// The `Authorization` header of an access token, marked sensitive so that no `Debug` shows it.
fn bearer(token: Result<String, AuthError>) -> Result<HeaderValue, Failure> {
    let token = token.map_err(|_| Failure::NeedsAuth)?;
    let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| "the access token is not a valid header value".to_string())?;
    value.set_sensitive(true);
    Ok(value)
}

struct Event {
    name: String,
    data: String,
}

/// Splits an event stream into events; a blank line ends one. Comments and other fields are skipped.
/// The buffer holds bytes, as a chunk may end in the middle of a character.
fn events<B: AsRef<[u8]> + Send + 'static>(
    bytes: impl futures::Stream<Item = reqwest::Result<B>> + Send + 'static,
) -> futures::stream::BoxStream<'static, Event> {
    let mut buffer = Vec::<u8>::new();
    bytes
        .take_while(|chunk| std::future::ready(chunk.is_ok()))
        .flat_map(move |chunk| {
            buffer.extend_from_slice(chunk.as_ref().map_or(&[][..], |chunk| chunk.as_ref()));
            let mut found = Vec::new();
            while let Some((end, length)) = blank_line(&buffer) {
                found.push(parse_event(&String::from_utf8_lossy(&buffer[..end])));
                buffer.drain(..end + length);
            }
            futures::stream::iter(found.into_iter().flatten())
        })
        .boxed()
}

/// The first blank line: where it starts and how long its terminator is.
fn blank_line(buffer: &[u8]) -> Option<(usize, usize)> {
    [&b"\n\n"[..], &b"\r\n\r\n"[..]]
        .iter()
        .filter_map(|pattern| {
            let at = buffer
                .windows(pattern.len())
                .position(|window| window == *pattern)?;
            Some((at, pattern.len()))
        })
        .min()
}

fn parse_event(block: &str) -> Option<Event> {
    let mut name = String::from("message");
    let mut data = Vec::new();
    for line in block.lines() {
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => name = value.to_string(),
            "data" => data.push(value),
            _ => {}
        }
    }
    (!data.is_empty()).then(|| Event {
        name,
        data: data.join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn events_are_cut_at_blank_lines_across_chunks() {
        let chunks = [
            "event: endpoint\ndata: /m",
            "essages?id=1\n\n: ping\n\nevent: mess",
            "age\r\ndata: {\"a\":\r\ndata: 1}\r\n\r\n",
        ];
        let stream = futures::stream::iter(chunks.into_iter().map(|chunk| Ok(chunk.as_bytes())));
        let found = events(stream).collect::<Vec<_>>().await;
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].name.as_str(), found[0].data.as_str()),
            ("endpoint", "/messages?id=1")
        );
        assert_eq!(
            (found[1].name.as_str(), found[1].data.as_str()),
            ("message", "{\"a\":\n1}")
        );
    }
}

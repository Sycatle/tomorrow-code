use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::stream::{self, BoxStream};
use serde_json::json;
use tmrw_provider::{
    ContentBlock, ErrorKind, Message, Provider, ProviderError, Request, Role, StopReason,
    StreamEvent, Usage,
};
use tmrw_tools::{Tool, WebFetch};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers every request with `answer`, and keeps the requests it received.
struct FakeProvider {
    answer: Result<String, ProviderError>,
    requests: Mutex<Vec<Request>>,
}

impl FakeProvider {
    fn new(answer: &str) -> Arc<Self> {
        Arc::new(Self {
            answer: Ok(answer.into()),
            requests: Mutex::default(),
        })
    }

    fn page_text(&self) -> String {
        let requests = self.requests.lock().unwrap();
        let message = requests.last().unwrap().messages[0].message();
        let ContentBlock::Text { text, .. } = &message.content[0] else {
            panic!("the request is a text message")
        };
        text.clone()
    }
}

impl Provider for FakeProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.requests.lock().unwrap().push(request);
        let event = self.answer.clone().map(|text| StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text(text)],
            },
            usage: Usage::default(),
            stop_reason: StopReason::EndTurn,
        });
        Box::pin(stream::iter([event]))
    }
}

/// A local HTTP server: `route` maps a request path to `(status, headers, body)`.
async fn serve(
    route: impl Fn(&str) -> (u16, Vec<(&'static str, String)>, Vec<u8>) + Send + Sync + 'static,
) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let route = Arc::new(route);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let route = route.clone();
            let counter = counter.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    head.extend_from_slice(&buf[..n]);
                }
                counter.fetch_add(1, Ordering::SeqCst);
                let head = String::from_utf8_lossy(&head);
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, headers, body) = route(&path);
                let mut response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (name, value) in headers {
                    response.push_str(&format!("{name}: {value}\r\n"));
                }
                response.push_str("\r\n");
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });
    (base, hits)
}

fn html(body: &str) -> (u16, Vec<(&'static str, String)>, Vec<u8>) {
    (
        200,
        vec![("Content-Type", "text/html; charset=utf-8".into())],
        body.as_bytes().to_vec(),
    )
}

async fn call(tool: &WebFetch, url: &str, prompt: &str) -> Result<String, String> {
    tool.call(json!({ "url": url, "prompt": prompt })).await
}

#[test]
fn spec_matches_claude_code() {
    let spec = WebFetch::new(FakeProvider::new(""), "small").spec();
    assert_eq!(spec.name, "WebFetch");
    assert_eq!(spec.input_schema["required"], json!(["url", "prompt"]));
    assert_eq!(
        spec.input_schema["properties"].as_object().unwrap().len(),
        2
    );
}

#[tokio::test]
async fn converts_html_to_markdown_and_asks_the_small_model() {
    let (base, _) = serve(|_| {
        html(
            "<html><head><title>T</title><style>p{color:red}</style></head><body>\
              <h1>Install</h1><script>alert(1)</script>\
              <p>Run <a href=\"/x\">the script</a>:</p><ul><li>one</li><li>two</li></ul>\
              <pre><code>cargo install tmrw</code></pre></body></html>",
        )
    })
    .await;
    let provider = FakeProvider::new("Use cargo install.");
    let tool = WebFetch::new(provider.clone(), "claude-haiku-test");

    let out = call(&tool, &format!("{base}/docs"), "How do I install it?")
        .await
        .unwrap();
    assert_eq!(out, "Use cargo install.");

    let request = provider.requests.lock().unwrap()[0].clone();
    assert_eq!(request.model, "claude-haiku-test");
    assert!(request.tools.is_empty());
    let text = provider.page_text();
    assert!(text.contains("# Install"), "{text}");
    assert!(text.contains("[the script](/x)"), "{text}");
    assert!(text.contains("*   one") || text.contains("- one"), "{text}");
    assert!(text.contains("cargo install tmrw"), "{text}");
    assert!(
        !text.contains("alert(1)") && !text.contains("color:red"),
        "{text}"
    );
    assert!(text.contains("How do I install it?"), "{text}");
}

#[tokio::test]
async fn caches_the_page_but_not_the_answer() {
    let (base, hits) = serve(|_| html("<p>cached page</p>")).await;
    let provider = FakeProvider::new("ok");
    let tool = WebFetch::new(provider.clone(), "small");
    let url = format!("{base}/a");

    call(&tool, &url, "first question").await.unwrap();
    call(&tool, &url, "second question").await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert!(provider.page_text().contains("second question"));

    call(&tool, &format!("{base}/b"), "other page")
        .await
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn follows_same_host_redirects_and_reports_other_hosts() {
    let (base, _) = serve(|path| match path {
        "/old" => (301, vec![("Location", "/new".into())], Vec::new()),
        "/new" => html("<p>moved here</p>"),
        _ => (
            302,
            vec![("Location", "https://other.example/page".into())],
            Vec::new(),
        ),
    })
    .await;
    let provider = FakeProvider::new("ok");
    let tool = WebFetch::new(provider.clone(), "small");

    call(&tool, &format!("{base}/old"), "q").await.unwrap();
    assert!(provider.page_text().contains("moved here"));

    let notice = call(&tool, &format!("{base}/away"), "the prompt")
        .await
        .unwrap();
    assert!(notice.starts_with("REDIRECT DETECTED"), "{notice}");
    assert!(notice.contains("https://other.example/page"), "{notice}");
    assert!(notice.contains("the prompt"), "{notice}");
    assert_eq!(provider.requests.lock().unwrap().len(), 1, "no model call");
}

#[tokio::test]
async fn plain_text_is_passed_through_and_long_pages_are_truncated() {
    let long = "x".repeat(150_000);
    let (base, _) = serve(move |path| match path {
        "/long" => (
            200,
            vec![("Content-Type", "text/plain".into())],
            long.clone().into_bytes(),
        ),
        "/json" => (
            200,
            vec![("Content-Type", "application/json".into())],
            br#"{"a": 1}"#.to_vec(),
        ),
        _ => (
            200,
            vec![("Content-Type", "image/png".into())],
            vec![0x89, 0x50, 0xff],
        ),
    })
    .await;
    let provider = FakeProvider::new("ok");
    let tool = WebFetch::new(provider.clone(), "small");

    call(&tool, &format!("{base}/long"), "q").await.unwrap();
    let text = provider.page_text();
    assert!(text.contains("[Content truncated due to length]"));
    assert!(text.len() < 101_000 + 1000, "{}", text.len());

    call(&tool, &format!("{base}/json"), "q").await.unwrap();
    assert!(provider.page_text().contains(r#"{"a": 1}"#));

    let err = call(&tool, &format!("{base}/img"), "q").await.unwrap_err();
    assert!(
        err.contains("not text") && err.contains("image/png"),
        "{err}"
    );
}

#[tokio::test]
async fn reports_http_errors_bad_urls_and_model_failures() {
    let (base, _) = serve(|_| (404, Vec::new(), b"gone".to_vec())).await;
    let tool = WebFetch::new(FakeProvider::new("ok"), "small");

    let err = call(&tool, &format!("{base}/missing"), "q")
        .await
        .unwrap_err();
    assert!(err.contains("404"), "{err}");
    let err = call(&tool, "not a url", "q").await.unwrap_err();
    assert!(err.starts_with("Invalid URL"), "{err}");
    let err = call(&tool, "file:///etc/passwd", "q").await.unwrap_err();
    assert!(err.contains("Only http and https"), "{err}");

    let (base, _) = serve(|_| html("<p>page</p>")).await;
    let failing = Arc::new(FakeProvider {
        answer: Err(ProviderError {
            kind: ErrorKind::Overloaded,
            message: "busy".into(),
        }),
        requests: Mutex::default(),
    });
    let err = call(&WebFetch::new(failing, "small"), &format!("{base}/p"), "q")
        .await
        .unwrap_err();
    assert!(err.contains("busy"), "{err}");
}

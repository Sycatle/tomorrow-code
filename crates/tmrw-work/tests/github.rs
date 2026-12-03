//! The GitHub adapter against a fake server: it answers the routes it was given, one JSON body
//! per `METHOD /path` (query ignored), `[]` for a list it does not know.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tmrw_work::{Error, GithubSource, TicketRef, TicketSource, TicketState};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type Routes = Arc<Mutex<HashMap<String, Value>>>;

/// Serves `routes` on a free local port and returns its address.
async fn serve(routes: Routes) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = routes.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 16 * 1024];
                let n = stream.read(&mut buffer).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buffer[..n]).into_owned();
                let mut line = head.lines().next().unwrap_or_default().split(' ');
                let method = line.next().unwrap_or_default();
                let path = line.next().unwrap_or_default();
                let path = path.split('?').next().unwrap_or_default();
                let body = routes
                    .lock()
                    .unwrap()
                    .get(&format!("{method} {path}"))
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let body = body.to_string();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    address
}

fn issue(updated_at: &str) -> Value {
    json!({
        "number": 7, "title": "Seven", "state": "open", "updated_at": updated_at,
        "labels": [], "html_url": "https://example.test/7",
    })
}

#[tokio::test]
async fn a_snapshot_reads_the_issues_and_a_moved_issue_refuses_the_write() {
    let routes: Routes = Arc::default();
    {
        let mut routes = routes.lock().unwrap();
        routes.insert("GET /repos/o/r".into(), json!({ "private": true }));
        routes.insert("GET /repos/o/r/issues".into(), json!([issue("t1")]));
        routes.insert("GET /repos/o/r/issues/7".into(), issue("t1"));
    }
    let mut source = GithubSource::at(serve(routes.clone()).await, "o/r");
    let snapshot = source.snapshot().await.unwrap();
    assert_eq!(snapshot.tickets().len(), 1);
    assert_eq!(snapshot.tickets()[0].reference().as_str(), "#7");

    // Someone edits the issue after the snapshot: the write is refused.
    routes
        .lock()
        .unwrap()
        .insert("GET /repos/o/r/issues/7".into(), issue("t2"));
    source.approve_next();
    let refused = source
        .set_state(&TicketRef::issue(7), TicketState::Working)
        .await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
}

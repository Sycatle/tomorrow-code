use serde_json::json;
use tmrw_core::{Journal as _, JournaledMessage, SessionId};
use tmrw_provider::{AccountSwitch, ContentBlock, Message, Recorded, Role, SharedMessage};
use tmrw_store::{Journal, Writer};

fn user(text: &str) -> SharedMessage {
    SharedMessage::new(&Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
    })
}

/// The row the journal holds for `message`.
fn row(message: &SharedMessage) -> JournaledMessage {
    JournaledMessage {
        role: message.role(),
        json: message.content_json().to_owned(),
    }
}

fn assistant_text(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: text.into() }],
    }
}

fn open(dir: &tempfile::TempDir) -> Journal {
    Journal::open(dir.path().join("nested").join("journal.db")).unwrap()
}

#[test]
fn messages_round_trip_in_order_with_every_block_kind() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s1", "/work").unwrap();
    let assistant = Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Thinking {
                thinking: "hm".into(),
                signature: "sig".into(),
            },
            ContentBlock::Text { text: "ok".into() },
            ContentBlock::ToolUse {
                id: "t1".into(),
                name: "Read".into(),
                input: json!({ "file_path": "a" }),
            },
        ],
    };
    let result = Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "t1".into(),
            content: "data".into(),
            is_error: true,
        }],
    };
    let all = [
        SharedMessage::new(&Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "hi".into() }],
        }),
        SharedMessage::new(&assistant),
        SharedMessage::new(&result),
    ];
    for message in &all {
        journal.append("s1", message).unwrap();
    }

    let read = journal.messages("s1").unwrap();
    assert_eq!(
        read,
        all.iter().map(row).collect::<Vec<_>>(),
        "the bytes come back as they were written"
    );
    let parsed = |at: usize| {
        Recorded::parse(read[at].role, read[at].json.clone())
            .unwrap()
            .into_message()
    };
    assert_eq!(parsed(1), assistant);
    assert_eq!(parsed(2), result);
    assert!(journal.messages("other").unwrap().is_empty());
}

/// A row written before #58 may not list its keys in the canonical order: it is returned
/// unchanged, not parsed and written again.
#[test]
fn a_row_that_is_not_canonical_comes_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    let legacy = r#"[ {"type": "text", "text": "old"} ]"#;
    rusqlite_connection(&path)
        .execute(
            "INSERT INTO messages (session_id, role, content, created_at)
             VALUES ('s1', 'assistant', ?1, 0)",
            [legacy],
        )
        .unwrap();

    let read = journal.messages("s1").unwrap();

    assert_eq!(read.len(), 1);
    assert_eq!(read[0].role, Role::Assistant);
    assert_eq!(read[0].json, legacy);
    let parsed = Recorded::parse(read[0].role, read[0].json.clone()).unwrap();
    assert_eq!(parsed.message(), &assistant_text("old"));
}

/// The store returns what it holds: a row that does not parse is the session's to refuse.
#[test]
fn a_row_that_does_not_parse_is_returned_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    rusqlite_connection(&path)
        .execute(
            "INSERT INTO messages (session_id, role, content, created_at)
             VALUES ('s1', 'user', 'not json', 0)",
            [],
        )
        .unwrap();

    let read = journal.messages("s1").unwrap();

    assert_eq!(read.len(), 1);
    assert_eq!(read[0].json, "not json");
}

#[test]
fn reopening_the_file_keeps_the_history() {
    let dir = tempfile::tempdir().unwrap();
    {
        let journal = open(&dir);
        journal.open_session("s1", "/work").unwrap();
        journal.append("s1", &user("hi")).unwrap();
    }
    let journal = open(&dir);
    assert!(journal.has_session("s1").unwrap());
    assert!(!journal.has_session("s2").unwrap());
    assert_eq!(journal.messages("s1").unwrap(), [row(&user("hi"))]);
}

#[test]
fn latest_session_is_the_one_of_the_cwd_with_the_newest_message() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    for (id, cwd) in [("a", "/work"), ("b", "/work"), ("c", "/elsewhere")] {
        journal.open_session(id, cwd).unwrap();
    }
    journal.append("a", &user("1")).unwrap();
    journal.append("b", &user("2")).unwrap();
    journal.append("c", &user("3")).unwrap();
    assert_eq!(
        journal.latest_session("/work").unwrap().as_deref(),
        Some("b")
    );

    journal.append("a", &user("4")).unwrap();
    assert_eq!(
        journal.latest_session("/work").unwrap().as_deref(),
        Some("a")
    );
    assert_eq!(journal.latest_session("/nowhere").unwrap(), None);
}

#[test]
fn the_journal_refuses_updates_and_deletes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    journal.append("s1", &user("hi")).unwrap();

    let raw = rusqlite_connection(&path);
    assert!(
        raw.execute("UPDATE messages SET role = 'user'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM messages", []).is_err());
    assert!(raw.execute("DELETE FROM sessions", []).is_err());
    assert_eq!(journal.messages("s1").unwrap(), [row(&user("hi"))]);
}

fn rusqlite_connection(path: &std::path::Path) -> rusqlite::Connection {
    rusqlite::Connection::open(path).unwrap()
}

#[cfg(unix)]
#[test]
fn the_journal_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("journal.db");
    Journal::open(&path).unwrap();
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
}

#[test]
fn a_subagent_session_hangs_under_its_parent_and_is_never_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("parent", "/work").unwrap();
    journal
        .open_child_session("child", "parent", "/work")
        .unwrap();
    journal.append("parent", &user("1")).unwrap();
    journal.append("child", &user("2")).unwrap();

    assert_eq!(journal.children("parent").unwrap(), ["child"]);
    assert!(journal.children("child").unwrap().is_empty());
    assert_eq!(journal.messages("child").unwrap(), [row(&user("2"))]);
    assert_eq!(
        journal.latest_session("/work").unwrap().as_deref(),
        Some("parent")
    );
}

#[test]
fn a_version_1_journal_gains_the_parent_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    {
        let raw = rusqlite_connection(&path);
        raw.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, created_at INTEGER NOT NULL);
             INSERT INTO sessions VALUES ('old', '/work', 1);
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let journal = Journal::open(&path).unwrap();
    journal.open_child_session("child", "old", "/work").unwrap();
    assert_eq!(journal.children("old").unwrap(), ["child"]);
    assert!(journal.has_session("old").unwrap());
}

#[test]
fn a_session_remembers_its_account_and_the_switches_made_during_it() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal
        .open_session_as("s1", "/work", Some("ultra"))
        .unwrap();
    journal.open_session("s2", "/work").unwrap();
    let switch = AccountSwitch {
        provider: "anthropic".into(),
        from: "ultra".into(),
        to: "max".into(),
        reason: "five_hour window exhausted, resets in 2h14".into(),
    };
    journal.record_account_switch("s1", &switch).unwrap();

    assert_eq!(
        journal.session_account("s1").unwrap().as_deref(),
        Some("ultra")
    );
    assert_eq!(journal.session_account("s2").unwrap(), None);
    assert_eq!(journal.session_account("missing").unwrap(), None);
    assert_eq!(journal.account_switches("s1").unwrap(), [switch]);
    assert!(journal.account_switches("s2").unwrap().is_empty());
    // Reopening the session does not rewrite where it started.
    journal.open_session_as("s1", "/work", Some("max")).unwrap();
    assert_eq!(
        journal.session_account("s1").unwrap().as_deref(),
        Some("ultra")
    );
}

#[test]
fn account_switches_are_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s1", "/work").unwrap();
    journal
        .record_account_switch(
            "s1",
            &AccountSwitch {
                provider: "anthropic".into(),
                from: "a".into(),
                to: "b".into(),
                reason: "r".into(),
            },
        )
        .unwrap();
    drop(journal);

    let raw = rusqlite_connection(&dir.path().join("nested").join("journal.db"));
    assert!(
        raw.execute("UPDATE account_switches SET reason = 'x'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM account_switches", []).is_err());
}

#[test]
fn a_version_2_journal_gains_the_account_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    {
        let raw = rusqlite_connection(&path);
        raw.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, created_at INTEGER NOT NULL, parent_id TEXT);
             INSERT INTO sessions VALUES ('old', '/work', 1, NULL);
             PRAGMA user_version = 2;",
        )
        .unwrap();
    }
    let journal = Journal::open(&path).unwrap();
    journal
        .open_session_as("new", "/work", Some("max"))
        .unwrap();
    assert_eq!(journal.session_account("old").unwrap(), None);
    assert_eq!(
        journal.session_account("new").unwrap().as_deref(),
        Some("max")
    );
}

/// 50 sessions writing at once through one writer: every message lands, in each session's order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_writer_keeps_every_message_of_concurrent_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    let writer = Writer::start(&path).unwrap();
    let sessions = (0..50).map(|n| format!("s{n}")).collect::<Vec<_>>();
    for id in &sessions {
        journal.open_session(id, "/work").unwrap();
    }

    let tasks = sessions
        .iter()
        .map(|id| {
            let (writer, id) = (writer.clone(), SessionId(id.clone()));
            tokio::spawn(async move {
                for n in 0..100 {
                    writer.append(&id, &user(&format!("{n}"))).await;
                }
            })
        })
        .collect::<Vec<_>>();
    for task in tasks {
        task.await.unwrap();
    }

    assert_eq!(writer.take_error(), None);
    for id in &sessions {
        let texts = journal
            .messages(id)
            .unwrap()
            .into_iter()
            .map(|row| {
                let message = Recorded::parse(row.role, row.json).unwrap();
                match &message.message().content[0] {
                    ContentBlock::Text { text } => text.clone(),
                    other => panic!("{other:?}"),
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(texts, (0..100).map(|n| n.to_string()).collect::<Vec<_>>());
    }
}

#[tokio::test]
async fn the_writer_files_a_child_under_its_parent_and_a_switch_under_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("main", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let switch = AccountSwitch {
        provider: "anthropic".into(),
        from: "a".into(),
        to: "b".into(),
        reason: "window exhausted".into(),
    };

    writer
        .open_child(&SessionId("kid".into()), &SessionId("main".into()))
        .await;
    writer.append(&SessionId("kid".into()), &user("hi")).await;
    writer
        .account_switch(&SessionId("main".into()), &switch)
        .await;

    assert_eq!(journal.children("main").unwrap(), ["kid"]);
    assert_eq!(journal.messages("kid").unwrap(), [row(&user("hi"))]);
    assert_eq!(journal.account_switches("main").unwrap(), [switch]);
    assert_eq!(journal.latest_session("/work").unwrap().as_deref(), None);
}

#[tokio::test]
async fn a_writer_that_fails_reports_it_once_and_writes_nothing_more() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    let writer = Writer::start(&path).unwrap();
    rusqlite_connection(&path)
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON messages WHEN NEW.content LIKE '%refused%'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    let id = SessionId("s".into());

    writer.append(&id, &user("refused")).await;
    writer.append(&id, &user("after")).await;

    let error = writer.take_error().expect("the failure is kept");
    assert!(error.contains("refused"), "{error}");
    assert_eq!(writer.take_error(), None, "reported once");
    assert!(journal.messages("s").unwrap().is_empty());
}

#[test]
fn messages_read_back_by_pages_keep_their_order() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s", "/work").unwrap();
    for n in 0..1300 {
        journal.append("s", &user(&n.to_string())).unwrap();
    }

    let messages = journal.messages("s").unwrap();

    assert_eq!(messages.len(), 1300);
    assert_eq!(messages[0], row(&user("0")));
    assert_eq!(messages[1299], row(&user("1299")));
}

use serde_json::json;
use tmrw_core::security::{JudgeDecision, JudgeMode, JudgeOpinion, Verdict};
use tmrw_core::{
    Action, Candidate, CompactTrigger, ContextEdit, CostInputs, Decision, Journal as _,
    JournaledMessage, Reason, SecurityEvent, SessionId, StoppedBy, SubagentEnd,
};
use tmrw_provider::{
    AccountSwitch, CacheTurn, ContentBlock, ImageSource, Message, MissCause, Recorded, Role,
    SharedMessage,
};
use tmrw_store::{Journal, Writer};

fn user(text: &str) -> SharedMessage {
    SharedMessage::new(&Message {
        role: Role::User,
        content: vec![ContentBlock::text(text)],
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
        content: vec![ContentBlock::text(text)],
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
            ContentBlock::text("ok"),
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
            content: vec![ContentBlock::text("hi")],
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

#[test]
fn an_image_is_stored_once_in_its_message_and_comes_back_with_the_same_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s1", "/work").unwrap();
    let picture: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    let asked = SharedMessage::new(&Message {
        role: Role::User,
        content: vec![
            ContentBlock::Image {
                source: ImageSource::base64("image/png", &picture),
            },
            ContentBlock::text("what is it?"),
        ],
    });
    journal.append("s1", &asked).unwrap();
    journal.append("s1", &user("and then?")).unwrap();

    let read = journal.messages("s1").unwrap();

    assert_eq!(read[0], row(&asked));
    let message = Recorded::parse(read[0].role, read[0].json.clone())
        .unwrap()
        .into_message();
    let ContentBlock::Image { source } = &message.content[0] else {
        panic!("the image comes first: {message:?}");
    };
    assert_eq!(source, &ImageSource::base64("image/png", &picture));
    // The next message does not carry it again.
    assert!(read[1].json.len() < 100);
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
fn recent_sessions_list_the_sessions_of_the_cwd_newest_first_with_their_opening() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    for (id, cwd) in [
        ("a", "/work"),
        ("b", "/work"),
        ("c", "/elsewhere"),
        ("e", "/work"),
    ] {
        journal.open_session(id, cwd).unwrap();
    }
    journal.open_child_session("sub", "a", "/work").unwrap();
    journal.append("a", &user("context")).unwrap();
    journal.append("a", &user("first prompt")).unwrap();
    journal.append("b", &user("other")).unwrap();
    journal.append("c", &user("elsewhere")).unwrap();
    journal.append("sub", &user("child")).unwrap();
    journal
        .append("a", &SharedMessage::new(&assistant_text("answer")))
        .unwrap();

    let sessions = journal.recent_sessions("/work", 10).unwrap();

    let ids: Vec<&str> = sessions.iter().map(|session| session.id.as_str()).collect();
    assert_eq!(
        ids,
        ["a", "b"],
        "no empty session, no subagent, no other cwd"
    );
    assert_eq!(sessions[0].opening.len(), 2);
    assert!(sessions[0].opening[1].contains("first prompt"));
    assert!(sessions[0].last_message_ms > 0);
    assert_eq!(journal.recent_sessions("/work", 1).unwrap().len(), 1);
}

#[test]
fn the_opening_of_a_session_keeps_the_text_of_a_prompt_and_not_its_images() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("a", "/work").unwrap();
    let picture: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    journal
        .append(
            "a",
            &SharedMessage::new(&Message {
                role: Role::User,
                content: vec![
                    ContentBlock::Image {
                        source: ImageSource::base64("image/png", &picture),
                    },
                    ContentBlock::text("what is it?"),
                ],
            }),
        )
        .unwrap();

    let sessions = journal.recent_sessions("/work", 10).unwrap();

    assert_eq!(sessions[0].opening.len(), 1);
    let blocks: Vec<ContentBlock> = serde_json::from_str(&sessions[0].opening[0]).unwrap();
    assert_eq!(blocks, [ContentBlock::text("what is it?")]);
    assert!(sessions[0].opening[0].len() < 100);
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
                    ContentBlock::Text { text, .. } => text.clone(),
                    other => panic!("{other:?}"),
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(texts, (0..100).map(|n| n.to_string()).collect::<Vec<_>>());
    }
}

#[test]
fn context_edits_keep_the_count_of_messages_before_them_and_are_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s1", "/work").unwrap();
    journal.open_session("s2", "/work").unwrap();
    let mask = ContextEdit::Mask {
        upto: 4,
        keep: Vec::new(),
    };
    let compact = ContextEdit::Compact {
        summary: "so far".into(),
        kept: 2,
        trigger: CompactTrigger::Manual,
        tokens_before: 90,
        tokens_after: 10,
    };
    journal.append("s1", &user("a")).unwrap();
    journal.append("s2", &user("elsewhere")).unwrap();
    journal.append("s1", &user("b")).unwrap();
    journal.record_edit("s1", &mask).unwrap();
    journal.append("s1", &user("c")).unwrap();
    journal.record_edit("s1", &compact).unwrap();

    let edits = journal.context_edits("s1").unwrap();
    assert_eq!(
        edits
            .iter()
            .map(|edit| edit.after_messages)
            .collect::<Vec<_>>(),
        [2, 3]
    );
    let parsed = |at: usize| serde_json::from_str::<ContextEdit>(&edits[at].json).unwrap();
    assert_eq!((parsed(0), parsed(1)), (mask, compact));
    assert!(journal.context_edits("s2").unwrap().is_empty());
    assert_eq!(
        journal.messages("s1").unwrap().len(),
        3,
        "the messages are untouched"
    );
    drop(journal);

    let raw = rusqlite_connection(&dir.path().join("nested").join("journal.db"));
    assert!(
        raw.execute("UPDATE context_edits SET edit = 'x'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM context_edits", []).is_err());
}

#[test]
fn a_version_3_journal_gains_the_context_edits_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let before = user("written before the edits existed");
    {
        let raw = rusqlite_connection(&path);
        raw.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, created_at INTEGER NOT NULL, parent_id TEXT, account TEXT);
             CREATE TABLE messages (seq INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES sessions(id), role TEXT NOT NULL, content TEXT NOT NULL, created_at INTEGER NOT NULL);
             CREATE TABLE account_switches (seq INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL REFERENCES sessions(id), provider TEXT NOT NULL, from_account TEXT NOT NULL, to_account TEXT NOT NULL, reason TEXT NOT NULL, created_at INTEGER NOT NULL);
             INSERT INTO sessions VALUES ('old', '/work', 1, NULL, NULL);
             PRAGMA user_version = 3;",
        )
        .unwrap();
        raw.execute(
            "INSERT INTO messages (session_id, role, content, created_at) VALUES ('old', 'user', ?1, 1)",
            [before.content_json()],
        )
        .unwrap();
    }

    let journal = Journal::open(&path).unwrap();
    assert!(journal.context_edits("old").unwrap().is_empty());
    assert_eq!(journal.messages("old").unwrap(), [row(&before)]);
    let mask = ContextEdit::Mask {
        upto: 1,
        keep: Vec::new(),
    };
    journal.record_edit("old", &mask).unwrap();
    journal.append("old", &user("after")).unwrap();
    let edits = journal.context_edits("old").unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].after_messages, 1);
    assert_eq!(
        serde_json::from_str::<ContextEdit>(&edits[0].json).unwrap(),
        mask
    );
    drop(journal);

    let version: i64 = rusqlite_connection(&path)
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert!(
        version >= 11,
        "migrated past the version of the context edits: {version}"
    );
    assert_eq!(
        Journal::open(&path).unwrap().output("old", 1).unwrap(),
        None,
        "the outputs table exists after the migration"
    );
    assert!(journal_cache_turns_exist(&path));
    assert!(
        rusqlite_connection(&path)
            .prepare("SELECT 1 FROM context_decisions")
            .is_ok()
    );
    assert!(
        Journal::open(&path)
            .unwrap()
            .security_events("old")
            .unwrap()
            .is_empty(),
        "the security events table exists after the migration"
    );
    assert_eq!(
        Journal::open(&path).unwrap().subagent_end("old").unwrap(),
        None,
        "the subagent ends table exists after the migration"
    );
}

fn journal_cache_turns_exist(path: &std::path::Path) -> bool {
    rusqlite_connection(path)
        .prepare("SELECT 1 FROM cache_turns")
        .is_ok()
}

fn cache_turn(read: u64, miss: Option<MissCause>) -> CacheTurn {
    CacheTurn {
        read,
        written: 100,
        written_1h: 40,
        input: 7,
        miss,
        idle_secs: miss.map(|_| 3_700),
        reprocessed: 0,
    }
}

const OUTPUT: &str = "row é日本\n\r\n\0 tab\t end without a newline";

#[test]
fn an_output_is_kept_byte_for_byte_for_its_own_session_only() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s1", "/work").unwrap();
    journal.open_session("s2", "/work").unwrap();
    let first = journal.record_output("s1", OUTPUT).unwrap();
    let second = journal.record_output("s2", "other").unwrap();
    assert_ne!(first, second);
    assert_eq!(
        journal.output("s1", first).unwrap().as_deref(),
        Some(OUTPUT)
    );
    assert_eq!(
        journal.output("s2", second).unwrap().as_deref(),
        Some("other")
    );
    assert_eq!(
        journal.output("s2", first).unwrap(),
        None,
        "not another session's"
    );
    assert_eq!(journal.output("s1", second + 10).unwrap(), None);
    drop(journal);

    let raw = rusqlite_connection(&dir.path().join("nested").join("journal.db"));
    assert!(
        raw.execute("UPDATE tool_outputs SET content = 'x'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM tool_outputs", []).is_err());
}

#[test]
fn cache_turns_round_trip_in_order_and_are_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s1", "/work").unwrap();
    journal.open_session("s2", "/work").unwrap();
    let turns = [
        cache_turn(0, Some(MissCause::FirstTurn)),
        cache_turn(900, None),
        cache_turn(0, Some(MissCause::AccountSwitched)),
    ];

    for turn in &turns {
        journal.record_cache_turn("s1", turn).unwrap();
    }

    assert_eq!(journal.cache_turns("s1").unwrap(), turns);
    assert!(journal.cache_turns("s2").unwrap().is_empty());
    let raw = rusqlite_connection(&dir.path().join("journal.db"));
    assert!(
        raw.execute("UPDATE cache_turns SET read_tokens = 1", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM cache_turns", []).is_err());
}

#[tokio::test]
async fn the_prompt_versions_of_a_session_are_kept_in_order_and_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    journal.open_session("s2", "/work").unwrap();
    journal
        .record_prompt_version("s1", "core-1/claude-2")
        .unwrap();
    let writer = Writer::start(&path).unwrap();
    writer
        .prompt_version(&SessionId("s1".into()), "core-1/gemini-3")
        .await;

    assert_eq!(
        journal.prompt_versions("s1").unwrap(),
        ["core-1/claude-2", "core-1/gemini-3"]
    );
    assert!(journal.prompt_versions("s2").unwrap().is_empty());
    let raw = rusqlite_connection(&path);
    assert!(
        raw.execute("UPDATE prompt_versions SET version = 'x'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM prompt_versions", []).is_err());
}

#[tokio::test]
async fn the_writer_gives_the_id_of_a_committed_output_and_reads_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let id = SessionId("s1".into());

    writer.append(&id, &user("a")).await;
    let number = writer.store_output(&id, OUTPUT.into()).await.unwrap();
    assert_eq!(
        journal.output("s1", number).unwrap().as_deref(),
        Some(OUTPUT)
    );
    assert_eq!(
        writer.read_output(&id, number).await.unwrap().as_deref(),
        Some(OUTPUT)
    );
    let other = SessionId("s2".into());
    assert_eq!(writer.read_output(&other, number).await.unwrap(), None);
    let next = writer.store_output(&id, "again".into()).await.unwrap();
    assert!(next > number);
}

#[tokio::test]
async fn the_writer_journals_the_cache_turns_of_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let id = SessionId("s1".into());
    let turn = cache_turn(0, Some(MissCause::TtlExpired));

    writer.cache_turn(&id, &turn).await;

    assert_eq!(journal.cache_turns("s1").unwrap(), [turn]);
}

fn opinion(decision: JudgeDecision, mode: JudgeMode) -> JudgeOpinion {
    JudgeOpinion::new(
        "Bash",
        "toolu_1",
        mode,
        "small-model",
        decision,
        380,
        Some(0.0002),
    )
}

#[tokio::test]
async fn the_security_events_of_a_session_are_kept_in_order_under_their_kind_and_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    journal.open_session("s2", "/work").unwrap();
    let allowed = SecurityEvent::Judge(opinion(
        JudgeDecision::Allow {
            reason: "runs the tests".into(),
        },
        JudgeMode::On,
    ));
    let shadowed = SecurityEvent::Judge(
        opinion(
            JudgeDecision::Failed {
                error: "no answer within 4000 ms".into(),
            },
            JudgeMode::Shadow,
        )
        .beside(Verdict::Allow),
    );
    journal.record_security("s1", &allowed).unwrap();
    let writer = Writer::start(&path).unwrap();
    writer.security(&SessionId("s1".into()), &shadowed).await;

    assert_eq!(journal.security_events("s1").unwrap(), [allowed, shadowed]);
    assert!(journal.security_events("s2").unwrap().is_empty());
    let raw = rusqlite_connection(&path);
    let kinds = raw
        .prepare("SELECT kind FROM security_events ORDER BY seq")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(kinds, ["judge", "judge"]);
    // A kind of a later version is left out of the read, not an error.
    raw.execute(
        "INSERT INTO security_events (session_id, kind, event, created_at)
         VALUES ('s1', 'sandbox', '{\"kind\":\"sandbox\"}', 0)",
        [],
    )
    .unwrap();
    assert_eq!(journal.security_events("s1").unwrap().len(), 2);
    assert!(
        raw.execute("UPDATE security_events SET kind = 'x'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM security_events", []).is_err());
}

fn decision(action: Action, prompt: u64) -> Decision {
    let inputs = CostInputs {
        prompt,
        tail: 1_000,
        freed: 40_000,
        summary: 8_000,
        kept: 9_000,
        turns: 8,
        cold: true,
        quality: 200_000,
        hard: 900_000,
    };
    Decision {
        action,
        reason: Reason::Cost,
        inputs,
        options: vec![
            Candidate {
                action: Action::Continue,
                cost: 0.0,
                gain: 0.0,
                net: 0.0,
            },
            Candidate {
                action,
                cost: -12.5,
                gain: 3.25,
                net: 26.0,
            },
        ],
        relay: None,
    }
}

#[test]
fn decisions_round_trip_with_their_numbers_and_are_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s1", "/work").unwrap();
    journal.open_session("s2", "/work").unwrap();
    let decisions = [
        decision(Action::Mask, 150_000),
        decision(Action::Compact, 300_000),
    ];

    let ids: Vec<u64> = decisions
        .iter()
        .map(|decision| journal.record_decision("s1", decision).unwrap())
        .collect();
    let other = journal
        .record_decision("s2", &decision(Action::Mask, 1))
        .unwrap();

    assert!(ids[0] < ids[1] && ids[1] < other);
    assert_eq!(
        journal.decisions("s1").unwrap(),
        [
            (ids[0], decisions[0].clone()),
            (ids[1], decisions[1].clone())
        ]
    );
    assert_eq!(journal.decisions("s2").unwrap().len(), 1);
    drop(journal);

    let raw = rusqlite_connection(&dir.path().join("journal.db"));
    assert!(
        raw.execute("UPDATE context_decisions SET decision = '{}'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM context_decisions", []).is_err());
}

#[tokio::test]
async fn the_writer_gives_the_id_of_a_decision_which_a_later_miss_names_as_its_cause() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let id = SessionId("s1".into());
    let decided = decision(Action::Compact, 300_000);

    let first = writer.decision(&id, &decided).await.unwrap();
    let second = writer.decision(&id, &decided).await.unwrap();
    assert!(second > first);
    let turn = cache_turn(0, Some(MissCause::OwnEdit(Some(second))));
    writer.cache_turn(&id, &turn).await;

    assert_eq!(
        journal.decisions("s1").unwrap(),
        [(first, decided.clone()), (second, decided)]
    );
    assert_eq!(journal.cache_turns("s1").unwrap(), [turn]);
    assert_eq!(
        turn.miss.unwrap().to_string(),
        format!("own_edit({second})")
    );
}

#[tokio::test]
async fn the_writer_counts_the_messages_committed_before_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let id = SessionId("s1".into());

    writer.append(&id, &user("a")).await;
    writer
        .edit(
            &id,
            &ContextEdit::Mask {
                upto: 1,
                keep: Vec::new(),
            },
        )
        .await;
    writer.append(&id, &user("b")).await;

    let edits = journal.context_edits("s1").unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].after_messages, 1);
    assert_eq!(journal.messages("s1").unwrap().len(), 2);
}

#[tokio::test]
async fn a_row_is_queued_when_asked_even_if_the_caller_never_waits_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let id = SessionId("s1".into());

    // A turn dropped by an interrupt drops the wait it was in, polled or not.
    drop(writer.append(&id, &user("a")));
    drop(writer.edit(
        &id,
        &ContextEdit::Mask {
            upto: 1,
            keep: Vec::new(),
        },
    ));
    writer.append(&id, &user("b")).await;

    assert_eq!(
        journal.messages("s1").unwrap(),
        [row(&user("a")), row(&user("b"))]
    );
    assert_eq!(journal.context_edits("s1").unwrap().len(), 1);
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
async fn the_end_of_a_subagent_is_kept_beside_its_transcript_and_a_killed_one_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("main", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let (done, stopped, killed) = (
        SessionId("done".into()),
        SessionId("stopped".into()),
        SessionId("killed".into()),
    );
    for kid in [&done, &stopped, &killed] {
        writer.open_child(kid, &SessionId("main".into())).await;
        writer.append(kid, &user("work")).await;
    }

    writer.subagent_end(&done, &SubagentEnd::Completed).await;
    // Queued by the call: a run dropped where it stands does not wait for the commit.
    drop(writer.subagent_end(
        &stopped,
        &SubagentEnd::Stopped {
            by: StoppedBy::TaskStop,
        },
    ));
    writer.flush().await;

    assert_eq!(
        journal.subagent_end("done").unwrap(),
        Some(SubagentEnd::Completed)
    );
    assert_eq!(
        journal.subagent_end("stopped").unwrap(),
        Some(SubagentEnd::Stopped {
            by: StoppedBy::TaskStop
        })
    );
    assert_eq!(journal.subagent_end("killed").unwrap(), None);
    assert_eq!(journal.messages("killed").unwrap(), [row(&user("work"))]);
    let raw = rusqlite_connection(&path);
    let statuses = raw
        .prepare("SELECT status FROM subagent_ends ORDER BY seq")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(statuses, ["completed", "stopped"]);
    assert!(raw.execute("DELETE FROM subagent_ends", []).is_err());
    journal
        .record_subagent_end("killed", &SubagentEnd::MaxTurns)
        .unwrap();
    assert_eq!(
        journal.subagent_end("killed").unwrap(),
        Some(SubagentEnd::MaxTurns)
    );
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

#[tokio::test]
async fn a_flush_resolves_once_what_was_queued_before_it_is_committed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let id = SessionId("s1".into());

    // Queued, and not awaited: a session cancelled while it waits for its commit.
    for n in 0..200 {
        drop(writer.append(&id, &user(&n.to_string())));
    }
    writer.flush().await;

    assert_eq!(journal.messages("s1").unwrap().len(), 200);
}

#[test]
fn processes_that_open_an_old_journal_together_migrate_it_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    {
        let raw = rusqlite_connection(&path);
        raw.execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, cwd TEXT NOT NULL, created_at INTEGER NOT NULL);
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let opened = (0..8)
        .map(|_| {
            let path = path.clone();
            std::thread::spawn(move || Journal::open(&path).map(|_| ()))
        })
        .collect::<Vec<_>>();
    for open in opened {
        open.join().unwrap().unwrap();
    }
}

#[tokio::test]
async fn the_last_permission_mode_of_a_session_is_read_back_after_its_messages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let journal = Journal::open(&path).unwrap();
    journal.open_session("s1", "/work").unwrap();
    journal.open_session("s2", "/work").unwrap();
    let writer = Writer::start(&path).unwrap();
    let id = SessionId("s1".into());
    writer.permission_mode(&id, "default").await;
    writer.append(&id, &user("hello")).await;
    writer.permission_mode(&id, "plan").await;

    assert_eq!(
        journal.permission_mode("s1").unwrap().as_deref(),
        Some("plan")
    );
    assert_eq!(journal.permission_mode("s2").unwrap(), None);
    let raw = rusqlite_connection(&path);
    let after: Vec<i64> = raw
        .prepare("SELECT after_messages FROM permission_modes ORDER BY seq")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(after, [0, 1]);
    assert!(
        raw.execute("UPDATE permission_modes SET mode = 'x'", [])
            .is_err()
    );
    assert!(raw.execute("DELETE FROM permission_modes", []).is_err());
}

#[test]
fn a_branch_reads_its_source_up_to_the_fork_then_its_own_messages() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("source", "/work").unwrap();
    let first = user("first");
    journal.append("source", &first).unwrap();
    journal
        .open_fork("branch", "source", "/work", None, None)
        .unwrap();
    let later = user("later in the source");
    journal.append("source", &later).unwrap();
    let own = user("in the branch");
    journal.append("branch", &own).unwrap();

    assert_eq!(
        journal.messages("branch").unwrap(),
        [row(&first), row(&own)]
    );
    assert_eq!(
        journal.messages("source").unwrap(),
        [row(&first), row(&later)]
    );
    assert_eq!(
        journal.forked_from("branch").unwrap().as_deref(),
        Some("source")
    );
}

#[test]
fn ticket_observations_keep_every_change_and_read_the_last_state() {
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    let ticket = |reference: &str, state: &str| tmrw_store::TicketObservation {
        source: "backlog:docs/backlog.md".into(),
        reference: reference.into(),
        title: format!("ticket {reference}"),
        state: state.into(),
        labels: vec!["web".into()],
        ..Default::default()
    };
    journal
        .record_ticket_observation(&ticket("#1", "todo"))
        .unwrap();
    journal
        .record_ticket_observation(&ticket("#2", "todo"))
        .unwrap();
    journal
        .record_ticket_observation(&ticket("#1", "delivered"))
        .unwrap();

    let latest = journal
        .latest_tickets("backlog:docs/backlog.md", None, 10)
        .unwrap();
    assert_eq!(latest.len(), 2);
    assert_eq!(latest[0].ticket.state, "delivered");
    assert_eq!(latest[0].previous_state.as_deref(), Some("todo"));
    assert_eq!(latest[0].ticket.labels, ["web"]);
    let next = journal
        .latest_tickets("backlog:docs/backlog.md", Some("#1"), 10)
        .unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(journal.ticket_transitions(0, 0, 2).unwrap().len(), 2);

    journal
        .record_session_work(&tmrw_store::SessionWork {
            session_id: "s1".into(),
            source: Some("backlog:docs/backlog.md".into()),
            reference: Some("#1".into()),
            objective: None,
        })
        .unwrap();
    assert_eq!(
        journal
            .ticket_sessions("backlog:docs/backlog.md", "#1", 10)
            .unwrap(),
        ["s1"]
    );
    assert_eq!(journal.sessions_cost(&["s1".into()]).unwrap().turns, 0);
}

#[test]
fn the_last_model_of_a_session_is_its_last_call() {
    let dir = tempfile::tempdir().unwrap();
    let journal = Journal::open(dir.path().join("journal.db")).unwrap();
    assert_eq!(journal.last_model("s1").unwrap(), None);
    let usage = tmrw_provider::Usage::default();
    journal
        .record_turn_usage("s1", "demo/first", &usage)
        .unwrap();
    journal
        .record_turn_usage("s1", "demo/model", &usage)
        .unwrap();
    assert_eq!(
        journal.last_model("s1").unwrap().as_deref(),
        Some("demo/model")
    );
}

#[tokio::test]
async fn the_inbox_keeps_every_version_and_reads_where_each_decision_stands() {
    use std::sync::Arc;
    use tmrw_core::{Inbox, InboxKind, InboxState, Parked, SettledBy};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.db");
    let writer = Writer::start(&path).unwrap();
    let inbox = Inbox::new(Arc::new(writer)).with_delay(std::time::Duration::from_secs(60));
    let parked = |session: &str, kind, recommendation: Option<serde_json::Value>| Parked {
        session: SessionId(session.into()),
        project: "/work".into(),
        kind,
        question: json!({"question": "Which?", "options": ["A (Recommended)", "B"]}),
        reversible: kind == InboxKind::Question,
        recommendation,
    };
    let question = inbox
        .park(parked("s1", InboxKind::Question, Some(json!("A"))))
        .await
        .unwrap();
    let permission = inbox
        .park(parked("s1", InboxKind::Permission, None))
        .await
        .unwrap();
    let budget = inbox
        .park(parked("s2", InboxKind::Budget, None))
        .await
        .unwrap();

    let first = inbox.pending(0).await.unwrap();
    assert_eq!(
        first.entries,
        [question.clone(), permission.clone(), budget.clone()]
    );
    assert_eq!(first.next, None);
    let journal = Journal::open(&path).unwrap();
    let page = journal.inbox_pending(0, 2).unwrap();
    assert_eq!(page.entries.len(), 2);
    let rest = journal.inbox_pending(page.next.unwrap(), 2).unwrap();
    assert_eq!(rest.entries, std::slice::from_ref(&budget));

    let settled = inbox
        .settle(&permission.id, json!("allow"), SettledBy::Person)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(journal.inbox_entry(&permission.id).unwrap(), Some(settled));
    assert!(inbox.due(question.created_at).await.unwrap().is_empty());
    let due = inbox
        .settle_due(question.created_at + 60_000)
        .await
        .unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].settled_by, Some(SettledBy::Delay));
    assert_eq!(
        inbox.applied(&question.id).await.unwrap().unwrap().state,
        InboxState::Applied
    );

    let cancelled = inbox.cancel_session(&SessionId("s2".into())).await.unwrap();
    assert_eq!(cancelled.len(), 1);
    assert!(inbox.pending(0).await.unwrap().entries.is_empty());
    assert!(journal.inbox_pending_of("s2").unwrap().is_empty());

    // Nothing is rewritten: three parked, two settled, one applied, one cancelled, and the rows are append-only.
    let conn = rusqlite::Connection::open(&path).unwrap();
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM decisions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 7);
    assert!(conn.execute("DELETE FROM decisions", []).is_err());
}

#[test]
fn step_outcomes_count_in_their_cell_and_a_rewind_takes_a_success_back() {
    use tmrw_core::{RouteCell, RouteDecision, StepEnd, StepKind, StepOutcome};
    let dir = tempfile::tempdir().unwrap();
    let journal = open(&dir);
    journal.open_session("s", "/w").unwrap();
    let cell = RouteCell {
        step: StepKind::ToolLoop,
        model: "claude-opus-5".into(),
        effort: None,
    };
    let decision = journal
        .record_route_decision(
            "s",
            &RouteDecision {
                chosen: cell.clone(),
                calculation: json!({"expected_usd": 0.4}),
            },
        )
        .unwrap();
    for end in [
        StepEnd::Done,
        StepEnd::Error,
        StepEnd::Done,
        StepEnd::Rewound,
    ] {
        let outcome = StepOutcome {
            cell: cell.clone(),
            end,
            calls: 2,
            decision: Some(decision),
        };
        journal.record_step_outcome("s", &outcome).unwrap();
    }

    assert_eq!(journal.step_outcomes("s").unwrap().len(), 4);
    assert_eq!(journal.route_decisions("s").unwrap()[0].0, decision);
    let cells = journal.route_cells().unwrap();
    assert_eq!(cells.len(), 1);
    assert_eq!((cells[0].successes, cells[0].failures), (1, 2));
    assert_eq!(cells[0].cell, cell);
}

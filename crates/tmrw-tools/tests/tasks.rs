//! The task tools of Claude Code, called as the model calls them, from the session of each call.

use serde_json::{Value, json};
use tmrw_tools::{CALLER, Caller, TaskBoards, TaskCreate, TaskGet, TaskList, TaskUpdate, Tool};

struct Tools {
    boards: TaskBoards,
    create: TaskCreate,
    get: TaskGet,
    list: TaskList,
    update: TaskUpdate,
}

impl Tools {
    fn new() -> Self {
        let boards = TaskBoards::default();
        Self {
            create: TaskCreate::new(boards.clone()),
            get: TaskGet::new(boards.clone()),
            list: TaskList::new(boards.clone()),
            update: TaskUpdate::new(boards.clone()),
            boards,
        }
    }
}

/// `tool` called by session `session`.
async fn call(session: &str, tool: &impl Tool, input: Value) -> String {
    let caller = Caller {
        session: session.into(),
        model: "m".into(),
        depth: 0,
        call: "toolu_test".into(),
        prompt_id: None,
        effort: None,
        agent_type: None,
    };
    CALLER.scope(caller, tool.call(input)).await.unwrap()
}

#[tokio::test]
async fn tasks_are_created_listed_and_read_as_claude_code_writes_them() {
    let t = Tools::new();
    assert_eq!(call("s", &t.list, json!({})).await, "No tasks found");
    assert_eq!(
        call(
            "s",
            &t.create,
            json!({ "subject": "Write the parser", "description": "Parse V4A" })
        )
        .await,
        "Task #1 created successfully: Write the parser"
    );
    call(
        "s",
        &t.create,
        json!({ "subject": "Test it", "activeForm": 7 }),
    )
    .await;

    assert_eq!(
        call("s", &t.update, json!({ "taskId": "2", "addBlockedBy": ["1", "9"], "owner": "worker", "status": "pending" })).await,
        "Updated task #2 owner, blockedBy",
        "only what changed, in Claude Code's order; a missing dependency is left out"
    );
    assert_eq!(
        call("s", &t.list, json!({})).await,
        "#1 [pending] Write the parser\n#2 [pending] Test it (worker) [blocked by #1]"
    );
    assert_eq!(
        call("s", &t.get, json!({ "taskId": "1" })).await,
        "Task #1: Write the parser\nStatus: pending\nDescription: Parse V4A\nBlocks: #2"
    );
    assert_eq!(
        call("s", &t.update, json!({ "taskId": "1", "subject": "Write it", "metadata": { "a": 1 }, "status": "completed" })).await,
        "Updated task #1 subject, metadata, status"
    );
    assert_eq!(
        call("s", &t.list, json!({})).await,
        "#1 [completed] Write it\n#2 [pending] Test it (worker)",
        "a completed task blocks nothing"
    );
}

#[tokio::test]
async fn a_missing_task_is_not_found_and_an_id_with_a_hash_names_none() {
    let t = Tools::new();
    call(
        "s",
        &t.create,
        json!({ "subject": "one", "description": "-" }),
    )
    .await;
    for id in ["9", "#1"] {
        assert_eq!(
            call(
                "s",
                &t.update,
                json!({ "taskId": id, "status": "completed" })
            )
            .await,
            "Task not found"
        );
        assert_eq!(
            call("s", &t.get, json!({ "taskId": id })).await,
            "Task not found"
        );
    }
}

#[tokio::test]
async fn a_deleted_task_leaves_the_board_and_its_id_is_not_reused() {
    let t = Tools::new();
    for subject in ["one", "two"] {
        call(
            "s",
            &t.create,
            json!({ "subject": subject, "description": "-" }),
        )
        .await;
    }
    call("s", &t.update, json!({ "taskId": "2", "addBlocks": ["1"] })).await;
    assert_eq!(
        call(
            "s",
            &t.update,
            json!({ "taskId": "2", "status": "deleted" })
        )
        .await,
        "Updated task #2 deleted"
    );
    assert_eq!(call("s", &t.list, json!({})).await, "#1 [pending] one");
    assert_eq!(
        call(
            "s",
            &t.create,
            json!({ "subject": "three", "description": "-" })
        )
        .await,
        "Task #3 created successfully: three"
    );
}

#[tokio::test]
async fn each_conversation_has_its_board_and_a_subagent_shares_its_parents() {
    let t = Tools::new();
    call(
        "first",
        &t.create,
        json!({ "subject": "one", "description": "-" }),
    )
    .await;
    assert_eq!(call("second", &t.list, json!({})).await, "No tasks found");

    t.boards.adopt("child", "first");
    call(
        "child",
        &t.create,
        json!({ "subject": "two", "description": "-" }),
    )
    .await;
    assert_eq!(
        call("first", &t.list, json!({})).await,
        "#1 [pending] one\n#2 [pending] two"
    );
}

#[tokio::test]
async fn a_resumed_session_gets_its_board_back_from_its_calls() {
    let t = Tools::new();
    let created = json!({ "subject": "one", "description": "-" });
    let created_two = json!({ "subject": "two", "description": "-" });
    let done = json!({ "taskId": "1", "status": "completed" });
    let refused = json!({ "taskId": "7", "status": "completed" });
    t.boards.replay(
        "resumed",
        [
            ("TaskCreate", &created, "Task #1 created successfully: one"),
            (
                "TaskCreate",
                &created_two,
                "Task #3 created successfully: two",
            ),
            ("TaskUpdate", &done, "Updated task #1 status"),
            ("TaskUpdate", &refused, "Task not found"),
        ],
    );
    assert_eq!(
        call("resumed", &t.list, json!({})).await,
        "#1 [completed] one\n#3 [pending] two"
    );
    assert_eq!(
        call(
            "resumed",
            &t.create,
            json!({ "subject": "four", "description": "-" })
        )
        .await,
        "Task #4 created successfully: four",
        "the next id follows the last one"
    );
    // A conversation that goes on keeps its board: replaying again changes nothing.
    t.boards.replay(
        "resumed",
        [("TaskCreate", &created, "Task #1 created successfully: one")],
    );
    assert!(
        call("resumed", &t.list, json!({}))
            .await
            .contains("#4 [pending] four")
    );
    assert_eq!(
        TaskCreate::created_id("Task #12 created successfully: x"),
        Some(12)
    );
    assert!(TaskUpdate::applied("Updated task #1 status"));
    assert!(!TaskUpdate::applied("Task not found"));
}

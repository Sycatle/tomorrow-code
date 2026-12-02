use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tmrw_tools::{
    Bash, Edit, FileState, Glob, Read, Todo, TodoList, TodoStatus, TodoWrite, Tool, Write,
};

struct Session {
    dir: tempfile::TempDir,
    read: Read,
    edit: Edit,
    write: Write,
    files: FileState,
}

impl Session {
    fn new() -> Self {
        let files = FileState::default();
        Self {
            dir: tempfile::tempdir().unwrap(),
            read: Read::new(files.clone()),
            edit: Edit::new(files.clone()),
            write: Write::new(files.clone()),
            files,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn file(&self, name: &str, content: &str) -> PathBuf {
        std::fs::write(self.path(name), content).unwrap();
        self.path(name)
    }
}

async fn read(session: &Session, path: &Path) -> Result<String, String> {
    session.read.call(json!({ "file_path": path })).await
}

async fn edit(session: &Session, path: &Path, old: &str, new: &str) -> Result<String, String> {
    session
        .edit
        .call(json!({ "file_path": path, "old_string": old, "new_string": new }))
        .await
}

#[test]
fn specs_carry_claude_code_names_and_schemas() {
    let session = Session::new();
    let todo = TodoWrite::new(TodoList::default()).spec();
    let specs = [session.edit.spec(), session.write.spec(), todo];
    let shape = |index: usize| {
        let schema = &specs[index].input_schema;
        (
            specs[index].name.as_str(),
            schema["required"].clone(),
            schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
        )
    };
    let (name, required, mut keys) = shape(0);
    keys.sort();
    assert_eq!(name, "Edit");
    assert_eq!(required, json!(["file_path", "old_string", "new_string"]));
    assert_eq!(
        keys,
        ["file_path", "new_string", "old_string", "replace_all"]
    );
    let (name, required, mut keys) = shape(1);
    keys.sort();
    assert_eq!(name, "Write");
    assert_eq!(required, json!(["file_path", "content"]));
    assert_eq!(keys, ["content", "file_path"]);
    let (name, required, _) = shape(2);
    assert_eq!(name, "TodoWrite");
    assert_eq!(required, json!(["todos"]));
    let item = &specs[2].input_schema["properties"]["todos"]["items"];
    assert_eq!(item["required"], json!(["content", "status", "activeForm"]));
    assert_eq!(
        item["properties"]["status"]["enum"],
        json!(["pending", "in_progress", "completed"])
    );
}

#[tokio::test]
async fn edit_requires_a_prior_read() {
    let session = Session::new();
    let path = session.file("a.txt", "one\ntwo\n");
    let err = edit(&session, &path, "one", "1").await.unwrap_err();
    assert!(err.contains("has not been read"), "{err}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
}

#[tokio::test]
async fn edit_replaces_one_match_and_shows_a_snippet() {
    let session = Session::new();
    let path = session.file("a.txt", "one\ntwo\nthree\n");
    read(&session, &path).await.unwrap();
    let out = edit(&session, &path, "two", "2").await.unwrap();
    assert!(out.contains("has been updated"), "{out}");
    assert!(out.contains("     2\t2"), "{out}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n2\nthree\n");
    // The edit refreshed what the session knows: a second edit needs no new read.
    edit(&session, &path, "three", "3").await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n2\n3\n");
}

#[tokio::test]
async fn edit_old_string_must_be_unique_unless_replace_all() {
    let session = Session::new();
    let path = session.file("a.txt", "x = 1\ny = x\nz = x\n");
    read(&session, &path).await.unwrap();
    let err = edit(&session, &path, "x", "w").await.unwrap_err();
    assert!(err.contains("Found 3 matches"), "{err}");
    assert!(err.contains("replace_all"), "{err}");

    let out = session
        .edit
        .call(json!({
            "file_path": path, "old_string": "x", "new_string": "w", "replace_all": true
        }))
        .await
        .unwrap();
    assert!(out.contains("All 3 occurrences"), "{out}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "w = 1\ny = w\nz = w\n"
    );
}

#[tokio::test]
async fn edit_reports_actionable_errors() {
    let session = Session::new();
    let path = session.file("a.txt", "one\n");
    read(&session, &path).await.unwrap();

    let missing = edit(&session, &path, "nope", "x").await.unwrap_err();
    assert!(
        missing.contains("was not found") && missing.contains("whitespace"),
        "{missing}"
    );

    let same = edit(&session, &path, "one", "one").await.unwrap_err();
    assert!(same.contains("identical"), "{same}");

    let relative = edit(&session, Path::new("a.txt"), "one", "1")
        .await
        .unwrap_err();
    assert!(relative.contains("absolute"), "{relative}");

    let absent = edit(&session, &session.path("absent.txt"), "one", "1")
        .await
        .unwrap_err();
    assert!(
        absent.contains("does not exist") && absent.contains("Write"),
        "{absent}"
    );
}

#[tokio::test]
async fn edit_refuses_a_file_changed_since_the_read() {
    let session = Session::new();
    let path = session.file("a.txt", "one\n");
    read(&session, &path).await.unwrap();
    std::fs::write(&path, "one\nadded elsewhere\n").unwrap();
    let err = edit(&session, &path, "one", "1").await.unwrap_err();
    assert!(err.contains("changed since it was read"), "{err}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "one\nadded elsewhere\n"
    );

    read(&session, &path).await.unwrap();
    edit(&session, &path, "one\n", "1\n").await.unwrap();
}

#[tokio::test]
async fn edit_with_an_empty_old_string_creates_a_missing_file_only() {
    let session = Session::new();
    let path = session.path("sub/new.txt");
    let out = session
        .edit
        .call(json!({ "file_path": path, "old_string": "", "new_string": "hello\n" }))
        .await
        .unwrap();
    assert!(out.contains("has been created"), "{out}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello\n");

    let err = edit(&session, &path, "", "again").await.unwrap_err();
    assert!(err.contains("already exists"), "{err}");
}

#[tokio::test]
async fn write_creates_files_and_overwrites_only_after_a_read() {
    let session = Session::new();
    let path = session.path("deep/dir/out.txt");
    let created = session
        .write
        .call(json!({ "file_path": path, "content": "v1" }))
        .await
        .unwrap();
    assert!(created.contains("has been created"), "{created}");

    // Written by the session itself: no read needed to overwrite it again.
    session
        .write
        .call(json!({ "file_path": path, "content": "v2" }))
        .await
        .unwrap();

    let other = session.file("other.txt", "keep");
    let err = session
        .write
        .call(json!({ "file_path": other, "content": "lost" }))
        .await
        .unwrap_err();
    assert!(err.contains("has not been read"), "{err}");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "keep");

    read(&session, &other).await.unwrap();
    std::fs::write(&other, "changed by the user").unwrap();
    let err = session
        .write
        .call(json!({ "file_path": other, "content": "lost" }))
        .await
        .unwrap_err();
    assert!(err.contains("changed since it was read"), "{err}");

    read(&session, &other).await.unwrap();
    let out = session
        .write
        .call(json!({ "file_path": other, "content": "new" }))
        .await
        .unwrap();
    assert!(out.contains("overwritten"), "{out}");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "new");
}

/// After an edit of the context, an earlier read may be gone from the conversation: the next one
/// gives the content, not a notice or a diff against what the model no longer sees (#187).
#[tokio::test]
async fn after_an_edit_of_the_context_a_read_gives_the_content_again() {
    let session = Session::new();
    let body = (1..=40).map(|n| format!("line {n}\n")).collect::<String>();
    let path = session.file("a.txt", &body);
    read(&session, &path).await.unwrap();

    session.files.context_edited();
    let again = read(&session, &path).await.unwrap();
    assert!(again.contains("    40\tline 40"), "{again}");
    assert!(
        read(&session, &path).await.unwrap().contains("unchanged"),
        "the read just made is in the conversation"
    );

    session.files.context_edited();
    std::fs::write(&path, body.replace("line 7\n", "line seven\n")).unwrap();
    let changed = read(&session, &path).await.unwrap();
    assert!(changed.contains("     7\tline seven"), "{changed}");

    // What was seen still guards an edit: the file was read, and has not changed since.
    session.files.context_edited();
    session
        .edit
        .call(json!({ "file_path": path, "old_string": "line seven", "new_string": "line 7" }))
        .await
        .unwrap();
}

#[tokio::test]
async fn read_again_says_unchanged_or_returns_the_diff() {
    let session = Session::new();
    let body = (1..=40).map(|n| format!("line {n}\n")).collect::<String>();
    let path = session.file("a.txt", &body);
    let first = read(&session, &path).await.unwrap();
    assert!(first.contains("    40\tline 40"), "{first}");

    let again = read(&session, &path).await.unwrap();
    assert!(again.contains("unchanged"), "{again}");
    assert!(!again.contains("line 40"), "{again}");

    // The same file with another window is a normal read.
    let window = session
        .read
        .call(json!({ "file_path": path, "offset": 2, "limit": 1 }))
        .await
        .unwrap();
    assert!(window.starts_with("     2\tline 2"), "{window}");

    std::fs::write(&path, body.replace("line 20\n", "line twenty\n")).unwrap();
    let diff = read(&session, &path).await.unwrap();
    assert!(diff.contains("changed since you last read"), "{diff}");
    assert!(
        diff.contains("-line 20") && diff.contains("+line twenty"),
        "{diff}"
    );
    assert!(!diff.contains("line 40"), "{diff}");
}

#[tokio::test]
async fn read_returns_a_partial_view_past_25000_tokens() {
    let session = Session::new();
    // 2000 lines (the default limit) of about 80 characters: roughly 40 000 tokens.
    let body = (1..=3000)
        .map(|n| format!("{n:05} {}\n", ".".repeat(74)))
        .collect::<String>();
    let path = session.file("big.txt", &body);
    let out = read(&session, &path).await.unwrap();
    assert!(out.len() <= 25_000 * 4 + 400, "{} bytes", out.len());
    assert!(
        out.contains("Partial view") && out.contains("offset=") && out.contains("limit"),
        "{}",
        &out[out.len() - 300..]
    );
    assert!(out.contains("     1\t00001"), "starts at the first line");
    assert!(!out.contains("03000 ."), "the end is not shown");

    let shown = out.lines().filter(|line| line.contains('\t')).count();
    let next = session
        .read
        .call(json!({ "file_path": path, "offset": shown + 1, "limit": 3 }))
        .await
        .unwrap();
    assert!(next.starts_with(&format!("{:>6}\t", shown + 1)), "{next}");
}

#[tokio::test]
async fn read_refuses_a_file_over_256_kb_without_a_window() {
    let session = Session::new();
    let body = "x".repeat(300 * 1024);
    let path = session.file("huge.txt", &body);

    let refused = read(&session, &path).await.unwrap_err();
    assert!(
        refused.contains("300 KB") && refused.contains("offset"),
        "{refused}"
    );
    let windowed = session
        .read
        .call(json!({ "file_path": path, "offset": 1, "limit": 1 }))
        .await;
    assert!(windowed.is_ok(), "{windowed:?}");
}

#[tokio::test]
async fn read_accepts_line_numbers_as_strings_and_ranges() {
    let session = Session::new();
    let body = (1..=300).map(|n| format!("line {n}\n")).collect::<String>();
    let path = session.file("lines.txt", &body);
    let window = |offset: Value, limit: Value| {
        session
            .read
            .call(json!({ "file_path": path, "offset": offset, "limit": limit }))
    };

    let out = window(json!("150"), json!("2")).await.unwrap();
    assert!(
        out.starts_with("   150\tline 150\n   151\tline 151"),
        "{out}"
    );
    // Distinct windows: re-reading the same one only returns the "unchanged" notice.
    for (range, expected) in [(json!("[150, 160]"), 11), (json!([150, 161]), 12)] {
        let out = window(range, Value::Null).await.unwrap();
        let lines = out.lines().filter(|line| line.contains('\t')).count();
        assert!(out.starts_with("   150\tline 150"), "{out}");
        assert_eq!(lines, expected, "{out}");
    }
    let err = window(json!([160, 150]), Value::Null).await.unwrap_err();
    assert!(err.contains("ends before it starts"), "{err}");
    let err = window(json!("abc"), Value::Null).await.unwrap_err();
    assert!(err.contains("offset must be a whole number"), "{err}");
}

#[tokio::test]
async fn read_on_a_directory_lists_it() {
    let session = Session::new();
    session.file("a.txt", "a");
    std::fs::create_dir(session.path("sub")).unwrap();
    let out = read(&session, session.dir.path()).await.unwrap();
    assert!(out.contains("is a directory"), "{out}");
    assert!(out.contains("a.txt\nsub/"), "{out}");
}

#[tokio::test]
async fn bash_saves_long_output_to_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let bash = Bash::new(dir.path().to_path_buf());
    let out = bash
        .call(json!({ "command": "seq 1 12000" }))
        .await
        .unwrap();
    assert!(out.starts_with("1\n2\n3\n"), "{}", &out[..40]);
    assert!(out.trim_end().ends_with("11999\n12000"), "the tail is kept");
    assert!(out.contains("over the 30000 limit"), "{out}");
    let path = out
        .split("is saved in ")
        .nth(1)
        .and_then(|rest| rest.split(". Read it").next())
        .expect("the message gives the path");
    let saved = std::fs::read_to_string(path).unwrap();
    assert_eq!(saved.lines().count(), 12000);
    assert!(saved.starts_with("1\n2\n") && saved.ends_with("12000\n"));
    assert!(out.len() < 7500, "only a preview comes back: {}", out.len());

    let short = bash.call(json!({ "command": "echo hi" })).await.unwrap();
    assert_eq!(short, "hi\n");
}

#[tokio::test]
async fn bash_failing_command_with_long_output_keeps_the_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let err = Bash::new(dir.path().to_path_buf())
        .call(json!({ "command": "seq 1 12000; exit 3" }))
        .await
        .unwrap_err();
    assert!(err.starts_with("Exit code 3\n"), "{}", &err[..40]);
    assert!(err.contains("is saved in"), "{err}");
}

#[tokio::test]
async fn glob_paths_are_relative_to_the_session_folder_and_absolute_outside_it() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(cwd.join("src")).unwrap();
    std::fs::create_dir(dir.path().join("other")).unwrap();
    std::fs::write(cwd.join("src/a.rs"), "").unwrap();
    std::fs::write(dir.path().join("other/b.rs"), "").unwrap();
    let glob = Glob::new(cwd.clone());

    for input in [
        json!({ "pattern": "*.rs" }),
        json!({ "pattern": "src/*.rs", "path": "." }),
        json!({ "pattern": "*.rs", "path": "src" }),
        json!({ "pattern": "*.rs", "path": cwd }),
    ] {
        assert_eq!(
            glob.call(input.clone()).await.unwrap(),
            "src/a.rs",
            "{input}"
        );
    }
    let outside = dir.path().join("other");
    assert_eq!(
        glob.call(json!({ "pattern": "*.rs", "path": outside }))
            .await
            .unwrap(),
        outside.join("b.rs").display().to_string()
    );
    let missing = glob
        .call(json!({ "pattern": "*.rs", "path": "nope" }))
        .await
        .unwrap_err();
    assert_eq!(
        missing,
        format!(
            "Directory does not exist: nope. Note: your current working directory is {}.",
            cwd.display()
        )
    );
}

#[tokio::test]
async fn glob_shows_the_oldest_hundred_and_sees_what_changed_since_the_last_call() {
    let dir = tempfile::tempdir().unwrap();
    let glob = Glob::new(dir.path().to_path_buf());
    for index in 0..101 {
        let path = dir.path().join(format!("f{index:03}.txt"));
        std::fs::write(&path, "").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(index))
            .unwrap();
    }
    let out = glob.call(json!({ "pattern": "*.txt" })).await.unwrap();
    let lines = out.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 101, "{out}");
    assert_eq!((lines[0], lines[99]), ("f000.txt", "f099.txt"));
    assert_eq!(
        lines[100],
        "(Showing the first 100 files; there are more than 100 matches. Narrow the pattern or \
         path to see the rest.)"
    );

    std::fs::remove_file(dir.path().join("f000.txt")).unwrap();
    std::fs::create_dir(dir.path().join("new")).unwrap();
    std::fs::write(dir.path().join("new/g.md"), "").unwrap();
    let out = glob.call(json!({ "pattern": "*.txt" })).await.unwrap();
    assert!(
        !out.contains("f000.txt") && out.ends_with("f100.txt"),
        "{out}"
    );
    assert_eq!(
        glob.call(json!({ "pattern": "new/*.md" })).await.unwrap(),
        "new/g.md"
    );
}

#[tokio::test]
async fn todo_write_replaces_the_list_and_clears_it_when_all_done() {
    let list = TodoList::default();
    let tool = TodoWrite::new(list.clone());
    let todos = |status: &str| -> Value {
        json!({ "todos": [
            { "content": "Run tests", "status": status, "activeForm": "Running tests" },
            { "content": "Fix bug", "status": "pending", "activeForm": "Fixing bug" }
        ]})
    };
    let out = tool.call(todos("in_progress")).await.unwrap();
    assert!(
        out.starts_with("Todos have been modified successfully"),
        "{out}"
    );
    assert_eq!(
        list.items(),
        [
            Todo {
                content: "Run tests".into(),
                status: TodoStatus::InProgress,
                active_form: "Running tests".into()
            },
            Todo {
                content: "Fix bug".into(),
                status: TodoStatus::Pending,
                active_form: "Fixing bug".into()
            },
        ]
    );

    tool.call(json!({ "todos": [
        { "content": "Run tests", "status": "completed", "activeForm": "Running tests" }
    ]}))
    .await
    .unwrap();
    assert!(list.items().is_empty());

    let bad = tool.call(todos("done")).await.unwrap_err();
    assert!(bad.starts_with("Invalid input for TodoWrite"), "{bad}");
    let empty = tool
        .call(json!({ "todos": [{ "content": "", "status": "pending", "activeForm": "x" }] }))
        .await
        .unwrap_err();
    assert!(empty.contains("empty content"), "{empty}");
}

async fn read_window(session: &Session, path: &Path, offset: usize, limit: usize) -> String {
    session
        .read
        .call(json!({ "file_path": path, "offset": offset, "limit": limit }))
        .await
        .unwrap()
}

#[tokio::test]
async fn read_numbers_lines_past_six_digits_without_padding() {
    let session = Session::new();
    let path = session.file("long.txt", &"x\n".repeat(1_000_001));
    assert_eq!(
        read_window(&session, &path, 999_999, 3).await,
        "999999\tx\n1000000\tx\n1000001\tx"
    );
}

#[tokio::test]
async fn read_replaces_invalid_utf8_bytes_one_by_one() {
    let session = Session::new();
    let path = session.path("latin1.txt");
    std::fs::write(&path, b"caf\xe9\nok\xff\xfe!\n").unwrap();
    assert_eq!(
        read(&session, &path).await.unwrap(),
        "     1\tcaf\u{fffd}\n     2\tok\u{fffd}\u{fffd}!"
    );
}

#[tokio::test]
async fn read_drops_the_carriage_return_of_crlf_lines() {
    let session = Session::new();
    let path = session.file("crlf.txt", "one\r\ntwo\r\n\r\nthree\r\n");
    assert_eq!(
        read(&session, &path).await.unwrap(),
        "     1\tone\n     2\ttwo\n     3\t\n     4\tthree"
    );
}

#[tokio::test]
async fn read_cuts_a_line_at_2000_characters_not_bytes() {
    let session = Session::new();
    let content = format!(
        "{}\n{}\n{}\n{}\n",
        "é".repeat(2001),
        "é".repeat(2000),
        "x".repeat(2001),
        "日".repeat(2500)
    );
    let path = session.file("wide.txt", &content);
    let expected = format!(
        "     1\t{}\n     2\t{}\n     3\t{}\n     4\t{}",
        "é".repeat(2000),
        "é".repeat(2000),
        "x".repeat(2000),
        "日".repeat(2000)
    );
    assert_eq!(read(&session, &path).await.unwrap(), expected);
}

#[tokio::test]
async fn read_reports_an_empty_file() {
    let session = Session::new();
    let path = session.file("empty.txt", "");
    assert_eq!(read(&session, &path).await.unwrap(), "(the file is empty)");
}

#[tokio::test]
async fn read_counts_the_last_line_with_or_without_a_final_newline() {
    let session = Session::new();
    let bare = session.file("bare.txt", "a\nb");
    let ended = session.file("ended.txt", "a\nb\n");
    let blank = session.file("blank.txt", "\n");
    assert_eq!(read(&session, &bare).await.unwrap(), "     1\ta\n     2\tb");
    assert_eq!(
        read(&session, &ended).await.unwrap(),
        "     1\ta\n     2\tb"
    );
    assert_eq!(read(&session, &blank).await.unwrap(), "     1\t");
}

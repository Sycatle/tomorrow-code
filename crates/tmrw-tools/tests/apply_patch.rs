use serde_json::json;
use tmrw_tools::{ApplyPatch, Edit, FileState, Tool};

struct Session {
    dir: tempfile::TempDir,
    files: FileState,
    patch: ApplyPatch,
}

impl Session {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let files = FileState::default();
        Self {
            patch: ApplyPatch::new(files.clone(), dir.path()),
            files,
            dir,
        }
    }

    fn file(&self, name: &str, content: &str) {
        std::fs::write(self.dir.path().join(name), content).unwrap();
    }

    fn content(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap()
    }

    async fn apply(&self, body: &str) -> Result<String, String> {
        let input = format!("*** Begin Patch\n{body}\n*** End Patch");
        self.patch.call(json!({ "input": input })).await
    }
}

#[test]
fn the_spec_is_a_function_with_one_input_string() {
    let spec = Session::new().patch.spec();
    assert_eq!(spec.name, "apply_patch");
    assert_eq!(spec.input_schema["required"], json!(["input"]));
    assert!(spec.input_schema["properties"]["input"].is_object());
}

#[tokio::test]
async fn adds_a_file_with_its_directories() {
    let session = Session::new();
    let result = session
        .apply("*** Add File: src/new.txt\n+one\n+two")
        .await
        .unwrap();
    assert!(result.contains("A src/new.txt"), "{result}");
    assert_eq!(session.content("src/new.txt"), "one\ntwo\n");
}

#[tokio::test]
async fn updates_a_hunk_in_place() {
    let session = Session::new();
    session.file("app.py", "def greet():\n    print(\"Hi\")\n\nprint(1)\n");
    session
        .apply(
            "*** Update File: app.py\n@@ def greet():\n-    print(\"Hi\")\n+    print(\"Hello\")",
        )
        .await
        .unwrap();
    assert_eq!(
        session.content("app.py"),
        "def greet():\n    print(\"Hello\")\n\nprint(1)\n"
    );
}

#[tokio::test]
async fn the_header_picks_among_identical_hunks() {
    let session = Session::new();
    session.file("a.txt", "fn a() {\n    x\n}\nfn b() {\n    x\n}\n");
    session
        .apply("*** Update File: a.txt\n@@ fn b() {\n-    x\n+    y")
        .await
        .unwrap();
    assert_eq!(
        session.content("a.txt"),
        "fn a() {\n    x\n}\nfn b() {\n    y\n}\n"
    );
}

#[tokio::test]
async fn several_hunks_apply_top_to_bottom() {
    let session = Session::new();
    session.file("a.txt", "1\n2\n3\n4\n5\n6\n");
    session
        .apply("*** Update File: a.txt\n@@\n-2\n+two\n@@\n-5\n+five")
        .await
        .unwrap();
    assert_eq!(session.content("a.txt"), "1\ntwo\n3\n4\nfive\n6\n");
}

#[tokio::test]
async fn moves_a_file_while_updating_it() {
    let session = Session::new();
    session.file("old.txt", "a\nb\n");
    let result = session
        .apply("*** Update File: old.txt\n*** Move to: dir/new.txt\n@@\n-b\n+c")
        .await
        .unwrap();
    assert!(result.contains("M old.txt -> dir/new.txt"), "{result}");
    assert!(!session.dir.path().join("old.txt").exists());
    assert_eq!(session.content("dir/new.txt"), "a\nc\n");
}

#[tokio::test]
async fn deletes_a_file() {
    let session = Session::new();
    session.file("gone.txt", "x\n");
    session.apply("*** Delete File: gone.txt").await.unwrap();
    assert!(!session.dir.path().join("gone.txt").exists());
}

#[tokio::test]
async fn a_hunk_that_does_not_match_leaves_every_file_untouched() {
    let session = Session::new();
    session.file("a.txt", "keep\n");
    session.file("b.txt", "other\n");
    let error = session
        .apply(
            "*** Add File: c.txt\n+new\n*** Delete File: a.txt\n\
             *** Update File: b.txt\n@@\n-missing\n+x",
        )
        .await
        .unwrap_err();
    assert!(error.contains("Read b.txt again"), "{error}");
    assert_eq!(session.content("a.txt"), "keep\n");
    assert_eq!(session.content("b.txt"), "other\n");
    assert!(!session.dir.path().join("c.txt").exists());
}

#[tokio::test]
async fn adding_over_an_existing_file_is_an_error() {
    let session = Session::new();
    session.file("a.txt", "keep\n");
    let error = session.apply("*** Add File: a.txt\n+x").await.unwrap_err();
    assert!(error.contains("already exists"), "{error}");
    assert_eq!(session.content("a.txt"), "keep\n");
}

#[tokio::test]
async fn an_end_of_file_hunk_anchors_at_the_end() {
    let session = Session::new();
    session.file("a.txt", "x\ny\nx\n");
    session
        .apply("*** Update File: a.txt\n@@\n-x\n+z\n*** End of File")
        .await
        .unwrap();
    assert_eq!(session.content("a.txt"), "x\ny\nz\n");
}

#[tokio::test]
async fn crlf_files_keep_their_line_endings() {
    let session = Session::new();
    session.file("a.txt", "a\r\nb\r\nc\r\n");
    session
        .apply("*** Update File: a.txt\n@@\n a\n-b\n+x\n+y")
        .await
        .unwrap();
    assert_eq!(session.content("a.txt"), "a\r\nx\r\ny\r\nc\r\n");
}

#[tokio::test]
async fn a_patch_without_its_markers_is_refused() {
    let session = Session::new();
    let error = session
        .patch
        .call(json!({ "input": "*** Add File: a.txt\n+x" }))
        .await
        .unwrap_err();
    assert!(error.contains("*** Begin Patch"), "{error}");
}

#[tokio::test]
async fn the_files_it_writes_can_be_edited_without_a_read() {
    let session = Session::new();
    session.apply("*** Add File: a.txt\n+hello").await.unwrap();
    let edit = Edit::new(session.files.clone());
    let path = session.dir.path().join("a.txt");
    edit.call(json!({ "file_path": path, "old_string": "hello", "new_string": "bye" }))
        .await
        .unwrap();
    assert_eq!(session.content("a.txt"), "bye\n");
}

//! `Read` and `Grep` on the `output:<id>` references of cut tool results.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;
use tmrw_tools::{FileState, Grep, OutputArchive, OutputShelf, Read, SHELF, Tool};

/// One output, number 7.
struct Kept(String);

impl OutputArchive for Kept {
    fn read(&self, id: u64) -> BoxFuture<'static, Result<Option<String>, String>> {
        let text = (id == 7).then(|| self.0.clone());
        Box::pin(async move { Ok(text) })
    }
}

async fn on_shelf<T>(text: &str, page: usize, call: impl Future<Output = T>) -> T {
    SHELF
        // The shelf takes the budget of a Read result: a page is 1 KiB less.
        .scope(
            OutputShelf::new(Arc::new(Kept(text.into())), page + 1024),
            call,
        )
        .await
}

/// A page of `Read` without the line that says where the next one starts.
fn bytes_of(page: &str) -> &str {
    page.split_once("\n[Line").map_or(page, |(bytes, _)| bytes)
}

fn text() -> String {
    (1..=500)
        .map(|n| format!("line {n} é{}\n", "x".repeat(n % 40)))
        .collect()
}

#[tokio::test]
async fn pages_of_an_output_put_end_to_end_are_the_original_bytes() {
    let text = text();
    let read = Read::new(FileState::default());
    for (page, limit) in [
        (4_000, 2_000),
        (50_000, 37),
        (1_000_000, 2_000),
        (300, 2_000),
    ] {
        let mut whole = String::new();
        let mut offset = 1;
        loop {
            let call =
                read.call(json!({ "file_path": "output:7", "offset": offset, "limit": limit }));
            let out = on_shelf(&text, page, call).await.unwrap();
            let piece = bytes_of(&out);
            whole.push_str(piece);
            assert!(
                piece.len() <= page,
                "{} bytes over a page of {page}",
                piece.len()
            );
            if piece.len() == out.len() {
                break;
            }
            offset += piece.lines().count();
        }
        assert_eq!(whole, text, "page {page}, limit {limit}");
    }
}

#[tokio::test]
async fn a_range_is_the_lines_asked_for_as_they_were_written() {
    let text = text();
    let read = Read::new(FileState::default());
    let out = on_shelf(
        &text,
        100_000,
        read.call(json!({ "file_path": "output:7", "offset": 10, "limit": 3 })),
    )
    .await
    .unwrap();
    let expected = text
        .split_inclusive('\n')
        .skip(9)
        .take(3)
        .collect::<String>();
    assert!(out.starts_with(&expected), "{out}");
    assert!(
        out.contains("Lines 10-12 of 500") && out.contains("offset=13"),
        "{out}"
    );
}

#[tokio::test]
async fn a_line_longer_than_a_page_is_cut_and_says_so() {
    let long = format!("{}\nshort\n", "é".repeat(5_000));
    let read = Read::new(FileState::default());
    let out = on_shelf(&long, 1_001, read.call(json!({ "file_path": "output:7" })))
        .await
        .unwrap();
    assert!(
        out.starts_with("éé") && out.contains("longer than a page"),
        "{out}"
    );
    let rest = on_shelf(
        &long,
        1_001,
        read.call(json!({ "file_path": "output:7", "offset": 2 })),
    )
    .await
    .unwrap();
    assert_eq!(rest, "short\n");
}

#[tokio::test]
async fn an_unknown_output_a_bad_reference_and_a_missing_shelf_are_errors() {
    let read = Read::new(FileState::default());
    let missing = on_shelf("x\n", 1_000, read.call(json!({ "file_path": "output:8" })))
        .await
        .unwrap_err();
    assert!(missing.contains("no output:8"), "{missing}");
    let bad = read
        .call(json!({ "file_path": "output:abc" }))
        .await
        .unwrap_err();
    assert!(bad.contains("not an output reference"), "{bad}");
    let none = read
        .call(json!({ "file_path": "output:7" }))
        .await
        .unwrap_err();
    assert!(none.contains("keeps no tool outputs"), "{none}");
    let past = on_shelf(
        "x\n",
        1_000,
        read.call(json!({ "file_path": "output:7", "offset": 5 })),
    )
    .await
    .unwrap_err();
    assert!(past.contains("past the end of output:7"), "{past}");
}

#[tokio::test]
async fn a_page_never_weighs_more_than_a_view_of_a_file() {
    // A budget far over the cap of Read: the page keeps to the cap.
    let text = "x".repeat(300_000);
    let read = Read::new(FileState::default());
    let out = on_shelf(
        &text,
        10_000_000,
        read.call(json!({ "file_path": "output:7" })),
    )
    .await
    .unwrap();
    let bytes = bytes_of(&out);
    assert!(
        bytes.len() <= 99_600 && bytes.len() > 90_000,
        "{}",
        bytes.len()
    );
}

#[tokio::test]
async fn a_limit_of_zero_lines_is_refused() {
    let read = Read::new(FileState::default());
    let error = on_shelf(
        "a\nb\n",
        1_000,
        read.call(json!({ "file_path": "output:7", "limit": 0 })),
    )
    .await
    .unwrap_err();
    assert!(error.contains("limit must be at least 1"), "{error}");
}

#[tokio::test]
async fn grep_searches_an_output_by_its_reference() {
    let text = text();
    let grep = Grep::new(std::env::temp_dir());
    let out = on_shelf(
        &text,
        100_000,
        grep.call(json!({
            "pattern": r"^line 4[0-1]\b",
            "path": "output:7",
            "output_mode": "content",
        })),
    )
    .await
    .unwrap();
    let lines = out.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(lines[0].starts_with("output:7:40:line 40 "), "{out}");
    assert!(lines[1].starts_with("output:7:41:line 41 "), "{out}");

    let count = on_shelf(
        &text,
        100_000,
        grep.call(json!({ "pattern": "xxxxxxxxxx", "path": "output:7", "output_mode": "count" })),
    )
    .await
    .unwrap();
    assert!(count.starts_with("output:7:"), "{count}");
    let none = on_shelf(
        &text,
        100_000,
        grep.call(json!({ "pattern": "absent", "path": "output:7" })),
    )
    .await
    .unwrap();
    assert_eq!(none, "No matches found");
}

#[tokio::test]
async fn a_view_the_session_cuts_is_shown_again_rather_than_said_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.txt");
    std::fs::write(&path, "line of text\n".repeat(400)).unwrap();
    let read = Read::new(FileState::default());
    let input = json!({ "file_path": path });
    for _ in 0..2 {
        // A budget of 2 KiB: the view of 5 KB is cut before the model gets it.
        let out = on_shelf("", 1024, read.call(input.clone())).await.unwrap();
        assert!(!out.contains("unchanged"), "{out}");
    }
}

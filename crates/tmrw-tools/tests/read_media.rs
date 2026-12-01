//! `Read` of what is not plain text: images, PDFs, notebooks, and files over the usual limits.

use std::path::PathBuf;

use serde_json::{Value, json};
use tmrw_provider::{ResultBlock, ToolContent};
use tmrw_tools::{FileState, NotebookEdit, OutputLimit, Read, Tool};

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let path = self.0.path().join(name);
        std::fs::write(&path, content).unwrap();
        path
    }
}

async fn read(read: &Read, input: Value) -> Result<ToolContent, String> {
    read.call_content(input)
        .await
        .map_err(|failure| failure.into_content().text())
}

fn blocks(content: ToolContent) -> Vec<ResultBlock> {
    match content {
        ToolContent::Blocks(blocks) => blocks,
        ToolContent::Text(text) => panic!("expected blocks, got text: {text}"),
    }
}

/// A PDF of `pages` empty pages, with a cross-reference table at the right offsets.
fn pdf(pages: usize) -> Vec<u8> {
    let kids = (0..pages)
        .map(|page| format!("{} 0 R", page + 3))
        .collect::<Vec<_>>()
        .join(" ");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>"),
    ];
    for _ in 0..pages {
        objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>".to_owned());
    }
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    out
}

fn has_pdftoppm() -> bool {
    std::process::Command::new("pdftoppm")
        .arg("-v")
        .output()
        .is_ok()
}

#[tokio::test]
async fn an_image_is_read_as_an_image_block() {
    let dir = Dir::new();
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    let path = dir.file("shot.png", png);

    let content = read(
        &Read::new(FileState::default()),
        json!({ "file_path": path }),
    )
    .await
    .unwrap();
    match blocks(content).as_slice() {
        [ResultBlock::Image { source }] => {
            assert_eq!(source.media_type(), "image/png");
            assert_eq!(source.data(), "iVBORw0KGgoAAAANSUhEUg==");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_short_pdf_is_read_whole_and_a_long_one_by_pages() {
    let dir = Dir::new();
    let tool = Read::new(FileState::default());
    let short = dir.file("short.pdf", &pdf(2));
    let content = read(&tool, json!({ "file_path": short })).await.unwrap();
    match blocks(content).as_slice() {
        [ResultBlock::Document { source }] => assert_eq!(source.media_type(), "application/pdf"),
        other => panic!("{other:?}"),
    }

    let long = dir.file("long.pdf", &pdf(12));
    let error = read(&tool, json!({ "file_path": long })).await.unwrap_err();
    assert!(
        error.contains("12 pages") && error.contains("pages"),
        "{error}"
    );
    let error = read(&tool, json!({ "file_path": long, "pages": "1-25" }))
        .await
        .unwrap_err();
    assert!(error.contains("20 at most"), "{error}");
    let error = read(&tool, json!({ "file_path": long, "pages": "13" }))
        .await
        .unwrap_err();
    assert!(error.contains("past its end"), "{error}");

    if !has_pdftoppm() {
        return;
    }
    let content = read(&tool, json!({ "file_path": long, "pages": "11-14" }))
        .await
        .unwrap();
    let blocks = blocks(content);
    assert_eq!(
        blocks.len(),
        4,
        "two pages, each after its line: {blocks:?}"
    );
    assert!(matches!(&blocks[0], ResultBlock::Text { text } if text.starts_with("Page 11 of")));
    assert!(
        matches!(&blocks[3], ResultBlock::Image { source } if source.media_type() == "image/jpeg")
    );
}

#[tokio::test]
async fn pages_are_refused_for_what_is_not_a_pdf() {
    let dir = Dir::new();
    let path = dir.file("notes.txt", b"hello\n");
    let error = read(
        &Read::new(FileState::default()),
        json!({ "file_path": path, "pages": "1" }),
    )
    .await
    .unwrap_err();
    assert!(error.contains("PDF files only"), "{error}");
}

#[tokio::test]
async fn a_notebook_is_read_by_cells_with_their_outputs_and_can_then_be_edited() {
    let dir = Dir::new();
    let notebook = json!({
        "cells": [
            { "cell_type": "markdown", "id": "intro", "metadata": {}, "source": ["# Title\n", "text"] },
            {
                "cell_type": "code", "metadata": {}, "execution_count": 1, "source": "print(1)",
                "outputs": [
                    { "output_type": "stream", "name": "stdout", "text": ["1\n"] },
                    { "output_type": "display_data", "metadata": {}, "data": { "image/png": "iVBO\nRw==\n", "text/plain": "<Figure>" } },
                    { "output_type": "error", "ename": "ValueError", "evalue": "bad", "traceback": [] }
                ]
            }
        ],
        "metadata": {}, "nbformat": 4, "nbformat_minor": 5
    });
    let path = dir.file("a.ipynb", notebook.to_string().as_bytes());
    let files = FileState::default();
    let content = read(&Read::new(files.clone()), json!({ "file_path": path }))
        .await
        .unwrap();
    let blocks = blocks(content);
    let [
        ResultBlock::Text { text: before },
        ResultBlock::Image { source },
        ResultBlock::Text { text: after },
    ] = blocks.as_slice()
    else {
        panic!("{blocks:?}");
    };
    assert_eq!(
        before,
        "<cell id=\"intro\"><cell_type>markdown</cell_type># Title\ntext</cell id=\"intro\">\n\
         <cell id=\"cell-1\">print(1)</cell id=\"cell-1\">\n<output>\n1\n</output>\n"
    );
    assert_eq!(source.data(), "iVBORw==");
    assert_eq!(after, "<output>\nValueError: bad\n</output>\n");

    let edited = NotebookEdit::new(files)
        .call(json!({ "notebook_path": path, "cell_id": "cell-1", "new_source": "print(2)" }))
        .await;
    assert!(edited.is_ok(), "{edited:?}");
}

#[tokio::test]
async fn allow_large_reads_past_the_usual_limits_and_asks_for_the_room_of_the_context() {
    let dir = Dir::new();
    let line = "x".repeat(199);
    let big = vec![line.as_str(); 3_000].join("\n");
    let path = dir.file("big.txt", big.as_bytes());
    let tool = Read::new(FileState::default());

    let refused = read(&tool, json!({ "file_path": path })).await.unwrap_err();
    assert!(refused.contains("allow_large"), "{refused}");
    let input = json!({ "file_path": path, "allow_large": true });
    let whole = read(&tool, input.clone()).await.unwrap().text();
    assert_eq!(whole.lines().count(), 3_000);
    assert!(!whole.contains("Partial view"));
    assert_eq!(tool.output_limit(&input), OutputLimit::Context);
    assert_eq!(
        tool.output_limit(&json!({ "file_path": path })),
        OutputLimit::Unscaled
    );
}

#[test]
fn the_read_spec_takes_pages_and_allow_large() {
    let spec = Read::new(FileState::default()).spec();
    let properties = spec.input_schema["properties"].as_object().unwrap();
    let mut keys = properties.keys().cloned().collect::<Vec<_>>();
    keys.sort();
    assert_eq!(
        keys,
        ["allow_large", "file_path", "limit", "offset", "pages"]
    );
}

fn has(program: &str) -> bool {
    std::process::Command::new(program)
        .arg("--version")
        .output()
        .is_ok()
}

/// A PDF rewritten by Ghostscript: linearized, its objects in compressed streams, so that its
/// pages cannot be counted in its bytes.
fn compressed(dir: &Dir, pages: usize) -> Option<PathBuf> {
    if !has("gs") {
        return None;
    }
    let plain = dir.file("plain.pdf", &pdf(pages));
    let out = dir.0.path().join("compressed.pdf");
    let status = std::process::Command::new("gs")
        .args([
            "-q",
            "-dNOPAUSE",
            "-dBATCH",
            "-sDEVICE=pdfwrite",
            "-dFastWebView=true",
        ])
        .args(["-dCompatibilityLevel=1.5", "-dWriteObjStms=true"])
        .arg(format!("-sOutputFile={}", out.display()))
        .arg(&plain)
        .status()
        .ok()?;
    status.success().then_some(out)
}

#[tokio::test]
async fn the_pages_of_a_compressed_pdf_are_counted_by_pdfinfo() {
    let dir = Dir::new();
    let Some(path) = compressed(&dir, 12) else {
        return;
    };
    if !has("pdfinfo") {
        return;
    }
    let bytes = std::fs::read(&path).unwrap();
    assert!(
        !String::from_utf8_lossy(&bytes).contains("/Type /Page\n"),
        "the pages are hidden in object streams"
    );
    let error = read(
        &Read::new(FileState::default()),
        json!({ "file_path": path }),
    )
    .await
    .unwrap_err();
    assert!(error.contains("12 pages"), "{error}");
}

#[tokio::test]
async fn a_pdf_header_is_found_in_the_first_kilobyte_and_a_name_makes_no_pdf() {
    let dir = Dir::new();
    let mut late = b"%junk line before the header\n".to_vec();
    late.extend(pdf(1));
    let path = dir.file("late", &late);
    let content = read(
        &Read::new(FileState::default()),
        json!({ "file_path": path }),
    )
    .await
    .unwrap();
    assert!(matches!(
        blocks(content).as_slice(),
        [ResultBlock::Document { .. }]
    ));

    let fake = dir.file("fake.pdf", b"plain text in a .pdf\n");
    let content = read(
        &Read::new(FileState::default()),
        json!({ "file_path": fake }),
    )
    .await
    .unwrap();
    assert_eq!(content.text(), "     1\tplain text in a .pdf");
}

#[tokio::test]
async fn a_binary_file_is_refused_and_a_model_without_media_is_told() {
    let dir = Dir::new();
    let binary = dir.file("blob.bin", b"ELF\0\0\x01");
    let error = read(
        &Read::new(FileState::default()),
        json!({ "file_path": binary }),
    )
    .await
    .unwrap_err();
    assert!(error.contains("binary file"), "{error}");

    let png = dir.file("shot.png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR");
    let blind = Read::new(FileState::default()).without_media();
    let error = read(&blind, json!({ "file_path": png })).await.unwrap_err();
    assert!(error.contains("cannot see them"), "{error}");
}

#[tokio::test]
async fn an_image_is_refused_by_the_size_of_its_base64() {
    let dir = Dir::new();
    let mut big = b"\x89PNG\r\n\x1a\n".to_vec();
    big.resize(tmrw_provider::ImageSource::MAX_BYTES + 1, 0);
    let path = dir.file("big.png", &big);
    let error = read(
        &Read::new(FileState::default()),
        json!({ "file_path": path }),
    )
    .await
    .unwrap_err();
    assert!(error.contains("over the"), "{error}");
}

#[tokio::test]
async fn a_large_notebook_says_how_to_read_it() {
    let dir = Dir::new();
    let source = "x".repeat(300 * 1024);
    let notebook = json!({ "cells": [{ "cell_type": "code", "metadata": {}, "source": source, "outputs": [] }] });
    let path = dir.file("big.ipynb", notebook.to_string().as_bytes());
    let error = read(
        &Read::new(FileState::default()),
        json!({ "file_path": path }),
    )
    .await
    .unwrap_err();
    assert!(
        error.contains("notebook") && error.contains("allow_large"),
        "{error}"
    );
}

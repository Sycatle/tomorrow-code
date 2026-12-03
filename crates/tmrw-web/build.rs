//! Compresses the built front (`web/app/dist`) in brotli once, at build, and writes the table of
//! the embedded files that `assets.rs` includes. Without the `front` feature, or without a built
//! front, the table is empty and the server answers with the page that says how to build it.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

use sha2::{Digest, Sha256};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist = manifest.join("../../web/app/dist");
    println!("cargo::rerun-if-changed=build.rs");
    let mut table = String::from("&[\n");
    if env::var_os("CARGO_FEATURE_FRONT").is_some() {
        println!("cargo::rerun-if-changed={}", dist.display());
        if dist.join("index.html").is_file() {
            let mut files = Vec::new();
            walk(&dist, &mut files);
            // Sorted as strings: the server finds a path by binary search.
            let mut files: Vec<(String, PathBuf)> = files
                .into_iter()
                .map(|file| {
                    let path = file
                        .strip_prefix(&dist)
                        .expect("under dist")
                        .to_string_lossy()
                        .replace('\\', "/");
                    (path, file)
                })
                .collect();
            files.sort();
            for (index, (path, file)) in files.iter().enumerate() {
                if path.ends_with(".map") {
                    continue;
                }
                let raw = fs::read(file).expect("read a built file");
                let blob = out.join(format!("front-{index}.br"));
                fs::write(&blob, compress(&raw)).expect("write a compressed file");
                let digest = Sha256::digest(&raw);
                let etag: String = digest[..8]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                // Vite puts the hashed files, and only them, under `assets/`.
                let immutable = path.starts_with("assets/");
                writeln!(
                    table,
                    "    Asset::new({path:?}, {mime:?}, \"\\\"{etag}\\\"\", {immutable}, include_bytes!({blob:?})),",
                    mime = mime(&path),
                    blob = blob.to_string_lossy(),
                )
                .expect("write to a string");
            }
        }
    }
    table.push(']');
    fs::write(out.join("front.rs"), table).expect("write the table of the front");
}

fn walk(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dist").flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, into);
        } else {
            into.push(path);
        }
    }
}

fn compress(raw: &[u8]) -> Vec<u8> {
    let mut compressed = Vec::new();
    {
        let mut writer = brotli::CompressorWriter::new(&mut compressed, 4096, 11, 22);
        writer.write_all(raw).expect("compress in memory");
    }
    compressed
}

fn mime(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

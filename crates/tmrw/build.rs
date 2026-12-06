//! Stamps the identity of the build: `TMRW_VERSION` (given by `release/release.sh`, otherwise
//! `X.Y.Z-dev+<sha>[.dirty]` from `release/version.sh`), `TMRW_COMMIT` and `TMRW_BUILD_DATE`. Reruns
//! only when HEAD moves, so the incremental cache stays warm; `.dirty` is the state at that time.

use std::path::Path;
use std::process::Command;

fn output(program: &str, args: &[&str], dir: &Path) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let root = Path::new(&manifest).join("../..");
    println!("cargo:rerun-if-env-changed=TMRW_VERSION");
    for path in
        ["HEAD".to_owned()]
            .into_iter()
            .chain(output("git", &["symbolic-ref", "-q", "HEAD"], &root))
    {
        if let Some(file) = output("git", &["rev-parse", "--git-path", &path], &root) {
            println!("cargo:rerun-if-changed={}", root.join(file).display());
        }
    }

    let commit = output("git", &["rev-parse", "--short", "HEAD"], &root);
    let version = std::env::var("TMRW_VERSION")
        .ok()
        .filter(|version| !version.is_empty())
        .or_else(|| output("bash", &["release/version.sh", "dev"], &root))
        .unwrap_or_else(|| {
            let pkg = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
            format!("{pkg}-dev+{}", commit.as_deref().unwrap_or("unknown"))
        });
    let date = output("date", &["-u", "+%F"], &root).unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=TMRW_VERSION={version}");
    println!(
        "cargo:rustc-env=TMRW_COMMIT={}",
        commit.as_deref().unwrap_or("unknown")
    );
    println!("cargo:rustc-env=TMRW_BUILD_DATE={date}");
}

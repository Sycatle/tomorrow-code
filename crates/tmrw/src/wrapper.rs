//! The Claude Code extension of an IDE starts `<claudeProcessWrapper> <path of claude> <arguments>`:
//! with tmrw as the wrapper, the path of the executable it believed to launch comes first and is
//! dropped, so that the panel speaks stream-json to tmrw as it would to claude.

use std::ffi::OsString;
use std::path::Path;

/// The arguments of the process, without the executable path the extension passes to its wrapper.
pub fn argv_without_claude_path(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args: Vec<OsString> = args.into_iter().collect();
    if args
        .get(1)
        .is_some_and(|first| names_claude(Path::new(first)))
    {
        args.remove(1);
    }
    args
}

fn names_claude(path: &Path) -> bool {
    path.is_absolute()
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem == "claude")
}

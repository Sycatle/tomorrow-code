//! Path rules (`Read(...)`, `Edit(...)`): gitignore-like patterns anchored as Claude Code does.

use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};

pub struct Pattern {
    matchers: Vec<GlobMatcher>,
    /// `!pattern` carves paths out of the rules listed before it.
    pub negated: bool,
}

impl Pattern {
    /// `None` when the rule cannot be used as a path pattern: an allow rule then approves nothing
    /// and a deny rule refuses the whole tool.
    ///
    /// - `//path` is absolute, `~/path` starts at the home directory, `/path` at the settings
    ///   source (`anchor`), `./path` and `path/with/slash` at the current directory;
    /// - a bare name (`.env`) matches at any depth under the current directory, and so does
    ///   `dir/**` in deny and ask rules.
    pub fn new(
        spec: &str,
        anchor: &Path,
        cwd: &Path,
        home: Option<&Path>,
        allow: bool,
    ) -> Option<Self> {
        let (negated, spec) = match spec.trim().strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, spec.trim()),
        };
        if spec.is_empty() || (negated && allow) {
            return None;
        }
        let (base, pattern) = if let Some(rest) = spec.strip_prefix("//") {
            (PathBuf::from("/"), rest.to_string())
        } else if spec == "~" || spec.starts_with("~/") {
            (
                home?.to_path_buf(),
                spec[1..].trim_start_matches('/').into(),
            )
        } else if let Some(rest) = spec.strip_prefix('/') {
            (anchor.to_path_buf(), rest.to_string())
        } else if let Some(rest) = spec.strip_prefix("./") {
            (cwd.to_path_buf(), rest.to_string())
        } else {
            let spec = spec.trim_end_matches('/');
            let any_depth = !spec.contains('/')
                || (!allow
                    && spec
                        .strip_suffix("/**")
                        .is_some_and(|dir| !dir.contains('/')));
            let pattern = if any_depth {
                format!("**/{spec}")
            } else {
                spec.to_string()
            };
            (cwd.to_path_buf(), pattern)
        };
        let pattern = pattern.trim_end_matches('/');
        if pattern.is_empty() {
            return None;
        }
        let absolute = format!("{}/{pattern}", escape(&base));
        // `dir/**` also covers `dir` itself, which `Grep` and `Glob` search as a whole.
        let directory = absolute.strip_suffix("/**");
        let matchers = std::iter::once(absolute.as_str())
            .chain(directory)
            .map(|glob| {
                let glob = GlobBuilder::new(glob)
                    .literal_separator(true)
                    .build()
                    .ok()?;
                Some(glob.compile_matcher())
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { matchers, negated })
    }

    /// The path itself matches.
    pub fn matches_path(&self, path: &Path) -> bool {
        self.matchers.iter().any(|matcher| matcher.is_match(path))
    }

    /// A directory above the path matches, which covers everything under it.
    pub fn matches_parent(&self, path: &Path) -> bool {
        path.ancestors()
            .skip(1)
            .any(|parent| self.matches_path(parent))
    }
}

fn escape(base: &Path) -> String {
    let mut escaped = String::new();
    for ch in base.to_string_lossy().trim_end_matches('/').chars() {
        if matches!(ch, '*' | '?' | '[' | ']' | '{' | '}' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// Makes a tool input absolute without touching the disk: `~` expanded, `.` and `..` folded.
pub fn absolute(path: &str, cwd: &Path, home: Option<&Path>) -> PathBuf {
    let expanded = match (path, home) {
        ("~", Some(home)) => home.to_path_buf(),
        (path, Some(home)) if path.starts_with("~/") => home.join(&path[2..]),
        _ => PathBuf::from(path),
    };
    let mut folded = PathBuf::new();
    for component in cwd.join(expanded).components() {
        match component {
            Component::ParentDir => {
                folded.pop();
            }
            Component::CurDir => {}
            other => folded.push(other),
        }
    }
    folded
}

/// Where the path leads through symlinks: the deepest existing ancestor is resolved, the rest is
/// kept as written.
pub fn resolve(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(real) = existing.canonicalize() {
            return missing
                .iter()
                .rev()
                .fold(real, |real, name| real.join(name));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/work/app";
    const HOME: &str = "/home/me";
    const ANCHOR: &str = "/work/app";

    fn hit(spec: &str, allow: bool, path: &str) -> bool {
        let pattern = Pattern::new(
            spec,
            Path::new(ANCHOR),
            Path::new(CWD),
            Some(Path::new(HOME)),
            allow,
        )
        .expect("usable pattern");
        let path = Path::new(path);
        pattern.matches_path(path) || pattern.matches_parent(path)
    }

    #[test]
    fn the_four_anchors() {
        assert!(hit("//etc/passwd", true, "/etc/passwd"));
        assert!(!hit("/etc/passwd", true, "/etc/passwd"));
        assert!(hit("/src/**", true, "/work/app/src/a.ts"));
        assert!(!hit("/src/**", true, "/work/app/vendor/src/a.ts"));
        assert!(hit("~/Documents/*.pdf", true, "/home/me/Documents/a.pdf"));
        assert!(!hit(
            "~/Documents/*.pdf",
            true,
            "/home/me/Documents/a/b.pdf"
        ));
        assert!(hit("./notes.md", true, "/work/app/notes.md"));
        assert!(!hit("./notes.md", true, "/work/app/docs/notes.md"));
        assert!(hit("docs/*.md", true, "/work/app/docs/a.md"));
        assert!(!hit("docs/*.md", true, "/work/other/docs/a.md"));
    }

    #[test]
    fn a_settings_anchor_other_than_the_cwd_is_used_by_a_leading_slash() {
        let pattern = Pattern::new(
            "/skills/**",
            Path::new("/home/me/.claude"),
            Path::new(CWD),
            None,
            true,
        )
        .unwrap();
        assert!(pattern.matches_path(Path::new("/home/me/.claude/skills/a.md")));
        assert!(!pattern.matches_path(Path::new("/work/app/skills/a.md")));
    }

    #[test]
    fn bare_names_match_at_any_depth_under_the_cwd_only() {
        for allow in [true, false] {
            assert!(hit(".env", allow, "/work/app/.env"));
            assert!(hit(".env", allow, "/work/app/a/b/.env"));
            assert!(hit("**/.env", allow, "/work/app/a/.env"));
            assert!(!hit(".env", allow, "/work/.env"));
            assert!(!hit(".env", allow, "/work/other/.env"));
            assert!(hit("*.env", allow, "/work/app/prod.env"));
        }
    }

    #[test]
    fn a_single_directory_pattern_is_anchored_in_allow_and_deep_in_deny() {
        assert!(hit("src/**", true, "/work/app/src/app.ts"));
        assert!(!hit("src/**", true, "/work/app/vendor/pkg/src/lib.js"));
        assert!(hit("src/**", false, "/work/app/src/app.ts"));
        assert!(hit("src/**", false, "/work/app/vendor/pkg/src/lib.js"));
        assert!(hit("**/src/**", true, "/work/app/vendor/pkg/src/lib.js"));
        assert!(!hit("/src/**", false, "/work/app/vendor/pkg/src/lib.js"));
        assert!(!hit(
            "src/components/**",
            false,
            "/work/app/a/src/components/b.ts"
        ));
        assert!(hit("secrets/", false, "/work/app/a/secrets/key"));
    }

    #[test]
    fn a_directory_covers_what_is_under_it() {
        assert!(hit("./secrets", true, "/work/app/secrets/key.pem"));
        assert!(hit("//etc", true, "/etc/hosts"));
        assert!(!hit("//etc", true, "/etcetera/hosts"));
    }

    #[test]
    fn stars_stay_inside_a_segment_and_double_stars_cross_directories() {
        assert!(hit("docs/*", true, "/work/app/docs/a.md"));
        assert!(!hit("docs/*/x", true, "/work/app/docs/a/b/x"));
        assert!(hit("docs/**/x", true, "/work/app/docs/a/b/x"));
        assert!(hit("docs/**/x", true, "/work/app/docs/x"));
    }

    #[test]
    fn special_characters_in_the_base_are_literal() {
        let pattern = Pattern::new(
            "/a.txt",
            Path::new("/work/[app]"),
            Path::new(CWD),
            None,
            true,
        )
        .unwrap();
        assert!(pattern.matches_path(Path::new("/work/[app]/a.txt")));
        assert!(!pattern.matches_path(Path::new("/work/a/a.txt")));
    }

    #[test]
    fn unusable_patterns_are_none() {
        let build = |spec: &str, allow: bool| {
            Pattern::new(spec, Path::new(ANCHOR), Path::new(CWD), None, allow)
        };
        assert!(build("", true).is_none());
        assert!(build("//", true).is_none());
        assert!(build("a/[", true).is_none());
        assert!(build("~/x", true).is_none(), "no home directory");
        assert!(build("!x", true).is_none(), "negated allow");
        assert!(build("!x", false).unwrap().negated);
    }

    #[test]
    fn paths_are_folded_and_expanded() {
        let cwd = Path::new("/work/app");
        let home = Some(Path::new("/home/me"));
        assert_eq!(
            absolute("a/../b/./c", cwd, home),
            Path::new("/work/app/b/c")
        );
        assert_eq!(absolute("/etc/x", cwd, home), Path::new("/etc/x"));
        assert_eq!(absolute("~/x", cwd, home), Path::new("/home/me/x"));
        assert_eq!(absolute("../../etc", cwd, home), Path::new("/etc"));
    }

    #[test]
    fn symlinks_are_resolved_even_below_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().canonicalize().unwrap();
        std::fs::create_dir(real.join("target")).unwrap();
        std::os::unix::fs::symlink(real.join("target"), real.join("link")).unwrap();
        assert_eq!(
            resolve(&real.join("link/new.txt")),
            real.join("target/new.txt")
        );
        assert_eq!(
            resolve(Path::new("/definitely/missing")),
            Path::new("/definitely/missing")
        );
    }
}

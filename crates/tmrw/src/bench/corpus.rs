use std::path::Path;

use serde::Deserialize;

/// One line of `bench/corpus.jsonl`.
#[derive(Debug, Clone, Deserialize)]
pub struct Task {
    pub id: String,
    pub repo: String,
    pub parent: String,
    pub reference: String,
    pub statement: String,
    pub oracle: String,
    #[serde(default)]
    pub setup: String,
    #[serde(default)]
    pub tests: Vec<String>,
    pub kind: String,
    pub language: String,
    pub size: String,
    #[serde(default)]
    pub validated: bool,
}

impl Task {
    /// What `--tag` matches: kind, language, size and the repository name.
    fn has_tag(&self, tag: &str) -> bool {
        let repo = self.repo.trim_end_matches(".git");
        let repo = repo.rsplit(['/', ':']).next().unwrap_or(repo);
        [self.kind.as_str(), &self.language, &self.size, repo]
            .iter()
            .any(|own| own.eq_ignore_ascii_case(tag))
    }
}

pub fn load(path: &Path) -> Result<Vec<Task>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| {
            serde_json::from_str(line)
                .map_err(|error| format!("{}:{}: {error}", path.display(), index + 1))
        })
        .collect()
}

pub struct Selection {
    pub tasks: Vec<Task>,
    /// Tasks that matched the filters but are not validated, so were left out.
    pub skipped_unvalidated: Vec<String>,
}

/// Keeps the tasks named by `ids` (all when empty) that carry every tag of `tags`. Tasks that
/// `validate.sh` has not confirmed are left out unless `include_unvalidated`.
pub fn select(
    tasks: Vec<Task>,
    ids: &[String],
    tags: &[String],
    include_unvalidated: bool,
) -> Result<Selection, String> {
    if let Some(unknown) = ids
        .iter()
        .find(|id| !tasks.iter().any(|task| &task.id == *id))
    {
        return Err(format!("unknown task: {unknown}"));
    }
    let (kept, left): (Vec<_>, Vec<_>) = tasks
        .into_iter()
        .filter(|task| ids.is_empty() || ids.contains(&task.id))
        .filter(|task| tags.iter().all(|tag| task.has_tag(tag)))
        .partition(|task| include_unvalidated || task.validated);
    Ok(Selection {
        tasks: kept,
        skipped_unvalidated: left.into_iter().map(|task| task.id).collect(),
    })
}

/// Whether `path` is a test file of the task's language, the same rule as `bench/validate.sh`.
pub fn is_test_file(language: &str, path: &str) -> bool {
    let mut segments = path.split('/').collect::<Vec<_>>();
    let file = segments.pop().unwrap_or_default();
    let in_test_dir = |dirs: &[&str]| segments.iter().any(|segment| dirs.contains(segment));
    if language == "rust" {
        return in_test_dir(&["test", "tests"])
            || file == "test.rs"
            || file == "tests.rs"
            || file.ends_with("_test.rs")
            || file.ends_with("_tests.rs");
    }
    let stem = file.rsplit_once('.');
    let script = stem.is_some_and(|(_, ext)| {
        matches!(
            ext,
            "js" | "jsx"
                | "ts"
                | "tsx"
                | "mjs"
                | "mjsx"
                | "mts"
                | "mtsx"
                | "cjs"
                | "cjsx"
                | "cts"
                | "ctsx"
        )
    });
    let named = stem.is_some_and(|(stem, _)| stem.ends_with(".test") || stem.ends_with(".spec"));
    in_test_dir(&["__tests__", "test", "tests"]) || (script && named)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, kind: &str, language: &str, size: &str, validated: bool) -> Task {
        Task {
            id: id.into(),
            repo: "git@github.com:example/shop.git".into(),
            parent: "p".into(),
            reference: "r".into(),
            statement: "s".into(),
            oracle: "true".into(),
            setup: String::new(),
            tests: Vec::new(),
            kind: kind.into(),
            language: language.into(),
            size: size.into(),
            validated,
        }
    }

    fn corpus() -> Vec<Task> {
        vec![
            task("a", "bug", "ts", "S", true),
            task("b", "feature", "ts", "M", true),
            task("c", "bug", "rust", "S", false),
        ]
    }

    fn ids(selection: &Selection) -> Vec<&str> {
        selection
            .tasks
            .iter()
            .map(|task| task.id.as_str())
            .collect()
    }

    #[test]
    fn no_filter_keeps_validated_tasks_only() {
        let selection = select(corpus(), &[], &[], false).unwrap();
        assert_eq!(ids(&selection), ["a", "b"]);
        assert_eq!(selection.skipped_unvalidated, ["c"]);
    }

    #[test]
    fn tasks_filter_names_ids() {
        let selection = select(corpus(), &["b".into()], &[], false).unwrap();
        assert_eq!(ids(&selection), ["b"]);
        assert!(select(corpus(), &["zzz".into()], &[], false).is_err());
    }

    #[test]
    fn tags_are_anded_and_match_kind_language_size_and_repo() {
        let tags = |list: &[&str]| list.iter().map(|tag| tag.to_string()).collect::<Vec<_>>();
        let run = |list: &[&str]| {
            ids(&select(corpus(), &[], &tags(list), true).unwrap())
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        };
        assert_eq!(run(&["bug"]), ["a", "c"]);
        assert_eq!(run(&["bug", "TS"]), ["a"]);
        assert_eq!(run(&["shop", "m"]), ["b"]);
        assert!(run(&["nope"]).is_empty());
    }

    #[test]
    fn include_unvalidated_runs_them() {
        let selection = select(corpus(), &[], &[], true).unwrap();
        assert_eq!(ids(&selection), ["a", "b", "c"]);
    }

    #[test]
    fn the_example_corpus_parses() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench/corpus.example.jsonl");
        assert!(!load(&path).unwrap().is_empty());
    }

    #[test]
    fn test_file_rules_follow_validate_sh() {
        assert!(is_test_file("ts", "tests/a.test.ts"));
        assert!(is_test_file("ts", "src/__tests__/x.ts"));
        assert!(is_test_file("ts", "src/a.spec.tsx"));
        assert!(!is_test_file("ts", "src/a.ts"));
        assert!(!is_test_file("ts", "src/contest/a.ts"));
        assert!(is_test_file("rust", "crates/x/tests/it.rs"));
        assert!(is_test_file("rust", "src/tests.rs"));
        assert!(is_test_file("rust", "src/a_test.rs"));
        assert!(!is_test_file("rust", "src/a.rs"));
    }
}

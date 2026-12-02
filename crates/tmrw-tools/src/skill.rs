//! The `Skill` tool: the model loads a skill of the `skills` folders of `.tmrw`, `.agents` and
//! `.claude` by name, and gets the instructions of its `SKILL.md`.

use std::path::{Path, PathBuf};

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::task::{Field, parse_header};
use crate::{Tool, parse_input};

/// Claude Code cuts the listing of a skill (`description` and `when_to_use`) at this length.
const MAX_LISTING_CHARS: usize = 1_536;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDef {
    pub name: String,
    pub description: String,
    /// The folder of the skill: the instructions refer to the files next to `SKILL.md`.
    pub dir: PathBuf,
    /// `disable-model-invocation: true`: only the user runs it.
    pub user_only: bool,
    /// The `hooks` of the frontmatter, as JSON: they run once the skill is invoked.
    pub hooks: Option<serde_json::Value>,
}

/// The directories that hold skills, agents, commands and hooks (ADR 0019): `.tmrw`, `.agents` and
/// `.claude` in the project, and the same three for the user (`~/.config/tmrw`, `~/.agents`,
/// `~/.claude`). On a name that two of them hold, the project wins over the user, and in each of
/// the two `.tmrw` wins over `.agents`, which wins over `.claude`.
#[derive(Debug, Clone, Default)]
pub struct ExtensionRoots {
    /// The least specific first: the order in which a later one replaces an earlier one.
    roots: Vec<PathBuf>,
}

impl ExtensionRoots {
    /// `user` holds the user's directories, the one that wins first.
    pub fn new(cwd: &Path, user: &[PathBuf]) -> Self {
        let project = [".tmrw", ".agents", ".claude"].map(|name| cwd.join(name));
        Self {
            roots: user
                .iter()
                .rev()
                .chain(project.iter().rev())
                .cloned()
                .collect(),
        }
    }

    /// The `kind` folder (`skills`, `agents`) of each root, the least specific first.
    pub(crate) fn dirs(&self, kind: &str) -> impl Iterator<Item = PathBuf> + '_ {
        let kind = kind.to_owned();
        self.roots.iter().map(move |root| root.join(&kind))
    }
}

/// The skills of the `skills` folder of each root, by name. One that a more specific root holds
/// replaces the other of the same name.
pub fn load_skills(roots: &ExtensionRoots) -> Vec<SkillDef> {
    let mut skills = Vec::<SkillDef>::new();
    for skill in roots.dirs("skills").flat_map(|dir| read_skills(&dir)) {
        match skills.iter_mut().find(|known| known.name == skill.name) {
            Some(known) => *known = skill,
            None => skills.push(skill),
        }
    }
    // The listing is part of the tool description: the same order from one run to the next.
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

fn read_skills(root: &Path) -> Vec<SkillDef> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    dirs.sort();
    dirs.into_iter()
        .filter_map(|dir| {
            let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
            let folder = dir.file_name()?.to_string_lossy().into_owned();
            Some(parse_skill(&text, &folder, dir))
        })
        .collect()
}

fn parse_skill(text: &str, folder: &str, dir: PathBuf) -> SkillDef {
    let (header, body) = split(text);
    let fields = parse_header(&header);
    let text_of = |key: &str| match fields.get(key) {
        Some(Field::Text(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        _ => None,
    };
    let description = [text_of("description"), text_of("when_to_use")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let description = match description.is_empty() {
        // Without a description, Claude Code uses the first line of the content.
        true => body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .to_string(),
        false => description,
    };
    SkillDef {
        name: text_of("name").unwrap_or_else(|| folder.to_string()),
        description: description.chars().take(MAX_LISTING_CHARS).collect(),
        dir,
        user_only: text_of("disable-model-invocation")
            .is_some_and(|value| matches!(value.as_str(), "true" | "yes" | "on" | "1")),
        hooks: crate::yaml::nested(&header, "hooks"),
    }
}

/// The frontmatter lines and the body. A file whose first line is not `---` is all body.
fn split(text: &str) -> (Vec<&str>, String) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return (Vec::new(), text.to_string());
    }
    let mut header = Vec::new();
    for line in lines.by_ref() {
        if line.trim_end() == "---" {
            return (header, lines.collect::<Vec<_>>().join("\n"));
        }
        header.push(line);
    }
    // Never closed: Claude Code treats the file as content.
    (Vec::new(), text.to_string())
}

pub struct Skill {
    skills: Vec<SkillDef>,
}

impl Skill {
    /// Only what the model may invoke is listed and loaded.
    pub fn new(skills: Vec<SkillDef>) -> Self {
        Self {
            skills: skills
                .into_iter()
                .filter(|skill| !skill.user_only)
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}

#[derive(Deserialize)]
struct Input {
    skill: String,
    args: Option<String>,
}

impl Tool for Skill {
    fn spec(&self) -> ToolSpec {
        let listing = self
            .skills
            .iter()
            .map(|skill| format!("- {}: {}", skill.name, skill.description))
            .collect::<Vec<_>>()
            .join("\n");
        ToolSpec {
            defer_loading: false,
            name: "Skill".into(),
            description: format!(
                "Loads a skill: specialised instructions for a kind of task. When the request \
                 matches one of the skills below, call this tool with its name before doing \
                 the work, then follow what it returns. Do not call it for a skill already \
                 loaded in this conversation.\n\nAvailable skills:\n{listing}"
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "skill": {
                        "type": "string",
                        "description": "The skill name. E.g., \"commit\", \"review-pr\", or \"pdf\""
                    },
                    "args": {
                        "type": "string",
                        "description": "Optional arguments for the skill"
                    }
                },
                "required": ["skill"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Skill", input)?;
            let name = input.skill.trim().trim_start_matches('/');
            let skill = self
                .skills
                .iter()
                .find(|skill| skill.name == name)
                .ok_or_else(|| {
                    format!(
                        "Unknown skill: {name}. Available skills: {}.",
                        self.skills
                            .iter()
                            .map(|skill| skill.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?;
            // Read at each call: a skill edited during the session applies at once.
            let text = tokio::fs::read_to_string(skill.dir.join("SKILL.md"))
                .await
                .map_err(|err| format!("Cannot read the skill {name}: {err}"))?;
            let body = split(&text).1;
            let body = body.trim();
            let args = input
                .args
                .as_deref()
                .map(str::trim)
                .filter(|a| !a.is_empty());
            let body = match args {
                Some(args) if body.contains("$ARGUMENTS") => body.replace("$ARGUMENTS", args),
                Some(args) => format!("{body}\n\nARGUMENTS: {args}"),
                None => body.replace("$ARGUMENTS", ""),
            };
            Ok(format!(
                "Launching skill: {name}\n\nBase directory for this skill: {}\n\n{body}",
                skill.dir.display()
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, folder: &str, text: &str) {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), text).unwrap();
    }

    #[test]
    fn skills_come_from_the_user_and_the_project_with_the_project_first_on_a_clash() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let user = home.path().join("skills");
        let local = project.path().join(".claude/skills");
        write(
            &user,
            "pdf",
            "---\nname: pdf\ndescription: Read PDFs\n---\nUser pdf.\n",
        );
        write(
            &user,
            "zeta",
            "---\ndescription: Last one\nwhen_to_use: When asked\n---\nZ\n",
        );
        write(
            &local,
            "pdf",
            "---\ndescription: Project PDFs\n---\nProject pdf.\n",
        );
        write(&local, "plain", "# Title\n\nNo frontmatter here.\n");
        write(
            &local,
            "secret",
            "---\ndisable-model-invocation: true\n---\nOnly the user.\n",
        );
        std::fs::write(local.join("not-a-skill"), "x").unwrap();

        let skills = load_skills(&ExtensionRoots::new(
            project.path(),
            &[home.path().to_path_buf()],
        ));

        let names = skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names, ["pdf", "plain", "secret", "zeta"]);
        assert_eq!(skills[0].description, "Project PDFs");
        assert_eq!(skills[1].description, "# Title");
        assert_eq!(skills[3].description, "Last one When asked");
        let tool = Skill::new(skills);
        let description = tool.spec().description;
        assert!(description.contains("- pdf: Project PDFs"), "{description}");
        assert!(!description.contains("secret"), "{description}");
    }

    #[test]
    fn on_a_clash_tmrw_wins_over_agents_which_wins_over_claude_and_the_project_over_the_user() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let skill = |root: &Path, name: &str, description: &str| {
            write(
                &root.join("skills"),
                name,
                &format!("---\ndescription: {description}\n---\nbody\n"),
            );
        };
        let user = [
            home.path().join("tmrw"),
            home.path().join("agents"),
            home.path().join("claude"),
        ];
        for root in &user {
            skill(
                root,
                "all-user",
                &root.file_name().unwrap().to_string_lossy(),
            );
        }
        skill(&user[2], "only-claude", "user claude");
        skill(&user[1], "only-agents", "user agents");
        skill(&user[2], "both", "user claude");
        let at = |name: &str| project.path().join(name);
        skill(&at(".claude"), "layered", "project claude");
        skill(&at(".agents"), "layered", "project agents");
        skill(&at(".claude"), "layered-two", "project claude");
        skill(&at(".tmrw"), "layered-two", "project tmrw");
        skill(&at(".agents"), "both", "project agents");
        skill(&at(".claude"), "all-user", "project claude");
        skill(&at(".tmrw"), "all-three", "project tmrw");
        skill(&at(".agents"), "all-three", "project agents");
        skill(&at(".claude"), "all-three", "project claude");

        let skills = load_skills(&ExtensionRoots::new(project.path(), &user));

        let description = |name: &str| {
            skills
                .iter()
                .find(|skill| skill.name == name)
                .unwrap_or_else(|| panic!("{name} is loaded"))
                .description
                .clone()
        };
        assert_eq!(description("layered"), "project agents");
        assert_eq!(description("layered-two"), "project tmrw");
        assert_eq!(description("all-three"), "project tmrw");
        assert_eq!(description("both"), "project agents");
        assert_eq!(description("all-user"), "project claude");
        assert_eq!(description("only-claude"), "user claude");
        assert_eq!(description("only-agents"), "user agents");

        // Without the project, the user's three folders settle among themselves.
        let user_only = load_skills(&ExtensionRoots::new(Path::new("/nonexistent"), &user));
        let winner = user_only.iter().find(|s| s.name == "all-user").unwrap();
        assert_eq!(winner.description, "tmrw");
    }

    #[tokio::test]
    async fn a_call_returns_the_instructions_with_the_arguments() {
        let project = tempfile::tempdir().unwrap();
        let local = project.path().join(".claude/skills");
        write(
            &local,
            "fix",
            "---\ndescription: Fix an issue\n---\nFix issue $ARGUMENTS now.\n",
        );
        write(&local, "plain", "---\ndescription: Plain\n---\nDo it.\n");
        write(
            &local,
            "secret",
            "---\ndisable-model-invocation: true\n---\nHidden.\n",
        );
        let tool = Skill::new(load_skills(&ExtensionRoots::new(project.path(), &[])));

        let fix = tool
            .call(json!({ "skill": "/fix", "args": "42" }))
            .await
            .unwrap();
        let plain = tool
            .call(json!({ "skill": "plain", "args": "x y" }))
            .await
            .unwrap();
        let unknown = tool.call(json!({ "skill": "nope" })).await.unwrap_err();
        let hidden = tool.call(json!({ "skill": "secret" })).await.unwrap_err();

        assert!(fix.starts_with("Launching skill: fix\n"), "{fix}");
        assert!(fix.contains(&format!(
            "Base directory for this skill: {}",
            local.join("fix").display()
        )));
        assert!(fix.ends_with("Fix issue 42 now."), "{fix}");
        assert!(plain.ends_with("Do it.\n\nARGUMENTS: x y"), "{plain}");
        assert!(
            unknown.contains("Available skills: fix, plain."),
            "{unknown}"
        );
        assert!(hidden.starts_with("Unknown skill: secret"), "{hidden}");
        assert!(!tool.is_empty());
    }
}

//! The skills that ship in the binary (source `bundled`), as Claude Code 2.1.330 ships its own:
//! their files are written once per version under a folder of the user's, then read as any skill
//! is, below every other root. `disableBundledSkills` or `CLAUDE_CODE_DISABLE_BUNDLED_SKILLS`
//! remove them.

use std::path::{Path, PathBuf};

/// Claude Code's reason, after `Skill <name> is disabled for model invocation`, when a bundled
/// skill is turned off with every other one.
pub const KILL_SWITCH: &str =
    "by the disableBundledSkills setting or CLAUDE_CODE_DISABLE_BUNDLED_SKILLS env var";

const RUN_EXAMPLES: [(&str, &str); 6] = [
    (
        "examples/cli.md",
        include_str!("bundled/run/examples/cli.md"),
    ),
    (
        "examples/electron.md",
        include_str!("bundled/run/examples/electron.md"),
    ),
    (
        "examples/library.md",
        include_str!("bundled/run/examples/library.md"),
    ),
    (
        "examples/playwright.md",
        include_str!("bundled/run/examples/playwright.md"),
    ),
    (
        "examples/server.md",
        include_str!("bundled/run/examples/server.md"),
    ),
    (
        "examples/tui.md",
        include_str!("bundled/run/examples/tui.md"),
    ),
];

const VERIFY_EXAMPLES: [(&str, &str); 2] = [
    (
        "examples/cli.md",
        include_str!("bundled/verify/examples/cli.md"),
    ),
    (
        "examples/server.md",
        include_str!("bundled/verify/examples/server.md"),
    ),
];

const DATAVIZ_FILES: [(&str, &str); 9] = [
    (
        "references/anti-patterns.md",
        include_str!("bundled/dataviz/references/anti-patterns.md"),
    ),
    (
        "references/choosing-a-form.md",
        include_str!("bundled/dataviz/references/choosing-a-form.md"),
    ),
    (
        "references/components.md",
        include_str!("bundled/dataviz/references/components.md"),
    ),
    (
        "references/marks-and-anatomy.md",
        include_str!("bundled/dataviz/references/marks-and-anatomy.md"),
    ),
    (
        "references/color-formula.md",
        include_str!("bundled/dataviz/references/color-formula.md"),
    ),
    (
        "references/interaction.md",
        include_str!("bundled/dataviz/references/interaction.md"),
    ),
    (
        "references/palette.md",
        include_str!("bundled/dataviz/references/palette.md"),
    ),
    (
        "scripts/validate_palette.js",
        include_str!("bundled/dataviz/scripts/validate_palette.js"),
    ),
    (
        "scripts/validate_palette.py",
        include_str!("bundled/dataviz/scripts/validate_palette.py"),
    ),
];

/// A bundled skill: its name, its `SKILL.md`, and the files beside it.
type Bundled = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

/// Each bundled skill.
const SKILLS: [Bundled; 17] = [
    (
        "code-review",
        include_str!("bundled/code-review/SKILL.md"),
        &[],
    ),
    (
        "auto-mode-setup",
        include_str!("bundled/auto-mode-setup/SKILL.md"),
        &[],
    ),
    ("batch", include_str!("bundled/batch/SKILL.md"), &[]),
    (
        "deep-research",
        include_str!("bundled/deep-research/SKILL.md"),
        &[],
    ),
    (
        "workflow-authoring",
        include_str!("bundled/workflow-authoring/SKILL.md"),
        &[],
    ),
    ("loop", include_str!("bundled/loop/SKILL.md"), &[]),
    ("simplify", include_str!("bundled/simplify/SKILL.md"), &[]),
    ("steward", include_str!("bundled/steward/SKILL.md"), &[]),
    ("ship", include_str!("bundled/ship/SKILL.md"), &[]),
    (
        "security-review",
        include_str!("bundled/security-review/SKILL.md"),
        &[],
    ),
    (
        "verify",
        include_str!("bundled/verify/SKILL.md"),
        &VERIFY_EXAMPLES,
    ),
    (
        "dataviz",
        include_str!("bundled/dataviz/SKILL.md"),
        &DATAVIZ_FILES,
    ),
    (
        "update-config",
        include_str!("bundled/update-config/SKILL.md"),
        &[],
    ),
    (
        "plugin-authoring",
        include_str!("bundled/plugin-authoring/SKILL.md"),
        &[],
    ),
    (
        "keybindings-help",
        include_str!("bundled/keybindings-help/SKILL.md"),
        &[],
    ),
    ("run", include_str!("bundled/run/SKILL.md"), &RUN_EXAMPLES),
    (
        "run-skill-generator",
        include_str!("bundled/run-skill-generator/SKILL.md"),
        &[
            (
                "template.md",
                include_str!("bundled/run-skill-generator/template.md"),
            ),
            RUN_EXAMPLES[0],
            RUN_EXAMPLES[1],
            RUN_EXAMPLES[2],
            RUN_EXAMPLES[3],
            RUN_EXAMPLES[4],
            RUN_EXAMPLES[5],
        ],
    ),
];

/// Whether `name` is a bundled skill.
pub fn is_bundled(name: &str) -> bool {
    SKILLS.iter().any(|(bundled, _, _)| *bundled == name)
}

/// Whether the settings (`disableBundledSkills`) or the variable turn the bundled skills off.
pub fn disabled(setting: bool, variable: Option<&str>) -> bool {
    setting
        || variable.is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

/// Writes the bundled skills under `dir`, in a folder of this version, unless they are there
/// already, and gives the folder that holds them.
///
/// # Errors
/// What stopped a file from being written.
pub fn materialize(dir: &Path) -> std::io::Result<PathBuf> {
    let root = dir.join(env!("CARGO_PKG_VERSION"));
    for (name, skill, files) in SKILLS {
        let folder = root.join(name);
        let all = std::iter::once(("SKILL.md", skill)).chain(files.iter().copied());
        for (path, text) in all {
            let file = folder.join(path);
            if std::fs::read_to_string(&file).is_ok_and(|found| found == text) {
                continue;
            }
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&file, text)?;
        }
    }
    Ok(root)
}

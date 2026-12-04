//! The output styles of Claude Code 2.1.330: the built-in ones, word for word, and the Markdown
//! files of `~/.claude/output-styles`, of the `.claude/output-styles` of the project and of the
//! plugins. A style reaches the model as Claude Code sends it, after a prompt and never in the
//! system prompt: its instructions when it changes, then a line after each step. The prefix of
//! the cache stays the same from one turn to the next.

use std::path::{Path, PathBuf};

use crate::instructions::{frontmatter, unquote};

/// The name of the style of no style, which the setting falls back to.
pub const DEFAULT_STYLE: &str = "default";

/// What the model is told when the style goes back to the default.
const RESET: &str = "The output style was reset to the default. Respond in your usual style.";

/// What the line after each step says when the style has no reminder of its own.
const FOLLOW: &str = "Remember to follow the specific guidelines for this style.";

/// Where a style comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    BuiltIn,
    /// A plugin's: it may force itself over the setting.
    Plugin {
        forced: bool,
    },
    Custom,
}

/// A style the session can take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputStyle {
    name: String,
    description: String,
    prompt: String,
    origin: Origin,
    /// What the line after each step says.
    reminder: Option<&'static str>,
    /// What it says instead while the only work left is a background task or a monitor.
    waiting: Option<&'static str>,
}

impl OutputStyle {
    fn builtin(
        name: &str,
        description: &str,
        prompt: &str,
        reminder: Option<&'static str>,
    ) -> Self {
        Self {
            name: name.to_owned(),
            description: description.to_owned(),
            prompt: prompt.to_owned(),
            origin: Origin::BuiltIn,
            reminder,
            waiting: None,
        }
    }

    #[must_use]
    fn waiting(mut self, reminder: &'static str) -> Self {
        self.waiting = Some(reminder);
        self
    }

    /// The style of the Markdown file `path`, as Claude Code reads it: the name of its
    /// frontmatter or of the file, the description of its frontmatter or its first line.
    /// `plugin` names the plugin that brings it.
    fn read(path: &Path, plugin: Option<&str>) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let (header, body) = frontmatter(text);
        let field = |key: &str| {
            header?.lines().find_map(|line| {
                let value = line.strip_prefix(key)?.strip_prefix(':')?;
                Some(unquote(value.trim()).to_owned())
            })
        };
        let file = path.file_stem()?.to_string_lossy().into_owned();
        let own = field("name").filter(|name| !name.is_empty());
        let name = match plugin {
            Some(plugin) => format!("{plugin}:{}", own.unwrap_or(file.clone())),
            None => own.unwrap_or(file.clone()),
        };
        let fallback = match plugin {
            Some(plugin) => format!("Output style from {plugin} plugin"),
            None => format!("Custom {file} output style"),
        };
        let description = field("description")
            .filter(|description| !description.is_empty())
            .unwrap_or_else(|| first_line(body).unwrap_or(fallback));
        let origin = match plugin {
            Some(_) => Origin::Plugin {
                forced: field("force-for-plugin").as_deref().is_some_and(truthy),
            },
            None => Origin::Custom,
        };
        Some(Self {
            name,
            description,
            prompt: body.trim().to_owned(),
            origin,
            reminder: None,
            waiting: None,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// What tells the model the style.
    fn instructions(&self) -> String {
        format!("# Output Style: {}\n{}", escape(&self.name), self.prompt)
    }

    /// What follows each step while the style is on; `waiting` while a task of the
    /// conversation runs in the background.
    fn active(&self, waiting: bool) -> String {
        let reminder = match self.waiting {
            Some(reminder) if waiting => reminder,
            _ => self.reminder.unwrap_or(FOLLOW),
        };
        format!("{} output style is active. {reminder}", escape(&self.name))
    }
}

/// The first line of `body` that is not empty, a heading's text without its marks, cut at 100
/// characters as Claude Code cuts a description.
fn first_line(body: &str) -> Option<String> {
    let line = body.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line = line
        .strip_prefix('#')
        .map(|rest| rest.trim_start_matches('#'))
        .filter(|rest| rest.starts_with(char::is_whitespace) && !rest.trim().is_empty())
        .map_or(line, str::trim);
    Some(match line.chars().count() > 100 {
        true => format!("{}...", line.chars().take(97).collect::<String>()),
        false => line.to_owned(),
    })
}

fn truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "true" | "yes" | "1" | "on"
    )
}

/// A name as Claude Code writes it into what the model reads.
fn escape(name: &str) -> String {
    name.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The folders and files of the styles of a plugin.
#[derive(Debug, Clone)]
pub struct PluginStyles {
    /// The name its styles are prefixed with.
    plugin: String,
    /// Its `output-styles` folder and the folders or `.md` files its manifest names.
    paths: Vec<PathBuf>,
}

impl PluginStyles {
    /// The styles of the plugin `plugin` at `paths`; `None` when there is no path.
    pub fn new(plugin: &str, paths: Vec<PathBuf>) -> Option<Self> {
        (!paths.is_empty()).then(|| Self {
            plugin: plugin.to_owned(),
            paths,
        })
    }
}

/// Where the custom styles are.
#[derive(Debug, Clone, Default)]
pub struct StyleFolders {
    /// `~/.claude/output-styles`.
    user: Option<PathBuf>,
    /// The `.claude/output-styles` of the project, the outermost first.
    project: Vec<PathBuf>,
    plugins: Vec<PluginStyles>,
}

impl StyleFolders {
    /// The folders of the user's `config_dir` (`~/.claude`), of each folder from the project
    /// `root` down to `cwd`, and of the `plugins`.
    pub fn new(
        config_dir: Option<&Path>,
        root: &Path,
        cwd: &Path,
        plugins: Vec<PluginStyles>,
    ) -> Self {
        let mut project = cwd
            .ancestors()
            .take_while(|dir| dir.starts_with(root))
            .map(|dir| dir.join(".claude").join("output-styles"))
            .collect::<Vec<_>>();
        project.reverse();
        Self {
            user: config_dir.map(|dir| dir.join("output-styles")),
            project,
            plugins,
        }
    }
}

/// The styles a session can take, in the order Claude Code lists them: the built-in ones, then
/// those of the plugins, of the user and of the project; a style takes the place of an earlier
/// one of its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputStyles {
    styles: Vec<OutputStyle>,
}

impl Default for OutputStyles {
    fn default() -> Self {
        Self::builtin()
    }
}

impl OutputStyles {
    /// The styles of Claude Code 2.1.330.
    pub fn builtin() -> Self {
        Self {
            styles: vec![
                OutputStyle::builtin(
                    "Proactive",
                    "Claude executes immediately, minimizes interruptions, and prefers action \
                     over planning",
                    include_str!("output_style/proactive.md"),
                    Some(
                        "Execute autonomously, minimize interruptions, prefer action over planning.",
                    ),
                )
                .waiting(
                    "Execute autonomously and minimize interruptions. If the only work left is \
                     waiting for a background task or monitor you started, end your turn now: you \
                     will be notified when it finishes or fires. Do not poll, sleep, or re-read its \
                     output while you wait.",
                ),
                OutputStyle::builtin(
                    "Concise",
                    "Claude responds tersely, leading with results and skipping preamble and \
                     narration",
                    include_str!("output_style/concise.md"),
                    Some(
                        "Be concise: lead with the result, skip preamble and narration, keep only \
                         what the user needs.",
                    ),
                ),
                OutputStyle::builtin(
                    "Explanatory",
                    "Claude explains its implementation choices and codebase patterns",
                    include_str!("output_style/explanatory.md"),
                    None,
                ),
                OutputStyle::builtin(
                    "Learning",
                    "Claude pauses and asks you to write small pieces of code for hands-on \
                     practice",
                    include_str!("output_style/learning.md"),
                    None,
                ),
            ],
        }
    }

    /// The built-in styles and those of `folders`. A file that cannot be read is skipped.
    pub fn load(folders: &StyleFolders) -> Self {
        let mut styles = Self::builtin();
        for plugin in &folders.plugins {
            for path in &plugin.paths {
                for file in markdown_files(path) {
                    styles.add(OutputStyle::read(&file, Some(&plugin.plugin)));
                }
            }
        }
        for dir in folders.user.iter().chain(&folders.project) {
            for file in markdown_files(dir) {
                styles.add(OutputStyle::read(&file, None));
            }
        }
        styles
    }

    fn add(&mut self, style: Option<OutputStyle>) {
        let Some(style) = style else { return };
        match self
            .styles
            .iter_mut()
            .find(|known| known.name == style.name)
        {
            Some(known) => *known = style,
            None => self.styles.push(style),
        }
    }

    /// The names a person may choose, `default` first.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(DEFAULT_STYLE).chain(self.styles.iter().map(OutputStyle::name))
    }

    /// The name of the style `typed` names, whatever its case.
    pub fn named(&self, typed: &str) -> Option<&str> {
        self.names().find(|name| name.eq_ignore_ascii_case(typed))
    }

    /// The style the setting `chosen` puts in force: the first plugin style that forces itself,
    /// else the style of that exact name; `default` is none.
    pub fn in_force(&self, chosen: &str) -> Option<&OutputStyle> {
        self.styles
            .iter()
            .find(|style| style.origin == Origin::Plugin { forced: true })
            .or_else(|| self.styles.iter().find(|style| style.name == chosen))
    }

    /// Each name and its description, as `/output-style` lists them.
    pub fn described(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        std::iter::once((DEFAULT_STYLE, None)).chain(
            self.styles
                .iter()
                .map(|style| (style.name(), Some(style.description.as_str()))),
        )
    }
}

/// The `.md` files under `path`, sorted, or `path` itself when it is one.
fn markdown_files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return match path.extension().is_some_and(|ext| ext == "md") {
            true => vec![path.to_path_buf()],
            false => Vec::new(),
        };
    }
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(path) else {
        return found;
    };
    let mut entries = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            found.extend(markdown_files(&entry));
        } else if entry.extension().is_some_and(|ext| ext == "md") {
            found.push(entry);
        }
    }
    found
}

/// What the conversation last told the model of the style.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Told {
    /// Nothing yet.
    Nothing,
    /// The default: no style, or the reset.
    Default,
    /// A style: its name as written and its prompt.
    Style { name: String, prompt: String },
}

/// What a conversation tells the model of its output style, as Claude Code tells it: the
/// instructions of a style that differs from the one told last (the reset to the default
/// included), then, while a style is on, the line of that style after each step.
#[derive(Debug, Clone)]
pub struct StyleTeller {
    told: Told,
}

impl StyleTeller {
    /// A teller that takes up from what the past of the conversation told, `notices` in order.
    pub fn new<'a>(notices: impl IntoIterator<Item = &'a str>) -> Self {
        let mut teller = Self {
            told: Told::Nothing,
        };
        for notice in notices {
            if let Some(told) = recalled(notice) {
                teller.told = told;
            }
        }
        teller
    }

    /// What to tell after a step, with the setting `chosen` and the `styles`; the parts in order.
    /// `waiting`: a background task or a monitor of the conversation runs.
    pub fn tell(&mut self, styles: &OutputStyles, chosen: &str, waiting: bool) -> Vec<String> {
        let style = styles.in_force(chosen);
        let mut parts = Vec::new();
        let now = match style {
            Some(style) => Some(Told::Style {
                name: escape(&style.name),
                prompt: style.prompt.clone(),
            }),
            // A style the setting names but nobody brings changes nothing.
            None if chosen != DEFAULT_STYLE => None,
            None => Some(Told::Default),
        };
        if let Some(now) = now
            && now != self.told
            && !(self.told == Told::Nothing && now == Told::Default)
        {
            parts.push(match style {
                Some(style) => style.instructions(),
                None => RESET.to_owned(),
            });
            self.told = now;
        }
        if chosen != DEFAULT_STYLE
            && let Some(style) = style
        {
            parts.push(style.active(waiting));
        }
        parts
    }
}

/// What `notice` last told of the style, if anything: the parts of one reminder are joined by
/// blank lines, and the line after a step follows the instructions.
fn recalled(notice: &str) -> Option<Told> {
    const HEADER: &str = "# Output Style: ";
    let header = std::iter::once(0)
        .chain(notice.match_indices("\n\n").map(|(at, _)| at + 2))
        .filter(|at| notice[*at..].starts_with(HEADER))
        .last();
    let reset = notice.rfind(RESET);
    match (header, reset) {
        (Some(at), _) if reset.is_none_or(|reset| reset < at) => {
            let text = &notice[at + HEADER.len()..];
            let (name, prompt) = text.split_once('\n').unwrap_or((text, ""));
            let end = prompt
                .rfind(&format!("\n\n{name} output style is active. "))
                .unwrap_or(prompt.len());
            Some(Told::Style {
                name: name.to_owned(),
                prompt: prompt[..end].to_owned(),
            })
        }
        (_, Some(_)) => Some(Told::Default),
        (_, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn the_builtin_styles_are_claude_code_s_in_its_order() {
        let styles = OutputStyles::builtin();
        assert_eq!(
            styles.names().collect::<Vec<_>>(),
            ["default", "Proactive", "Concise", "Explanatory", "Learning"]
        );
        let explanatory = styles.in_force("Explanatory").unwrap();
        assert!(explanatory.prompt.starts_with(
            "You are an interactive CLI tool that helps users with software engineering tasks. \
             In addition to software engineering tasks, you should provide educational insights \
             about the codebase along the way.\n\n"
        ));
        assert!(
            explanatory
                .prompt
                .contains("\n## Insights\nIn order to encourage learning")
        );
        assert!(explanatory.prompt.contains(
            "\"`★ Insight ─────────────────────────────────────`\n[2-3 key educational points]\n"
        ));
        let learning = styles.in_force("Learning").unwrap();
        assert!(
            learning
                .prompt
                .contains("● **Learn by Doing**\n**Context:**")
        );
        assert!(
            learning
                .prompt
                .ends_with("rather than general programming concepts.")
        );
        assert!(styles.in_force("default").is_none());
        assert_eq!(styles.named("concise"), Some("Concise"));
    }

    #[test]
    fn custom_styles_come_after_the_builtin_ones_and_replace_one_of_their_name() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("home/output-styles");
        let project = dir.path().join("work/.claude/output-styles");
        let plugin = dir.path().join("plugin/output-styles");
        write(
            &user.join("terse.md"),
            "---\ndescription: \"Short answers\"\n---\nBe short.\n",
        );
        write(
            &project.join("Concise.md"),
            "# Our concise\n\nVery short.\n",
        );
        write(
            &project.join("nested/pirate.md"),
            "---\nname: Pirate\n---\n\nTalk like a pirate.",
        );
        write(
            &plugin.join("loud.md"),
            "---\nforce-for-plugin: true\n---\nLOUD.",
        );
        let styles = OutputStyles::load(&StyleFolders {
            user: Some(user),
            project: vec![project],
            plugins: PluginStyles::new("noise", vec![plugin])
                .into_iter()
                .collect(),
        });

        assert_eq!(
            styles.described().collect::<Vec<_>>(),
            [
                ("default", None),
                (
                    "Proactive",
                    Some(
                        "Claude executes immediately, minimizes interruptions, and prefers action \
                         over planning"
                    )
                ),
                ("Concise", Some("Our concise")),
                (
                    "Explanatory",
                    Some("Claude explains its implementation choices and codebase patterns")
                ),
                (
                    "Learning",
                    Some(
                        "Claude pauses and asks you to write small pieces of code for hands-on practice"
                    )
                ),
                ("noise:loud", Some("LOUD.")),
                ("terse", Some("Short answers")),
                ("Pirate", Some("Talk like a pirate.")),
            ]
        );
        // The plugin's style forces itself over the setting.
        assert_eq!(styles.in_force("terse").unwrap().name(), "noise:loud");
    }

    #[test]
    fn a_style_is_told_once_then_its_line_after_each_step_and_the_reset_when_it_goes() {
        let styles = OutputStyles::builtin();
        let mut teller = StyleTeller::new([]);
        assert!(teller.tell(&styles, "default", false).is_empty());
        let first = teller.tell(&styles, "Concise", false);
        assert_eq!(first.len(), 2);
        assert!(first[0].starts_with("# Output Style: Concise\nYou are an interactive CLI tool"));
        assert_eq!(
            first[1],
            "Concise output style is active. Be concise: lead with the result, skip preamble and \
             narration, keep only what the user needs."
        );
        assert_eq!(teller.tell(&styles, "Concise", false), [first[1].clone()]);
        assert_eq!(
            teller.tell(&styles, "Explanatory", false)[1],
            "Explanatory output style is active. Remember to follow the specific guidelines for \
             this style."
        );
        assert_eq!(teller.tell(&styles, "default", false), [RESET]);
        assert!(teller.tell(&styles, "default", false).is_empty());
        // A style nobody brings changes nothing.
        assert!(teller.tell(&styles, "Gone", false).is_empty());
        // Proactive says to wait for the notification while a background task runs.
        let proactive = teller.tell(&styles, "Proactive", true);
        assert!(
            proactive[1].ends_with("Do not poll, sleep, or re-read its output while you wait."),
            "{proactive:?}"
        );
        assert_eq!(
            teller.tell(&styles, "Proactive", false),
            [
                "Proactive output style is active. Execute autonomously, minimize interruptions, \
              prefer action over planning."
            ]
        );
    }

    #[test]
    fn a_resumed_conversation_takes_up_the_style_it_told_last() {
        let styles = OutputStyles::builtin();
        let mut first = StyleTeller::new([]);
        let told = first.tell(&styles, "Learning", false).join("\n\n");
        let notices = [
            "Plan mode is active.".to_owned(),
            format!("other\n\n{told}"),
        ];

        let mut resumed = StyleTeller::new(notices.iter().map(String::as_str));
        assert_eq!(
            resumed.tell(&styles, "Learning", false).len(),
            1,
            "only the line"
        );
        let mut reset = StyleTeller::new(notices.iter().map(String::as_str));
        assert_eq!(reset.tell(&styles, "default", false), [RESET]);
        let mut after_reset = StyleTeller::new([told.as_str(), RESET]);
        assert!(after_reset.tell(&styles, "default", false).is_empty());
    }
}

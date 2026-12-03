//! The list under the input while the user types a command (`/mo`) or a file (`@src/ma`): what
//! fits what is typed, one of them under the cursor. Tab or Enter puts it in the input.

use crate::composer::Composer;
use crate::files::FileIndex;
use crate::fuzzy::Query;
use crate::mentions;
use crate::skills::{MenuCommand, Origin};

/// Rows the list shows at most.
pub(crate) const SHOWN: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Suggestion {
    /// What the list shows: `/model`, or a path.
    pub label: String,
    /// What is said beside it.
    pub detail: String,
    /// Where a command comes from; `None` for a file.
    pub origin: Option<Origin>,
    /// What goes in the input in place of what was typed.
    insert: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Suggestions {
    items: Vec<Suggestion>,
    selected: usize,
    /// The characters before the cursor that the choice replaces.
    replaces: usize,
    /// What was typed, as the user wrote it.
    typed: String,
}

/// A command the list can offer.
pub(crate) type CommandInfo = MenuCommand;

impl Suggestions {
    /// What fits the word before the cursor: a command on the first line, a file anywhere. `None`
    /// when the cursor is not in such a word or nothing fits it.
    #[cfg(test)]
    pub fn compute(
        composer: &Composer,
        commands: &[CommandInfo],
        files: Option<&FileIndex>,
    ) -> Option<Self> {
        Self::compute_with(composer, commands, files, &[])
    }

    /// [`Self::compute`], with the MCP resources (`server:uri` and name) that `@` offers after
    /// the files.
    pub fn compute_with(
        composer: &Composer,
        commands: &[CommandInfo],
        files: Option<&FileIndex>,
        resources: &[(String, String)],
    ) -> Option<Self> {
        let (row, _) = composer.cursor();
        let before = composer.before_cursor();
        let after = composer.after_cursor();
        let ends_word = after.is_empty() || after.starts_with(char::is_whitespace);
        if row == 0
            && ends_word
            && let Some(typed) = before.strip_prefix('/')
        {
            let name = |ch: char| {
                ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '-' | '_' | ':')
            };
            return typed
                .chars()
                .all(name)
                .then(|| Self::commands(before, typed, commands))
                .flatten();
        }
        let word_start = before.rfind(char::is_whitespace).map_or(0, |at| {
            at + before[at..].chars().next().map_or(1, char::len_utf8)
        });
        let word = &before[word_start..];
        let query = word.strip_prefix('@')?;
        let query = query.strip_prefix('"').unwrap_or(query);
        if !ends_word {
            return None;
        }
        let mut items = files.map_or_else(Vec::new, |files| Self::files(query, files));
        items.extend(Self::resources(query, resources, SHOWN - items.len()));
        Self::of(items, word)
    }

    /// The MCP resources that fit `query`, best first, `limit` at most.
    fn resources(query: &str, resources: &[(String, String)], limit: usize) -> Vec<Suggestion> {
        let query = Query::new(query);
        let mut fits: Vec<(i32, &(String, String))> = resources
            .iter()
            .filter_map(|resource| {
                let score = query.score(&crate::fuzzy::lower(&resource.0))?;
                Some((score, resource))
            })
            .collect();
        fits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        fits.into_iter()
            .take(limit)
            .map(|(_, (mention, name))| Suggestion {
                insert: format!("{} ", mentions::token(mention)),
                detail: name.clone(),
                label: mention.clone(),
                origin: Some(Origin::Mcp),
            })
            .collect()
    }

    fn commands(typed: &str, name: &str, commands: &[CommandInfo]) -> Option<Self> {
        let query = Query::new(name);
        let mut fits: Vec<(i32, &CommandInfo)> = commands
            .iter()
            .filter_map(|info| query.score(&info.name).map(|score| (score, info)))
            .collect();
        fits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        let items: Vec<Suggestion> = fits
            .into_iter()
            .take(SHOWN)
            .map(|(_, info)| Suggestion {
                label: format!("/{}", info.name),
                detail: info.summary.clone(),
                origin: Some(info.origin),
                insert: format!("/{} ", info.name),
            })
            .collect();
        Self::of(items, typed)
    }

    fn files(query: &str, files: &FileIndex) -> Vec<Suggestion> {
        files
            .matching(&Query::new(query), SHOWN)
            .into_iter()
            .map(|path| Suggestion {
                insert: format!("{} ", mentions::token(&path)),
                detail: files.size(&path).unwrap_or_default(),
                label: path,
                origin: None,
            })
            .collect()
    }

    fn of(items: Vec<Suggestion>, typed: &str) -> Option<Self> {
        (!items.is_empty()).then(|| Self {
            items,
            selected: 0,
            replaces: typed.chars().count(),
            typed: typed.to_owned(),
        })
    }

    pub fn items(&self) -> &[Suggestion] {
        &self.items
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn down(&mut self) {
        self.selected = (self.selected + 1).min(self.items.len() - 1);
    }

    /// The word before the cursor already is, to the letter, the suggestion under the cursor: a
    /// command typed in full is run, not completed.
    pub fn is_typed_in_full(&self) -> bool {
        self.items[self.selected].insert.trim_end() == self.typed
    }

    /// Puts the choice in the input in place of what was typed.
    pub fn accept(&self, composer: &mut Composer) {
        let chosen = &self.items[self.selected];
        let mut text = chosen.insert.clone();
        // A space already follows the cursor: one is enough.
        if composer.after_cursor().starts_with(' ') {
            text.pop();
        }
        composer.replace_before(self.replaces, &text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, summary: &str) -> CommandInfo {
        CommandInfo {
            name: name.into(),
            summary: summary.into(),
            origin: Origin::BuiltIn,
        }
    }

    fn commands() -> Vec<CommandInfo> {
        vec![
            command("model", "choose the model"),
            command("resume", "reopen a session"),
            command("help", "list the commands"),
        ]
    }

    fn typed(text: &str) -> Composer {
        let mut composer = Composer::default();
        composer.paste(text);
        composer
    }

    fn labels(suggestions: &Suggestions) -> Vec<&str> {
        suggestions
            .items()
            .iter()
            .map(|item| item.label.as_str())
            .collect()
    }

    fn index() -> FileIndex {
        FileIndex::from_paths(["src/main.rs", "src/lib.rs", "docs/my file.md", "README.md"])
    }

    #[test]
    fn a_slash_lists_every_command_and_each_letter_narrows_the_list() {
        let all = Suggestions::compute(&typed("/"), &commands(), None).unwrap();
        assert_eq!(labels(&all), ["/model", "/resume", "/help"]);

        let narrowed = Suggestions::compute(&typed("/re"), &commands(), None).unwrap();
        assert_eq!(labels(&narrowed), ["/resume"]);
        assert_eq!(narrowed.items()[0].detail, "reopen a session");

        assert_eq!(
            Suggestions::compute(&typed("/zzz"), &commands(), None),
            None
        );
        assert_eq!(Suggestions::compute(&typed("/Mo"), &commands(), None), None);
    }

    #[test]
    fn a_command_is_only_suggested_while_its_name_is_typed_on_the_first_line() {
        assert_eq!(
            Suggestions::compute(&typed("/model x"), &commands(), None),
            None
        );
        assert_eq!(
            Suggestions::compute(&typed("a\n/mo"), &commands(), None),
            None
        );
        assert_eq!(
            Suggestions::compute(&typed("path /mo"), &commands(), None),
            None
        );
        assert_eq!(
            Suggestions::compute(&typed("/usr/bin"), &commands(), None),
            None
        );

        let mut inside = typed("/mo");
        inside.left();
        assert_eq!(
            Suggestions::compute(&inside, &commands(), None),
            None,
            "the cursor is inside the word"
        );
    }

    #[test]
    fn accepting_a_command_completes_it_and_leaves_room_for_arguments() {
        let mut composer = typed("/mo");
        let suggestions = Suggestions::compute(&composer, &commands(), None).unwrap();
        assert!(!suggestions.is_typed_in_full());

        suggestions.accept(&mut composer);

        assert_eq!(composer.text(), "/model ");
        assert_eq!(Suggestions::compute(&composer, &commands(), None), None);
        let full = Suggestions::compute(&typed("/model"), &commands(), None).unwrap();
        assert!(full.is_typed_in_full());
    }

    #[test]
    fn an_at_lists_the_files_that_fit_in_the_middle_of_a_sentence() {
        let files = index();
        let composer = typed("explain @ma");

        let suggestions = Suggestions::compute(&composer, &commands(), Some(&files)).unwrap();

        assert_eq!(labels(&suggestions)[0], "src/main.rs");
        assert_eq!(
            labels(&Suggestions::compute(&typed("@"), &commands(), Some(&files)).unwrap()).len(),
            4
        );
        assert_eq!(
            Suggestions::compute(&typed("@zzz"), &commands(), Some(&files)),
            None
        );
        assert_eq!(
            Suggestions::compute(&typed("me@ma"), &commands(), Some(&files)),
            None
        );
        assert_eq!(
            Suggestions::compute(&typed("@ma"), &commands(), None),
            None,
            "no index"
        );
    }

    #[test]
    fn accepting_a_file_puts_its_path_where_the_word_was() {
        let files = index();
        let mut composer = typed("explain @ma and more");
        for _ in 0..9 {
            composer.left();
        }
        let mut suggestions = Suggestions::compute(&composer, &commands(), Some(&files)).unwrap();
        assert!(!suggestions.is_typed_in_full());

        suggestions.accept(&mut composer);

        assert_eq!(composer.text(), "explain @src/main.rs and more");
        assert_eq!(composer.before_cursor(), "explain @src/main.rs");

        let mut quoted = typed("@my");
        suggestions = Suggestions::compute(&quoted, &commands(), Some(&files)).unwrap();
        suggestions.accept(&mut quoted);
        assert_eq!(quoted.text(), "@\"docs/my file.md\" ");
    }

    #[test]
    fn the_cursor_moves_in_the_list_and_stays_in_it() {
        let files = index();
        let mut suggestions =
            Suggestions::compute(&typed("@s"), &commands(), Some(&files)).unwrap();
        assert_eq!(suggestions.selected(), 0);

        suggestions.down();
        suggestions.down();
        suggestions.down();
        suggestions.down();
        assert_eq!(suggestions.selected(), suggestions.items().len() - 1);
        for _ in 0..10 {
            suggestions.up();
        }
        assert_eq!(suggestions.selected(), 0);
    }
}

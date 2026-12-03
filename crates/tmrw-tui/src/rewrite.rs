//! `e` on the question of an edit: the text the call proposes opens in the user's editor, and
//! what they save there is the input the call runs with ([`Answer::Edited`]).

use std::path::PathBuf;

use tempfile::TempDir;
use tmrw_core::{Answer, Proposal};

use crate::editor::Place;

/// The proposal of one question, in a file of its own while the editor has it, in a folder
/// only the user reads. The folder goes with it.
#[derive(Debug)]
pub(crate) struct Rewrite {
    id: String,
    proposal: Proposal,
    file: PathBuf,
    _folder: TempDir,
}

impl Rewrite {
    /// Writes the text `proposal` proposes, for question `id`, to a file the user's editor opens:
    /// named after the file the call writes, so that the editor knows its language.
    ///
    /// # Errors
    /// The file cannot be written.
    pub(crate) fn start(id: &str, proposal: &Proposal) -> std::io::Result<Self> {
        let name = std::path::Path::new(proposal.path())
            .file_name()
            .map_or_else(|| "proposal".into(), |name| name.to_string_lossy());
        let folder = tempfile::Builder::new().prefix("tmrw-edit-").tempdir()?;
        let file = folder.path().join(&*name);
        std::fs::write(&file, proposal.text())?;
        Ok(Self {
            id: id.to_owned(),
            proposal: proposal.clone(),
            file,
            _folder: folder,
        })
    }

    /// The file the editor opens.
    #[cfg(test)]
    pub(crate) fn file(&self) -> &std::path::Path {
        &self.file
    }

    /// Where the editor opens.
    pub(crate) fn place(&self) -> Place {
        Place::file(&self.file.to_string_lossy())
    }

    /// The question it answers.
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// What the user saved, as the answer for the core; `None` when they changed nothing. The
    /// newline an editor adds at the end of a text that had none is not theirs.
    ///
    /// # Errors
    /// The file cannot be read back.
    pub(crate) fn finish(&self) -> Result<Option<Answer>, String> {
        let mut text = std::fs::read_to_string(&self.file).map_err(|error| error.to_string())?;
        let proposed = self.proposal.text();
        if !proposed.ends_with('\n') && text.ends_with('\n') {
            text.pop();
        }
        Ok((text != proposed).then(|| Answer::Edited {
            updated_input: self.proposal.rewritten(text),
        }))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn what_the_user_saves_is_the_input_the_call_runs_with() {
        let input = json!({"file_path": "src/a.rs", "old_string": "x", "new_string": "let y = 1;"});
        let proposal = Proposal::of("Edit", &input).unwrap();
        let rewrite = Rewrite::start("perm-1", &proposal).unwrap();
        let file = rewrite.file.clone();
        assert_eq!(file.file_name().unwrap(), "a.rs");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "let y = 1;");
        assert_eq!(rewrite.finish(), Ok(None), "unchanged");

        std::fs::write(&file, "let y = 2;\n").unwrap();
        assert_eq!(
            rewrite.finish(),
            Ok(Some(Answer::Edited {
                updated_input: json!({"file_path": "src/a.rs", "old_string": "x", "new_string": "let y = 2;"})
            }))
        );
        drop(rewrite);
        assert!(!file.exists(), "the file goes with it");
    }
}

//! The cost of the block of tools a request sends (L9-4): each tool's description and input
//! schema as the request serializes them, in characters and estimated tokens. The descriptions
//! are Claude Code's word for word; this measure is what decides whether a compact version pays.

use std::path::PathBuf;
use std::sync::Arc;

use tmrw_tools::{
    AskUserQuestion, Background, Bash, Edit, FileState, Glob, Grep, NotebookEdit, Read, Repl,
    ReplTools, SendMessage, Shells, TaskStop, TodoList, TodoWrite, Tool, WebSearch, Write,
};

/// About this many characters of JSON make a token, for Claude's tokenizer on English and code.
const CHARS_PER_TOKEN: usize = 4;

/// One tool of the block.
pub struct Measured {
    pub name: String,
    pub description_chars: usize,
    pub schema_chars: usize,
}

impl Measured {
    fn of(tool: &dyn Tool) -> Self {
        let spec = tool.spec();
        Self {
            name: spec.name,
            description_chars: spec.description.chars().count(),
            schema_chars: spec.input_schema.to_string().chars().count(),
        }
    }

    fn tokens(&self) -> usize {
        (self.description_chars + self.schema_chars).div_ceil(CHARS_PER_TOKEN)
    }
}

/// The built-in tools of a main conversation that need no session to be built, in the order the
/// session lists them, then `REPL`, which Code Mode sends alone.
pub fn measure() -> Vec<Measured> {
    let cwd = PathBuf::from(".");
    let files = FileState::default();
    let background = Background::new();
    let shells = Shells::new(std::env::temp_dir());
    let tools: Vec<Box<dyn Tool>> = vec![
        Box::new(Read::new(files.clone())),
        Box::new(Grep::new(cwd.clone())),
        Box::new(Glob::new(cwd.clone())),
        Box::new(Bash::new(cwd)),
        Box::new(Edit::new(files.clone())),
        Box::new(Write::new(files.clone())),
        Box::new(TodoWrite::new(TodoList::default())),
        Box::new(AskUserQuestion::for_model("claude-opus-5-5")),
        Box::new(WebSearch::new(Vec::new())),
        Box::new(NotebookEdit::new(files)),
        Box::new(TaskStop::new(shells)),
        Box::new(SendMessage::new(Arc::clone(&background))),
        Box::new(Repl::new(ReplTools::default())),
    ];
    tools
        .iter()
        .map(|tool| Measured::of(tool.as_ref()))
        .collect()
}

/// The table `tmrw-perf tools` prints: one row a tool, then the total without `REPL`.
pub fn render(measured: &[Measured]) -> String {
    let mut out = format!(
        "{:<18} {:>12} {:>12} {:>10}\n",
        "tool", "description", "schema", "~tokens"
    );
    for tool in measured {
        out.push_str(&format!(
            "{:<18} {:>12} {:>12} {:>10}\n",
            tool.name,
            tool.description_chars,
            tool.schema_chars,
            tool.tokens()
        ));
    }
    let block: Vec<&Measured> = measured.iter().filter(|tool| tool.name != "REPL").collect();
    out.push_str(&format!(
        "{:<18} {:>12} {:>12} {:>10}\n",
        "block (no REPL)",
        block
            .iter()
            .map(|tool| tool.description_chars)
            .sum::<usize>(),
        block.iter().map(|tool| tool.schema_chars).sum::<usize>(),
        block.iter().map(|tool| tool.tokens()).sum::<usize>()
    ));
    out
}

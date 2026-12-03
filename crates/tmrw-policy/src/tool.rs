//! What the policy knows about tool names: the one table the other modules consult.

/// A tool that reads files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadTool {
    Read,
    Grep,
    Glob,
    /// `LSP`, which reads the file `filePath` names to ask its language server.
    Lsp,
}

impl ReadTool {
    /// The input fields a `Tool(param:value)` rule of this tool may match.
    fn parameters(self) -> &'static [&'static str] {
        match self {
            Self::Read => &["file_path", "offset", "limit", "pages", "allow_large"],
            Self::Grep => &[
                "pattern",
                "path",
                "glob",
                "output_mode",
                "-B",
                "-A",
                "-C",
                "context",
                "-n",
                "-i",
                "-o",
                "type",
                "head_limit",
                "offset",
                "multiline",
            ],
            Self::Glob => &["pattern", "path"],
            Self::Lsp => &["operation", "filePath", "line", "character", "query"],
        }
    }
}

/// A tool that edits files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditTool {
    Edit,
    Write,
    MultiEdit,
    ApplyPatch,
    NotebookEdit,
}

impl EditTool {
    /// The input fields a `Tool(param:value)` rule of this tool may match.
    fn parameters(self) -> &'static [&'static str] {
        match self {
            Self::Edit => &["file_path", "old_string", "new_string", "replace_all"],
            Self::Write => &["file_path", "content"],
            Self::MultiEdit => &["file_path", "edits"],
            // The patch names its files in its text: no field of it is a parameter.
            Self::ApplyPatch => &[],
            Self::NotebookEdit => &[
                "notebook_path",
                "cell_id",
                "new_source",
                "cell_type",
                "edit_mode",
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToolKind {
    /// `Bash`, and `Monitor`, whose script is a command checked as Bash's are.
    Bash,
    Read(ReadTool),
    Edit(EditTool),
    /// `WebFetch`.
    Web,
    /// `Task`, and `Agent` as Claude Code calls it since 2.1.63.
    Agent,
    Skill,
    /// A tool that only manages the session (`TodoWrite`, the task list, `TaskStop`), asks the
    /// person by itself (`EnterPlanMode`, `ExitPlanMode`, `AskUserQuestion`), or reads what the
    /// MCP servers offer, as Claude Code allows it without asking (`ListMcpResourcesTool`,
    /// `ReadMcpResourceTool`, `WaitForMcpServers`), or runs a script whose tool calls are each
    /// checked on their own (`REPL`).
    Passive,
    Mcp,
    Other,
}

impl ToolKind {
    pub(crate) fn of(name: &str) -> Self {
        match name {
            "Bash" | "Monitor" => Self::Bash,
            "Read" => Self::Read(ReadTool::Read),
            "Grep" => Self::Read(ReadTool::Grep),
            "Glob" => Self::Read(ReadTool::Glob),
            "LSP" => Self::Read(ReadTool::Lsp),
            "Edit" => Self::Edit(EditTool::Edit),
            "Write" => Self::Edit(EditTool::Write),
            "MultiEdit" => Self::Edit(EditTool::MultiEdit),
            "apply_patch" => Self::Edit(EditTool::ApplyPatch),
            "NotebookEdit" => Self::Edit(EditTool::NotebookEdit),
            "WebFetch" => Self::Web,
            "Agent" | "Task" => Self::Agent,
            "Skill" => Self::Skill,
            "TodoWrite"
            | "TaskCreate"
            | "TaskGet"
            | "TaskList"
            | "TaskUpdate"
            | "TaskStop"
            | "EnterPlanMode"
            | "ExitPlanMode"
            | "SetGoal"
            | "GetGoal"
            | "PauseGoal"
            | "AskUserQuestion"
            | "ListMcpResourcesTool"
            | "ReadMcpResourceTool"
            | "WaitForMcpServers"
            | "REPL" => Self::Passive,
            _ if name.starts_with("mcp__") => Self::Mcp,
            _ => Self::Other,
        }
    }

    /// The input fields a `Tool(param:value)` rule of a file tool may match: a specifier such as
    /// `C:/x` or `src:old` stays a path. `None` for the other tools.
    pub(crate) fn file_parameters(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Read(tool) => Some(tool.parameters()),
            Self::Edit(tool) => Some(tool.parameters()),
            _ => None,
        }
    }

    /// Claude Code accepts a path in a rule for these tools but only checks `Read` and `Edit`
    /// paths: such a rule never matches.
    pub(crate) fn ignores_path_specifier(self) -> bool {
        matches!(
            self,
            Self::Read(ReadTool::Grep | ReadTool::Glob | ReadTool::Lsp)
                | Self::Edit(
                    EditTool::Write
                        | EditTool::MultiEdit
                        | EditTool::ApplyPatch
                        | EditTool::NotebookEdit
                )
        )
    }

    /// The call needs no approval of its own: launching a subagent is free, since what it does
    /// is checked tool by tool; `TaskStop` only ends what the session started; `Skill` only
    /// loads instructions, and what a skill makes the model do is checked tool by tool.
    pub(crate) fn needs_no_approval(self) -> bool {
        matches!(self, Self::Agent | Self::Skill | Self::Passive)
    }
}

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

/// A tool that edits files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditTool {
    Edit,
    Write,
    MultiEdit,
    ApplyPatch,
    NotebookEdit,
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
    /// `ReadMcpResourceTool`, `WaitForMcpServers`).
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
            | "AskUserQuestion"
            | "ListMcpResourcesTool"
            | "ReadMcpResourceTool"
            | "WaitForMcpServers" => Self::Passive,
            _ if name.starts_with("mcp__") => Self::Mcp,
            _ => Self::Other,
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

//! Every git worktree of the harness is made and removed here: `isolation: "worktree"`,
//! `EnterWorktree`, `ExitWorktree`, `--worktree`. Git CLI only, no model.
//!
//! - [`Worktrees`]: creation and removal, through the `WorktreeCreate` and `WorktreeRemove` hooks
//!   when the settings have some, with `worktree.baseRef` and `worktree.sparsePaths`.
//! - the warm pool: permanent `pool-<n>` places under `.claude/worktrees/`, cleaned between two
//!   branches, whose ignored files (`target`, `node_modules`) stay warm.
//! - [`Overlap`]: files that two active worktrees of one repository both changed.

mod git;
mod overlap;
mod pool;
mod service;
mod settings;

pub use git::{git, repository};
pub use overlap::Overlap;
pub use pool::Slot;
pub use service::{Made, Request, WORKTREES, Worktrees};
pub use settings::{BaseRef, WorktreeSettings};

//! The warm pool of worktrees of the repository, as the core reaches it: the host owns the pool,
//! [`Command::CleanWorktrees`](crate::Command::CleanWorktrees) asks it to shrink.

use futures::future::BoxFuture;

/// The pool of worktrees of the session's repository.
pub trait WorktreePool: Send + Sync {
    /// Purges the ignored files of the free places when the pool outweighs its limit; says how
    /// many places were purged.
    fn clean(&self) -> BoxFuture<'static, usize>;
}

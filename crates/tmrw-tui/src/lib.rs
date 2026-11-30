//! The terminal client: a full-screen conversation over the core's events.
//!
//! [`App`] is the model (what is shown, what is typed), [`controller`] turns keys into
//! [`Action`]s on it, [`view`] draws it, and [`run`] joins them to the terminal and the core.
//! Only `terminal` and `run` touch the terminal; the rest is tested without one.

mod app;
mod cache;
mod composer;
mod controller;
mod conversation;
mod pager;
mod permission;
mod run;
mod slash;
mod terminal;
mod view;
mod viewport;
mod workspace;
mod wrap;

pub use app::{Action, App, Header, Hint, Update};
pub use conversation::Level;
pub use permission::{Choice, Decision, Dialog, PermissionControl};
pub use run::run;
pub use workspace::{DiffScope, Undo, Workspace};

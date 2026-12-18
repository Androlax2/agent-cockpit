#![doc = include_str!("../README.md")]

mod app;
mod attention;
mod board;
mod bug_form;
mod bug_reports;
mod feed;
mod form;
mod pane;
mod phone;
mod projects;
mod quota;
mod render;
mod task_form;
mod tasks;
mod versions;
mod workflows;

pub use app::{App, Confirm, Focus, Key, Overlay, Step};
pub use board::{Board, FeedError, ProjectGroup};
pub use bug_form::{BugField, BugForm};
pub use feed::{FeedEvent, follow_feed};
pub use form::{Field, Form, FormOutcome, Place};
pub use pane::{INPUT_GRACE, Pane, PaneOutcome, Shown, Typing};
pub use phone::PHONE_TYPING_TIMEOUT;
pub use render::{HELP, draw};
pub use workflows::{HandoffEntry, WorkflowConfirm, Workflows, WorkflowsOutcome};

/// Counts the command `step` ran in the TUI's log (decision 17): its name only, never what
/// was typed.
pub fn record_usage(step: &Step) {
    if let Some(used) = step.used {
        tracing::info!(command = used, "tui command");
    }
}

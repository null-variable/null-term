//! What the programs in a pane, such as coding agents, are doing.

pub mod diff;
mod guess;
pub mod history;
pub mod log;
mod report;
mod rules;
pub mod worktree;

pub use guess::{Guess, Sign};
pub use report::{Blocked, QUERY_REPLY, Records, Report, State, Status, is_query, parse, visible};
pub use rules::Rules;

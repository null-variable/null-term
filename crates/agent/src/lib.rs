//! What the programs in a pane, such as coding agents, are doing.

mod report;

pub use report::{Blocked, QUERY_REPLY, Records, Report, State, Status, is_query, parse, visible};

pub mod env;
pub mod fake_agent;
pub mod runner;

pub use env::{As, E2e, BUILTIN_AGENTS, CUSTOM_AGENT, SUBMIT_PROFILE};

/// Identity helper: run a CLI call as task `task` of group `group` (as if typed inside its pane).
pub fn as_task<'a>(group: &'a str, task: &'a str, parent: Option<&'a str>) -> As<'a> {
    As { group, task, parent }
}

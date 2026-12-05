//! Task registry. Tasks are compiled in for v1; the registry is the one
//! place that knows which tasks exist.

pub mod commit;
pub mod grammar;

use crate::task::Task;

/// All tasks, in the order `tinycli tasks` lists them.
pub fn all() -> Vec<Box<dyn Task>> {
    vec![Box::new(commit::CommitTask), Box::new(grammar::GrammarTask)]
}

pub fn by_name(name: &str) -> Option<Box<dyn Task>> {
    all().into_iter().find(|t| t.name() == name)
}

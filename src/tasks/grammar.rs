//! Task 2: grammar checker — STUB, not yet implemented.
//!
//! The task exists in the registry so the task boundary is exercised
//! (it must be addable without touching `server.rs`, `model.rs` or
//! `ipc.rs`), but it does no work yet. Running it says so plainly.

use crate::task::{Prepared, Task, TaskError, TaskInput};

pub struct GrammarTask;

impl Task for GrammarTask {
    fn name(&self) -> &'static str {
        "grammar"
    }

    fn description(&self) -> &'static str {
        "Check grammar of a file or piped text (not yet implemented)"
    }

    fn prepare(&self, input: &TaskInput) -> Result<Prepared, TaskError> {
        if input.file_arg.is_none() && input.stdin_text.is_none() {
            return Err(TaskError::NoInput(
                "Nothing to check. Pass a file or pipe text to stdin.".to_string(),
            ));
        }
        Err(TaskError::Other(anyhow::anyhow!(
            "the grammar task is not yet implemented"
        )))
    }

    fn confirm_label(&self) -> &str {
        "Use the corrected text?"
    }

    fn act(&self, _output: &str, _edit: bool) -> anyhow::Result<()> {
        Err(anyhow::anyhow!("the grammar task is not yet implemented"))
    }
}

//! Task 1: commit messages — a Locommit replication.
//!
//! Goal: closeness to Locommit, not optimization. Same default model,
//! same sampling (temp 1, top_k 40, top_p 0.9, 512 max tokens, 8192 ctx),
//! same truncation for oversized diffs, same fixed prompt template, same
//! trust-the-output behavior. Convention mining, graduated diff handling
//! and output validation are explicitly deferred — see tasks/commit.md.

use crate::diff;
use crate::git;
use crate::task::{GenParams, Prepared, Task, TaskError, TaskInput};

/// The prompt template. Written fresh for this project — Locommit's
/// `system2.md` is closed source. Same job: a Conventional Commits message
/// from a staged diff.
pub const PROMPT_TEMPLATE: &str = include_str!("../../prompts/commit.md");

/// The critic template: the model argues against the message it just
/// wrote. Written fresh, same as the commit template. Only used with
/// `--critic`; see `Task::critic_system`.
pub const CRITIC_TEMPLATE: &str = include_str!("../../prompts/critic.md");

pub struct CommitTask;

impl Task for CommitTask {
    fn name(&self) -> &'static str {
        "commit"
    }

    fn description(&self) -> &'static str {
        "Generate a commit message from the staged diff"
    }

    fn sampling(&self) -> GenParams {
        // Locommit's sampling, from its own eval log — not the platform
        // default. The per-task override exists exactly for this.
        GenParams {
            temperature: 1.0,
            top_k: 40,
            top_p: 0.9,
            max_tokens: 512,
            n_ctx: 8192,
        }
    }

    fn prepare(&self, input: &TaskInput) -> Result<Prepared, TaskError> {
        if !git::is_repo(&input.workdir) {
            return Err(TaskError::Other(anyhow::anyhow!(
                "not a git repository: {}",
                input.workdir.display()
            )));
        }
        let raw_diff = git::staged_diff(&input.workdir)?;
        if raw_diff.trim().is_empty() {
            return Err(TaskError::NoInput(
                "No staged changes found. Please run 'git add' first.".to_string(),
            ));
        }

        let files = git::staged_files(&input.workdir)?;
        let (added, removed) = git::count_diff_lines(&raw_diff);

        // Compact into the context window: filenames + added/removed
        // lines only, then truncate if it still doesn't fit. This is
        // Locommit's behavior — no graduated strategy in v1.
        let params = self.sampling();
        let budget_chars = diff::char_budget(params.n_ctx, params.max_tokens, PROMPT_TEMPLATE);
        let (compacted, truncated) = diff::compact(&raw_diff, budget_chars);

        let meta = serde_json::json!({
            "files_changed": files.len(),
            "lines_added": added,
            "lines_removed": removed,
            "diff_tokens": diff::approx_tokens(&compacted),
            "files": files,
        });

        Ok(Prepared {
            system: Some(PROMPT_TEMPLATE.to_string()),
            prompt: compacted.clone(),
            params,
            meta,
            truncated,
            debug_text: Some(compacted),
            prompt_template: "commit.md",
        })
    }

    fn parse(&self, raw: &str) -> String {
        // Thinking models emit a `<think>...</think>` block before the
        // answer; the commit message is what comes after it. The block
        // itself is shown by the CLI when `--reasoning` is set.
        let (_, rest) = crate::task::split_thinking(raw);
        rest.trim().to_string()
    }

    fn critic_system(&self) -> Option<&'static str> {
        Some(CRITIC_TEMPLATE)
    }

    fn confirm_label(&self) -> &str {
        "Commit with this message?"
    }

    fn act(&self, output: &str, edit: bool) -> anyhow::Result<()> {
        // `git commit -e` opens $EDITOR on the message; git handles the
        // editor itself, so there is nothing else to do here.
        git::commit(&std::env::current_dir()?, output, edit)
    }
}

//! The Task trait: the boundary between the platform and each capability.
//!
//! The server knows nothing about tasks. A task knows how to prepare a
//! prompt from its input, how to interpret the model's raw output, how to
//! present it, and what to do when the user accepts. Everything else —
//! model loading, the server, IPC, eval logging — is shared.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

/// Sampling parameters for one generation. Per-task; the platform default
/// is greedy (temperature 0) unless a task overrides it.
///
/// Floats are serialized rounded to 4 decimal places so logs and
/// `--json` output show `0.9`, not the f32 shortest repr
/// `0.8999999761581421`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct GenParams {
    #[serde(serialize_with = "round4")]
    pub temperature: f32,
    pub top_k: i32,
    #[serde(serialize_with = "round4")]
    pub top_p: f32,
    pub max_tokens: i32,
    pub n_ctx: i32,
}

fn round4<S>(v: &f32, s: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    s.serialize_f64(round4f(*v))
}

/// Round an f32 sampling param to 4 decimal places, in f64, so logs
/// and `--json` output show `0.9`, not the f32 shortest repr
/// `0.8999999761581421`. Rounding must happen in f64: rounding the f32
/// value itself keeps the f32 representation error.
pub fn round4f(v: f32) -> f64 {
    (v as f64 * 10000.0).round() / 10000.0
}

impl Default for GenParams {
    fn default() -> Self {
        Self {
            temperature: 0.0,
            top_k: 40,
            top_p: 0.9,
            max_tokens: 512,
            n_ctx: 8192,
        }
    }
}

/// What a task run starts from. Tasks pick out the fields they need.
#[derive(Debug, Clone)]
pub struct TaskInput {
    pub workdir: PathBuf,
    pub dry_run: bool,
    /// Skip the confirm prompt entirely. Only meaningful with `dry_run`:
    /// the proposal is printed and nothing is committed. Lets scripts
    /// and benchmarks drive a task without a terminal.
    pub no_confirm: bool,
    pub show_diff: bool,
    pub debug: bool,
    pub reasoning: bool,
    pub file_arg: Option<PathBuf>,
    pub stdin_text: Option<String>,
}

/// A prepared prompt, ready to send to the server.
#[derive(Debug, Clone)]
pub struct Prepared {
    /// System prompt (the task's template). Sent as the `system` message
    /// when the model has a chat template; otherwise prepended to the user
    /// text by the server.
    pub system: Option<String>,
    /// User content (e.g. the staged diff).
    pub prompt: String,
    pub params: GenParams,
    /// Task-specific metadata for the eval log (files changed, etc.).
    pub meta: serde_json::Value,
    /// True when the input was truncated to fit the context window.
    pub truncated: bool,
    /// Text to print for `--diff` (e.g. the processed diff).
    pub debug_text: Option<String>,
    /// Name of the prompt template, for the eval log.
    pub prompt_template: &'static str,
}

/// Errors a task can return from `prepare`. `NoInput` is not a failure —
/// it means there is nothing to do (e.g. no staged changes) and the CLI
/// reports it and exits 0.
#[derive(Debug)]
pub enum TaskError {
    NoInput(String),
    Other(anyhow::Error),
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaskError::NoInput(msg) => write!(f, "{msg}"),
            TaskError::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for TaskError {}

impl From<anyhow::Error> for TaskError {
    fn from(e: anyhow::Error) -> Self {
        TaskError::Other(e)
    }
}

/// Extract a leading `<think>...</think>` block (Qwen3-style thinking
/// models) from raw model output. Returns `(thinking, rest)`; when there
/// is no think block, `thinking` is `None` and `rest` is the raw text.
pub fn split_thinking(raw: &str) -> (Option<&str>, &str) {
    let trimmed = raw.trim_start();
    let Some(after_open) = trimmed.strip_prefix("<think>") else {
        return (None, raw);
    };
    match after_open.find("</think>") {
        Some(end) => (
            Some(after_open[..end].trim()),
            after_open[end + "</think>".len()..].trim_start(),
        ),
        // Unterminated think block: everything is thinking, nothing left.
        None => (Some(after_open.trim()), ""),
    }
}

pub trait Task {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn sampling(&self) -> GenParams {
        GenParams::default()
    }
    fn prepare(&self, input: &TaskInput) -> Result<Prepared, TaskError>;
    /// Turn the model's raw output into the final text. For v1 tasks this
    /// is trimming; later tasks may parse structured output here.
    fn parse(&self, raw: &str) -> String {
        raw.trim().to_string()
    }
    /// The question shown at the confirm step, e.g. "Commit with this message?"
    fn confirm_label(&self) -> &str;
    /// Carry out the accepted output. `edit` means the user asked to open
    /// it in `$EDITOR` first; tasks that support it (commit, via git) do so
    /// here, others ignore it.
    fn act(&self, output: &str, edit: bool) -> anyhow::Result<()>;
}

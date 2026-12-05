//! Staged-diff compaction, Locommit-style: filenames + added/removed
//! lines only. Context lines are dropped, then the result is truncated if
//! it still doesn't fit the context window. No graduated strategy in v1 —
//! truncation is the behavior, and it is reported, not hidden.

/// Rough token estimate for budgeting: ~4 characters per token for code
/// and prose. Conservative on purpose — underestimating is what would
/// overflow the context window.
pub fn approx_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

/// How many characters of compacted diff fit in the context window, given
/// the model's context size, the max output tokens, and the system prompt.
/// A margin is kept so the template and the generation headroom are never
/// squeezed out.
pub fn char_budget(n_ctx: i32, max_tokens: i32, system_prompt: &str) -> usize {
    let template_tokens = approx_tokens(system_prompt) as i32;
    let margin = 256;
    let diff_tokens = (n_ctx - max_tokens - template_tokens - margin).max(0);
    (diff_tokens as usize) * 4
}

/// Compact a raw `git diff --staged` into filenames + added/removed lines,
/// then truncate to `budget_chars` if needed. Returns the compacted diff
/// and whether truncation happened.
pub fn compact(raw_diff: &str, budget_chars: usize) -> (String, bool) {
    let mut out = String::new();
    for line in raw_diff.lines() {
        // Keep file headers, hunk headers, and added/removed lines.
        // Drop context lines (leading space) and the "index" line.
        if line.starts_with(' ') || line.starts_with("index ") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if out.len() > budget_chars {
        out.truncate(budget_chars);
        (out, true)
    } else {
        (out, false)
    }
}

//! Always-on eval logging: one JSON object per task turn, appended to
//! `tinycli-eval.jsonl` in the current directory (overridable with
//! `TINYCLI_EVAL_LOG`). This is how "is the small model good enough" gets
//! answered with data instead of vibes. Logging never fails a run: if the
//! log can't be written, the error is reported to stderr and dropped.

use crate::task::GenParams;
use std::io::Write;

/// Append one turn to the eval log. `task_meta` carries task-specific
/// fields (files changed, lines added/removed, …) and is merged in.
#[allow(clippy::too_many_arguments)]
pub fn log_turn(
    task: &str,
    task_meta: serde_json::Value,
    message: &str,
    accepted: bool,
    truncated: bool,
    latency_ms: u64,
    model_file: &str,
    params: &GenParams,
    prompt_template: &'static str,
) {
    let path = std::env::var("TINYCLI_EVAL_LOG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::current_dir()
                .unwrap_or_default()
                .join("tinycli-eval.jsonl")
        });

    let mut record = serde_json::json!({
        "schema": 1,
        "timestamp": rfc3339_now(),
        "task": task,
        "message": message,
        "accepted": accepted,
        "truncated": truncated,
        "latency_ms": latency_ms,
        "model_file": model_file,
        "context_size": params.n_ctx,
        "max_tokens": params.max_tokens,
        "temperature": crate::task::round4f(params.temperature),
        "top_k": params.top_k,
        "top_p": crate::task::round4f(params.top_p),
        "prompt_template": prompt_template,
    });
    if let (Some(obj), serde_json::Value::Object(meta)) = (record.as_object_mut(), task_meta) {
        for (k, v) in meta {
            obj.insert(k, v);
        }
    }

    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        Ok(mut f) => {
            if let Err(e) = writeln!(f, "{}", serde_json::to_string(&record).unwrap_or_default()) {
                eprintln!("tinycli: could not write eval log: {e}");
            }
        }
        Err(e) => eprintln!("tinycli: could not open eval log {}: {e}", path.display()),
    }
}

/// Current UTC time as RFC 3339 (`2026-12-05T17:30:07Z`). Implemented by
/// hand to avoid a date-time dependency for one timestamp.
fn rfc3339_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86_400;
    let secs_of_day = secs % 86_400;
    let (y, m, d) = civil_from_days(days as i64);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Days since 1970-01-01 → (year, month, day). Howard Hinnant's civil
/// algorithm; correct for the whole range we care about.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

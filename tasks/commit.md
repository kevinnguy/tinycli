# Task 1: Commit messages — Locommit replication

Status: v1 implemented — platform + commit task built and end-to-end tested (2026-12-05).

tinycli-only additions (not Locommit parity, added for scripting and
benchmarking): `commit --dry-run --no-confirm` prints the proposal
without asking to confirm; it requires `--dry-run` and never commits
without asking. See `bench/commit_bench.py`, which uses it.

`commit --critic` is a tinycli-only experiment, explicitly not Locommit
parity: after the first generation, the model is asked to argue against
its own message (prompt in `prompts/critic.md`); a `FLAWED` verdict
regenerates the message exactly once, with the objection as context.
The eval log records `critic_used`, `critique_verdict` (`fine` /
`flawed` / `none`), and `regenerated` for each commit turn.

## Goal

Replicate [Locommit](https://locommit.com) as closely as possible, in
Rust, on top of the tinycli platform. **The goal is closeness, not
optimization.** Where Locommit does something in a way we'd be tempted to
improve — truncating big diffs, sampling at temperature 1, trusting the
model's output — we copy it first and only revisit after using it. The
improvements sketched in earlier drafts (convention mining, graduated diff
handling, output validation with repair) are explicitly deferred, not
forgotten; they are listed under "Explicitly deferred" below so they don't
sneak back in as scope creep.

## Baseline: what Locommit does

Read 2026-12-05 from [locommit.com/readme](https://locommit.com/readme).
Locommit is closed source; this is a behavioral replication from its
published architecture doc and its demo, not a port of its code.

- **Binary:** a tiny Go binary for macOS and Linux.
- **Model:** Qwen3-0.6B-Q8_0.gguf (639 MB), downloaded from Hugging Face on
  first run into the user cache dir (`~/Library/Caches/locommit/` on
  macOS, `~/.cache/locommit/` on Linux), with a live progress bar.
- **Inference:** via `llama-go` (CGO) on llama.cpp, inside a background
  server (`locommit serve`) started implicitly on first run. The client
  sends the request over a per-user Unix socket; the server holds the model
  in memory so later runs don't reload the weights.
- **Input:** the staged diff — filenames and added/removed lines, via
  `git diff --staged` — compacted into the context window. If it's too
  large, it truncates. Locommit is meant for "smaller, frequent, and
  focused commits"; correct compaction across larger changesets is a stated
  eventual goal, not current behavior.
- **No memory or state between commit batches.** The tiny model prioritizes
  speed (recall) over precision.
- **Sampling (from Locommit's own eval log):** context 8192, max tokens
  512, temperature 1, top_k 40, top_p 0.9. Prompt template `system2.md`.
- **Confirm UX:** generate, show the message, `Commit with this message?
  [y/N]`, regenerate available. Nothing is committed without confirmation.
- **Eval logging:** every run appends one JSON object per commit turn to
  `locommit-eval.jsonl` in the current directory (overridable via
  `LOCOMMIT_EVAL_LOG`): files changed, lines added/removed, diff tokens,
  message, accepted or not, truncated or not, latency, model file, context
  size, sampling params, prompt template. An `eval.html` renders the log.
- **Flags:** `-info` (model location + server status), `--reasoning` (show
  the model's reasoning, for thinking models), `--diff` (print the
  processed diff), `--debug` (verbose llama.cpp logging).
- **Distribution:** Homebrew tap (`veekaybee/tap`), binaries from the
  `locommit-releases` repo, SHA-256 verified.

## Shared constraints (inherited from PLAN.md)

Everything in the platform plan applies unchanged:

- Server mode required — the commit task is a client of the model server,
  reached over the Unix socket. It never loads a model itself.
- Models swappable, ≤ 2 GB — but this task's default is Locommit's
  Qwen3-0.6B-Q8_0, so out-of-box behavior matches Locommit.
- First run binds the model (download → verify → cache → smoke-test).
- No network at inference time. The diff never leaves the machine.
- Always-on eval logging, tagged with the task name.
- MIT, open source from day one.

## What to copy exactly

| Behavior | Locommit | This task |
|---|---|---|
| Default model | Qwen3-0.6B-Q8_0.gguf | Same |
| Sampling | temp 1, top_k 40, top_p 0.9, max tokens 512, ctx 8192 | Same — not the platform's greedy default. This task overrides the sampling params, which is exactly what the per-task override exists for. |
| Diff input | `git diff --staged`, filenames + added/removed lines, compacted into the context window | Same |
| Oversized diff | Truncate | Same (see "Explicitly deferred" — the graduated strategy is a later change, not v1) |
| State | None between batches | Same |
| Confirm flow | Show message, `[y/N]`, regenerate available | Same, plus the platform's shared `e` (edit in `$EDITOR`) key — a small, standard addition |
| Flags | `-info`, `--reasoning`, `--diff`, `--debug` | Same |
| Eval log | One JSON object per turn in `<name>-eval.jsonl` in cwd, env var override | Same shape, file `tinycli-eval.jsonl`, env var `TINYCLI_EVAL_LOG` |
| First-run UX | Download with live progress bar before anything else | Same |

## Flow

```
git diff --staged
       │
       ▼
 compact into the context window (filenames + added/removed lines)
       │  (truncate if it still doesn't fit; record truncated=true)
       ▼
 prompt (template below) → server.generate → message
       │
       ▼
 show message + diffstat → [y] commit / [e] edit / [r] regenerate / [q] cancel
       │
       ▼
 append turn to tinycli-eval.jsonl
```

Notes on the steps:

1. **Compact, don't mine.** The prompt is a fixed template
   (`prompts/commit.md`, the equivalent of Locommit's `system2.md`). Its
   text is written fresh — Locommit's template is closed source, so it
   can't be copied; it must do the same job: "generate a Conventional
   Commits message from the staged diff." No reading of the repo's commit
   history, no convention mining in v1.
2. **Truncate, don't strategize.** If the compacted diff exceeds the 8192
   context, truncate it and set `truncated: true` in the eval log. The
   user is told it was truncated.
3. **Trust, then confirm.** The model's output is used as-is (trimmed).
   No grammar/schema constraint, no code re-validation, no repair call.
   The human confirmation is the only check — same as Locommit.
4. **Never block the commit.** If the server can't be reached or the model
   fails, report the error plainly. If the model file is missing, `init`
   is the fix. The commit itself is never held hostage by the tool.

## Crate layout (task-owned)

```
src/
  tasks/commit.rs  the Task impl: prepare / parse / present / act
  git.rs           git via shelling out to the `git` binary (not git2)
  diff.rs          staged-diff digest: filenames + added/removed lines,
                   compact, truncate
prompts/
  commit.md        prompt template, embedded in the binary
```

Everything else (`model.rs`, `server.rs`, `ipc.rs`, `ui.rs`, `eval.rs`)
is platform-owned and unchanged by this task. If building this task
requires touching those files, the platform abstraction is wrong — stop
and fix the boundary instead.

## Commands

```
tinycli commit                 # generate, confirm, commit
tinycli commit --dry-run       # show proposal, change nothing
tinycli prompt [--json]        # print the prompt template (no model call)
tinycli -info                  # model location + server status (platform flag)
tinycli commit --diff          # print the processed diff sent to the model
tinycli commit --debug         # verbose llama.cpp logging
tinycli commit --reasoning     # show the model's reasoning (thinking models only)
```

## Deliberate deviations (minimal)

| Area | Locommit | This task | Why |
|---|---|---|---|
| Language | Go + CGO (`llama-go`) | Rust + `llama-cpp-2` | Platform decision (see PLAN.md). Same behavior, different implementation. |
| Model selection | One hardcoded model | Swappable, any GGUF ≤ 2 GB; default is Locommit's model | Platform constraint. Out-of-box behavior is identical; swapping is available, not imposed. |
| Eval log name | `locommit-eval.jsonl` / `LOCOMMIT_EVAL_LOG` | `tinycli-eval.jsonl` / `TINYCLI_EVAL_LOG` | Names follow the binary. Same fields, same shape. |
| Confirm keys | `[y/N]` | `y` / `e` / `r` / `q` | Adds edit and regenerate as explicit keys; the platform's shared confirm flow. `y` still commits, anything else still aborts. |

## Explicitly deferred (not forgotten)

These were in earlier drafts and are cut for v1 of this task, because the
goal is closeness to Locommit:

- **Convention mining** — reading the last 300 commits to learn the repo's
  message style. Locommit uses a fixed template; so do we, for now.
- **Graduated diff handling** — stripping context lines, dropping
  lockfiles/generated files, growing the context window, chunked
  summarization. Locommit truncates; so do we, for now. (This is also
  Locommit's own stated eventual goal.) Design rule for when it is
  built (from the Locommit Bluesky thread, 2026-12-05): keep
  identifiers, numbers, and decisions verbatim *outside* the summary —
  they get lost after a few summarization passes.
- **Output validation + repair** — grammar/schema constraints, code
  re-validation, repair calls, deterministic fallback. Locommit trusts the
  output; so do we, for now. The eval log is what tells us whether this
  was a mistake.
- **Release / changelog command.** Not part of Locommit; not part of v1.

Each of these gets revisited only with evidence from the eval log — e.g.
a high decline rate on large diffs would justify the graduated strategy.

## Acceptance criteria (parity checklist)

- [ ] Fresh machine: `tinycli commit` with no model cached downloads
  Qwen3-0.6B-Q8_0 with a progress bar, starts the server, and produces a
  message — same first-run experience as Locommit.
- [ ] Second run in the same session does not reload the model (server
  still running, `-info` confirms).
- [ ] `git add` + `tinycli commit` on a small diff produces a Conventional
  Commits-style message and commits on `y`, aborts on anything else.
- [ ] `--dry-run` changes nothing in the repo.
- [ ] A diff larger than the context window truncates, commits with
  `truncated: true` in the eval log, and tells the user.
- [ ] `tinycli-eval.jsonl` records every turn with the same fields as
  Locommit's log (files, lines added/removed, diff tokens, message,
  accepted, truncated, latency, model file, sampling params).
- [ ] `--diff` prints the exact processed diff sent to the model.
- [ ] No network traffic at inference time (Unix socket only).
- [ ] `tinycli commit` works in a repo whose history is freeform (no
  Conventional Commits) — the message follows the fixed template, not the
  repo's history.

## Open decisions (this task)

- **Prompt template wording.** `prompts/commit.md` must be written fresh
  (Locommit's `system2.md` is closed source). Target: same job, same
  shape — Conventional Commits message from a staged diff.
- **`--reasoning` scope.** Qwen3-0.6B supports thinking; Locommit exposes
  the flag. Keep the flag, default off; decide during implementation
  whether the server needs a separate "thinking" generation path or the
  flag is a no-op for this model.

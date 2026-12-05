# tinycli — design sketch

Repo: [kevinnguy/tinycli](https://github.com/kevinnguy/tinycli) · License: MIT ·
Binary: `tinycli` (referred to as `tool` in the command examples below).

A general local-inference CLI: a small model server that holds a model in
memory, plus pluggable tasks that use it. Commit messages are the first
task (Locommit-style); a simple grammar checker is the second — the test
that the architecture is actually general, not a commit tool with a
hardcoded prompt.

The server is task-agnostic: it takes a prompt and returns text. Each task
defines its own input preparation, prompt template, output parsing,
validation, and user flow. The client sends the task's prompt over a
per-user Unix socket and gets text back, so the weights are loaded once and
reused across runs and across tasks. No network at inference time;
everything stays on the machine.

Status: sketch only — nothing built yet. Reference implementations for the
pattern: [Locommit](https://locommit.com/readme) (Go, client/server over a
Unix socket) and [Sloth](https://github.com/ishaan-jindal/sloth) (Rust,
`llama-cpp-2`, in-process inference).

## Constraints (agreed)

- **Model in the binary, pragmatic flavor.** Inference runs locally via an
  embedded llama.cpp. No Ollama, no localhost TCP server, no port.
- **Server mode is a requirement, not an optimization.** A persistent
  background server holds the model in memory; the client talks to it over
  a per-user Unix socket. First run spawns the server implicitly; later runs
  connect instead of reloading the weights. See "Server mode" below.
- **General, not single-purpose.** The server and CLI are a platform for
  small local-model tasks. Commit messages are task one; a grammar checker
  is task two, deliberately chosen to prove the abstraction. New tasks plug
  in without touching the server, the model loading, or the eval logging.
  See "General architecture: tasks" below.
- **Models swappable, ≤ 2 GB.** The cap is about RAM at inference, not
  distribution size. Any GGUF file that fits may be used; nothing in the code
  assumes a specific model.
- **First run binds the model.** The user picks a model once; the tool
  downloads it, verifies it, and caches it. Later runs just load the cached
  file, Locommit-style.
- **Don't optimize for size yet.** Start with a capable small model; shrink
  only if speed or quality demands it.

## What fits in 2 GB

| Model | Quant | Size | Notes |
|---|---|---|---|
| Qwen3-0.6B | Q8_0 | ~0.64 GB | Locommit/Sloth default; smallest rung |
| Qwen3-1.7B | Q8_0 | ~1.8 GB | Likely sweet spot to start |
| Qwen2.5-Coder-3B | Q4_K_M | ~1.9 GB | Code-tuned; worth A/B-ing |
| Qwen3-4B | Q4_K_M | ~2.4 GB | Over the cap — excluded |

Context window: default 4k–8k tokens, grow to 32k for large diffs; if a diff
still doesn't fit, summarize it in pieces and combine (see `strategy` below).

## Crate layout

```
Cargo.toml
src/
  main.rs      CLI entry: clap subcommands, wiring
  task.rs      the Task trait: every task implements this
  tasks/
    mod.rs     task registry (name → implementation)
    commit.rs  commit messages: git, diff digest, convention mining, schema
    grammar.rs grammar checker: text in, corrections out
  git.rs       all git interaction, by shelling out to `git`
  diff.rs      staged-diff digest + noise filter (commit task)
  style.rs     mine the repo's commit-message convention (commit task)
  model.rs     model resolution, first-run download/cache, generation
  server.rs    the background server: lifecycle, Unix socket, request loop
  ipc.rs       the client/server protocol (JSON over the socket)
  msg.rs       message assembly, JSON schema, conformance checks (commit task)
  strategy.rs  what to do when a diff won't fit in one context (commit task)
  ui.rs        the confirm / edit / regenerate / cancel flow
  eval.rs      always-on eval logging (JSONL turn log), per task
prompts/
  commit.md    commit prompt template, embedded in the binary
  grammar.md   grammar prompt template, embedded in the binary
```

The binary is both client and server: the subcommand decides the mode
(`tool <task>` = client, `tool serve` = server). One binary, two processes.
The server never imports anything from `tasks/` — it only knows how to
generate text from a prompt. That boundary is what makes the architecture
general: the server is a reusable inference service, the tasks are clients
of it.

This mirrors Sloth's layout, which is a good proven shape for this tool.

## Dependencies

| Crate | Role |
|---|---|
| `llama-cpp-2` (0.1.x) | Low-level Rust binding to llama.cpp. `LlamaBackend::init`, `LlamaModel::load_from_file`, `LlamaContext`, `LlamaBatch`, `LlamaSampler` chains. Gives control over sampling and grammar-constrained generation. Builds llama.cpp from source on first build — needs a C++ toolchain (`cmake`, `clang`/`gcc`). |
| `llama_cpp` (0.3.x) | Higher-level alternative (`LlamaModel` + `LlamaSession`, `StandardSampler`). Simpler API, less control. Use only if `llama-cpp-2`'s rawness gets in the way. |
| `clap` | CLI parsing, subcommands |
| `serde` / `serde_json` | Message schema + config file |
| `reqwest` (blocking, rustls) | First-run model download only — see privacy note |
| `sha2` | Verify downloaded model checksum |
| `dirs` | Cache/config dirs (`~/.cache/<tool>/models/`) |

Git via shelling out to the `git` binary (like Sloth's `git.rs`), not `git2`:
one less native library to link, and the user's git config/auth just works.

## Commands

```
tool init [--model <hf-id | path | ollama-name>]   # first-run model setup
tool serve                                        # run the server in the foreground
tool serve stop                                   # stop the background server
tool tasks                                        # list available tasks
tool commit                                       # task: propose message, confirm, commit
tool commit --dry-run                             # show proposal, change nothing
tool prompt [--json]                              # print prompt + schema + mined style, no model call
tool grammar [file]                               # task: check grammar (file, or stdin if piped)
tool grammar --diff                               # show corrections as a diff instead of full text
tool model list | tool model use <name>           # manage cached models
tool -info                                        # model location + server status, then exit
```

Keypress flow on `commit` (same as Sloth/Locommit): `y` accept and commit,
`e` open `$EDITOR` on the message, `r` regenerate, `q` cancel. Nothing is
committed without a keypress. The tool never pushes.

## First-run flow (`init`)

1. Resolve the model: a local `.gguf` path (use as-is), a Hugging Face id
   (`Qwen/Qwen3-1.7B-Q8_0.gguf`), or an Ollama model name (read from
   Ollama's local store, no server needed).
2. If downloading: stream to `~/.cache/<tool>/models/<name>.gguf`, show
   progress, enforce the 2 GB cap before and after download, verify the
   published SHA-256.
3. Record the selection in a small config file (`~/.config/<tool>/config.toml`):
   active model path, nothing else.
4. Smoke-test: load the model, generate a few tokens from a fixed prompt,
   report tokens/sec. A model that fails to load is reported, not silently
   worked around.

Swapping models later is `tool model use <other>` — the binary never changes.

## Server mode

Same shape as Locommit's client/server split, implemented in Rust instead
of Go + CGO.

- **One binary, two modes.** `tool serve` runs the server; every other
  command is a client. The server loads the active model once and keeps it
  in memory (memory-mapped weights, KV cache per request).
- **Transport:** a per-user Unix socket, e.g.
  `~/.cache/<tool>/locommit.sock` (Linux) / `~/Library/Caches/<tool>/…`
  (macOS). No TCP, no port, no network. Protocol is one JSON request /
  one JSON response per connection (`ipc.rs`): the client sends the prompt
  + generation params, the server streams back tokens and a done marker.
- **Lifecycle.** First `tool commit` with no server running spawns one
  implicitly (detached, same binary, `tool serve`), waits for the socket
  to appear, then proceeds. A lockfile next to the socket prevents two
  servers from starting at once; a stale socket from a dead server is
  detected (connect fails) and cleaned up before respawning. `tool serve
  stop` terminates it; `tool -info` reports model location + server status
  (running pid, uptime, model file).
- **One generation at a time.** The server serializes requests — a commit
  message takes ~1–2 s, so queueing is fine and it keeps the KV cache
  simple. A second concurrent client waits its turn rather than erroring.
- **Model swaps.** `tool model use <other>` stops the server if it's
  running (the loaded weights are for the old model) and the next commit
  spawns a fresh one with the new model. Never hot-swap weights under a
  live server.
- **Failure handling.** If the server can't start (model file missing or
  corrupt, socket unwritable), the client reports the concrete error and
  stops — except that a *missing model file* falls back to a deterministic
  template message instead of blocking the commit (Sloth's rule: never
  block a commit on a broken file, only on a missing one — here, a missing
  model is a setup problem, so `init` is the fix; a corrupt one is
  reported). If the server dies mid-generation, the client retries once
  with a freshly spawned server, then fails loudly.
- **Shutdown.** The server exits on SIGTERM/SIGINT and removes its socket
  and lockfile. No `pkill` required in normal use, but the command exists
  as an escape hatch and is documented.

Why a server at all, given in-process inference is simpler: the model load
is the slow part of every run (hundreds of ms to seconds for a ≤2 GB file),
and this tool is meant to run on every commit. Paying that cost once per
machine session instead of once per commit is the whole point — it's the
same reason Locommit's demo commit message is "Add model server to avoid
reloading weights per run."

## General architecture: tasks

Every user-facing capability is a **task**. The server doesn't know about
tasks; tasks know how to talk to the server. A task is a Rust trait:

```rust
trait Task {
    fn name(&self) -> &'static str;          // "commit", "grammar"
    fn prepare(&self, input: &TaskInput) -> Result<Prompt>;  // build the prompt
    fn parse(&self, raw: &str) -> Result<Output>;            // parse + validate
    fn present(&self, output: &Output) -> Action;            // show it, ask what to do
    fn act(&self, output: &Output, action: Action) -> Result<()>; // do the chosen thing
}
```

The shared pipeline every task runs through:

```
input → prepare (task-specific) → prompt → server.generate → parse (task-specific)
      → validate in code → present → act (or cancel)
```

What stays shared across tasks: model resolution and loading, the server
and its lifecycle, the IPC protocol, sampling defaults (greedy, temp 0),
eval logging (each turn tagged with the task name), and the confirm UI
primitives. What each task owns: its input source, its prompt template, its
output format and validation, and what "act" means.

### Task 1: commit messages

The Locommit-equivalent. Input is the staged diff; output is a commit
message; act is `git commit`. Full flow in "Per-commit flow" below.

### Task 2: grammar checker (the generality test)

Deliberately the second task because it's the same shape with different
edges: text in, text out, short output, low stakes, easy for a human to
judge — but no git, no schema, and the "act" is different.

- **Input:** a file path argument, or stdin when piped
  (`tool grammar essay.md`, `pbpaste | tool grammar`). Plain text only in
  v1 — no Markdown awareness, no preserving formatting beyond what the
  model returns.
- **Prompt:** "Correct the grammar, spelling, and punctuation of the
  following text. Change as little as possible; do not rewrite sentences
  for style. Return the corrected text, then a bullet list of the changes
  you made." The changes list is what makes the output checkable — a
  grammar tool that silently rewrites your sentences is untrustworthy.
- **Parse/validate in code:** the corrected text must be non-empty and
  within a sane length ratio of the input (a 10x longer "correction" is a
  hallucination, reject it). Each listed change must quote text that
  actually appears in the input — a change referencing words that aren't
  there is dropped from the list, not silently kept.
- **Present:** show the corrected text, and with `--diff` show a
  word-level diff of input vs. corrected instead. Then `y` accept
  (print the corrected text to stdout, or write it back with `--in-place`),
  `e` open `$EDITOR` on it, `r` regenerate, `q` cancel.
- **What it proves:** that a task can exist with no git involvement, a
  different input source, a different output shape, and a different "act"
  — while reusing the server, the model, the sampling, the logging, and
  the confirm flow untouched. If adding grammar touches `server.rs`,
  `model.rs`, or `ipc.rs`, the abstraction is wrong.

Tasks are compiled in for v1 (a `tasks/` registry in code). Loadable
plugins (dynamic libraries, WASM, external commands) are a later
possibility, not a v1 requirement — the trait boundary is drawn so that
switch is possible without rewriting the tasks.

## Per-commit flow

1. **Mine the convention** (`style.rs`). Read the last 300 non-merge commits
   (`git log --no-merges -300 --format=%s%n%b`). Classify the shape —
   Conventional Commits, gitmoji, ticket-prefixed, freeform — and extract the
   repo's own type/scope vocabulary, subject-length habits, and body
   structure. The model never decides the format; code computes it.
2. **Build the digest** (`diff.rs`). `git diff --staged` → changed paths,
   diffstat, and the diff with context lines stripped (hunk headers still
   carry the enclosing function name — that's the context a subject needs).
   Drop lockfiles, vendored code, build output, generated files.
3. **Fit the context** (`strategy.rs`). If the digest fits (default 8k ctx),
   one generation. If not, raise the context window once (up to 32k). If
   still too big, summarize the diff in pieces and combine the summaries —
   and tell the user which path was taken.
4. **Generate** (`model.rs` in the server, via `ipc.rs`). The client sends
   the prompt + params to the server over the Unix socket; the server
   generates with greedy sampling (temperature 0), max ~150 tokens, and
   streams tokens back. Prompt = mined convention + digest. Constrain the
   shape with a JSON schema / grammar where the binding supports it
   (subject pattern, max lengths), but treat the grammar as a nudge, not
   proof.
5. **Check in code** (`msg.rs`). Parse the output, re-validate against the
   full regex and length bounds. Strip anything the model can't know —
   invented PR numbers like `(#1234)`, a scope the repo has never used (flag
   it, don't rewrite it). One repair call with the specific failures
   appended if the first attempt fails validation; if that fails too, offer
   a deterministic template message instead. Never block the commit on a bad
   generation.
6. **Ask** (`ui.rs`). Show diffstat + proposal, wait for one keypress.

## Privacy note

The inference path has no network: the client talks to the server over a
local Unix socket (no TCP, no port), no HTTP client is involved in
generation, and the model file is memory-mapped, not uploaded. The one
exception is the explicit first-run download in `init` — downloading a
model is a deliberate user action, not something that happens per commit.
Keep those two paths separate in the code so the guarantee stays
structural.

## Build & distribution notes

- First build takes a few minutes: llama.cpp compiles from source. After
  that the binary is self-contained (model file aside).
- `cargo install --path .` for local use. Later: GitHub Releases with
  prebuilt binaries per platform (macOS arm64 first, since that's where
  it'll be used).
- MSRV: whatever `llama-cpp-2` requires; pin versions in `Cargo.lock` and
  commit it.

## What this sketch deliberately leaves out (v1)

- `release` / changelog / version-bump command (Sloth has one; add only if
  the commit flow proves itself).
- A standalone benchmark harness. Instead, v1 ships always-on eval logging
  (adopted from Locommit — see the baseline section): every turn appended
  to a JSONL log, so model quality is measured from real usage. A formal
  bench (Sloth's `bench/` protocol + corpus) can be built later against
  that collected data when choosing between 0.6B / 1.7B / 3B.
- Git hooks / `prepare-commit-msg` integration — the explicit command keeps
  the human in the loop; hooks come later if ever.

## Baseline: Locommit (what this deviates from)

Baseline read 2026-12-05 from [locommit.com/readme](https://locommit.com/readme)
(the project's own architecture doc). **Locommit is not open source** — only
its release binaries are published
([veekaybee/locommit-releases](https://github.com/veekaybee/locommit-releases),
installed via the `veekaybee/tap` Homebrew tap with SHA-256 verification).
Making this project open source from day one (MIT) is a
deliberate difference, not an accident.

### What Locommit actually is

- **Go binary, macOS + Linux.** A thin client plus a model inference server
  (`locommit serve`), started implicitly on first run. The client sends the
  request over a per-user Unix socket; the server holds the model in memory
  so later runs don't reload the weights. (The demo's own commit message is
  literally "Add model server to avoid reloading weights per run.")
- **One hardcoded model:** Qwen3-0.6B-Q8_0.gguf (639 MB), downloaded from
  Hugging Face on first run into the user cache dir
  (`~/Library/Caches/locommit/` on macOS, `~/.cache/locommit/` on Linux),
  with a live progress bar.
- **Inference via `llama-go`** (CGO, compiled as a static library at
  `~/llama-go`, `BUILD_TYPE=metal` on macOS) on top of llama.cpp. Build
  requirements: Go, a C toolchain, `cmake`, `libcurl` headers.
- **Input:** the staged diff (filenames + added/removed lines), compacted
  into the context window. If it's too large, it truncates — stated as a
  known limitation, meant for "smaller, frequent, and focused commits,"
  with correct compaction across larger changesets as an eventual goal.
- **No memory or state between commit batches.** The tiny model prioritizes
  speed (recall) over precision; the balance is tuned over time.
- **Sampling (from its own eval log):** context 8192, max tokens 512,
  temperature 1, top_k 40, top_p 0.9, prompt template `system2.md`.
- **Confirm UX:** show the message, `Commit with this message? [y/N]`,
  regenerate available.
- **Eval logging built in:** every run appends one JSON object per commit
  turn to `locommit-eval.jsonl` in the current directory (overridable via
  `LOCOMMIT_EVAL_LOG`), recording files changed, lines added/removed,
  diff tokens, message, accepted or not, truncated or not, latency, model
  file, and sampling params. An `eval.html` renders the log as a table with
  accept/decline stats.
- **Debug flags:** `-info` (model location + server status), `--reasoning`
  (show the model's reasoning), `--diff` (print the processed diff),
  `--debug` (verbose llama.cpp logging).

### Where this sketch keeps Locommit

- The core loop is identical: staged diff → model → confirm → commit.
- Same client/server architecture: thin client, persistent background
  server over a per-user Unix socket, model loaded once and reused.
- Same default model (Qwen3-0.6B Q8_0) and same first-run download-to-cache
  pattern with a progress bar.
- Same framing: built for small, frequent, focused commits; no state
  between batches.
- Same confirm/regenerate UX.
- Same scope for v1: commit messages only.

### Where it deviates, and why

| Area | Locommit | This sketch | Why |
|---|---|---|---|
| Open source | Closed; releases only | MIT, source public from day one | The point of building our own. |
| Scope | Single purpose: commit messages only | General task platform — commit is task one, grammar checker is task two | The architecture is the point: the model server is reusable infrastructure, tasks plug into it. Locommit's shape is kept for the commit task; the platform around it is new. |
| Language | Go + CGO (`llama-go`, hand-built static lib at `~/llama-go`) | Rust + `llama-cpp-2` | Single static binary; the llama.cpp binding builds from source via cargo instead of a manual static-lib step; no cgo pain. |
| Architecture | Client/server split: persistent background server over a Unix socket, model stays loaded | Same shape — client/server split over a per-user Unix socket, server holds the model | The shape is kept; the implementation changes (Rust + `llama-cpp-2` instead of Go + CGO/`llama-go`). The daemon lifecycle is part of the design, not an afterthought: lockfile, stale-socket cleanup, `serve stop`, `-info` status. |
| Model selection | One hardcoded model | Swappable, any GGUF ≤ 2 GB, `init` + `model use` | The stated constraint. |
| Diff handling | Truncate when the context window is too large (acknowledged limitation) | Strip context lines, drop lockfiles/generated files, grow ctx to 32k, chunked summarize — and say which path was taken | Same problem, but truncation silently loses the end of a diff. The graduated strategy is Locommit's own stated eventual goal, built in from the start. |
| Sampling | Temperature 1, top_k 40, top_p 0.9 (recall/speed-first) | Greedy, temperature 0 | Determinism over variety: the same diff should give the same message. Regenerate (`r`) is the way to get variety, not sampling noise. Worth A/B-ing rather than assuming. |
| Style | Fixed prompt template (`system2.md`) | Mine the repo's last 300 commits, adapt (conventional / gitmoji / ticket / freeform) | Borrowed from Sloth, not Locommit. A repo that writes freeform gets freeform. |
| Output validation | None mentioned | Grammar/schema constraint + code re-validation + one repair attempt + deterministic fallback | A 0.6B model will eventually emit a bad message; the tool should never block the commit on it. |
| Distribution | Homebrew tap + releases repo, SHA-256 verified | Same pattern, adopted: GitHub Releases + Homebrew tap (after `cargo install` works) | Locommit's distribution is good; copy it. |

### What to adopt from Locommit, not deviate from

- **Always-on eval logging.** The JSONL turn log is how you answer "is the
  small model good enough" with data instead of vibes — accepted/declined,
  latency, truncation flag, model file. This replaces the deferred `bench/`
  harness in the earlier draft: ship the logging from v1, run a benchmark
  later against the collected data.
- **The debug flags.** `-info`, `--diff`, `--debug` are cheap and make the
  tool explainable when it misbehaves.
- **The first-run experience.** Download with a live progress bar before
  anything else, into the platform cache dir, is the right onboarding.

### Verdict

Small deviation in the commit task's user-visible behavior (same command,
same confirm flow, same kind of message, same default model) and in the
architecture — the client/server split over a Unix socket is kept,
reimplemented in Rust instead of Go + CGO. The real deviations are three:
the tool is a general task platform rather than a single-purpose commit
tool (commit is one task, grammar is the second); the quality machinery
around the model (swappable models, convention mining, validation,
graduated diff handling); and the one that matters most to this project:
it will be open source.

## Open decisions

- **Name.** Decided 2026-12-05: **tinycli** (repo `kevinnguy/tinycli`,
  binary `tinycli`).
- **Default model.** Qwen3-1.7B Q8_0 is the suggested starting default
  (fits the cap, noticeably more capable than 0.6B); validate by using it.
  One model serves all tasks in v1 — per-task model selection is a later
  question, not a v1 one.

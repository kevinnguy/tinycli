# tinycli — platform plan

Repo: [kevinnguy/tinycli](https://github.com/kevinnguy/tinycli) · License: MIT ·
Binary: `tinycli` (referred to as `tool` in the command examples below).

A general local-inference CLI: a small model server that holds a model in
memory, plus pluggable tasks that use it. The server is task-agnostic — it
takes a prompt and returns text. Each task defines its own input
preparation, prompt template, output parsing, validation, and user flow.
The client sends the task's prompt over a per-user Unix socket and gets
text back, so the weights are loaded once and reused across runs and across
tasks. No network at inference time; everything stays on the machine.

Plans in this repo:

- `PLAN.md` (this file) — the platform: server, Task trait, model handling,
  and the constraints every task shares.
- `tasks/commit.md` — task 1: commit messages, a replication of Locommit.
- `tasks/grammar.md` — task 2: grammar checker (not written yet).

Status: sketch only — nothing built yet. Reference implementations for the
pattern: [Locommit](https://locommit.com/readme) (Go, client/server over a
Unix socket) and [Sloth](https://github.com/ishaan-jindal/sloth) (Rust,
`llama-cpp-2`, in-process inference).

## Constraints (shared by every task)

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
  assumes a specific model. The shared default is Qwen3-0.6B-Q8_0 (~0.64 GB)
  — Locommit's model. A task may pick a different default (see its plan);
  the 2 GB cap still applies.
- **First run binds the model.** The user picks a model once; the tool
  downloads it, verifies it, and caches it. Later runs just load the cached
  file, Locommit-style.
- **Don't optimize for size yet.** Start with a capable small model; shrink
  only if speed or quality demands it.
- **Open source from day one.** MIT. Locommit is closed source (releases
  only); that is the reason this project exists.

## What fits in 2 GB

| Model | Quant | Size | Notes |
|---|---|---|---|
| Qwen3-0.6B | Q8_0 | ~0.64 GB | Shared default; Locommit's model |
| Qwen3-1.7B | Q8_0 | ~1.8 GB | Candidate to try later, not the default |
| Qwen2.5-Coder-3B | Q4_K_M | ~1.9 GB | Code-tuned; worth A/B-ing |
| Qwen3-4B | Q4_K_M | ~2.4 GB | Over the cap — excluded |

The context window is per-task; the server exposes it as a parameter.
Sampling defaults are per-task too (the platform default is greedy,
temperature 0, unless a task's plan says otherwise).

## Crate layout (platform)

```
Cargo.toml
src/
  main.rs      CLI entry: clap subcommands, wiring
  task.rs      the Task trait: every task implements this
  tasks/
    mod.rs     task registry (name → implementation)
    commit.rs  task 1 (see tasks/commit.md for its plan)
    grammar.rs task 2 (see tasks/grammar.md, not written yet)
  model.rs     model resolution, first-run download/cache, generation
  server.rs    the background server: lifecycle, Unix socket, request loop
  ipc.rs       the client/server protocol (JSON over the socket)
  ui.rs        confirm / edit / regenerate / cancel flow primitives
  eval.rs      always-on eval logging (JSONL turn log), per task
prompts/
  commit.md    commit prompt template, embedded in the binary
  grammar.md   grammar prompt template, embedded in the binary
```

Task-owned modules (git handling, diff digest, message schema, …) live
under `src/` alongside the platform modules but are described in the
task's own plan, not here. The binary is both client and server: the
subcommand decides the mode (`tool <task>` = client, `tool serve` =
server). One binary, two processes. The server never imports anything
from `tasks/` — it only knows how to generate text from a prompt. That
boundary is what makes the architecture general: the server is a reusable
inference service, the tasks are clients of it.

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

## Commands (platform)

```
tool init [--model <hf-id | path | ollama-name>]   # first-run model setup
tool serve                                        # run the server in the foreground
tool serve stop                                   # stop the background server
tool tasks                                        # list available tasks
tool model list | tool model use <name>           # manage cached models
tool -info                                        # model location + server status, then exit
```

Task commands live in the task plans. As an overview: `tool commit`
(task 1), `tool grammar [file]` (task 2). The shared keypress flow is
`y` accept, `e` open `$EDITOR`, `r` regenerate, `q` cancel — nothing is
committed, written, or sent without a keypress, and the tool never pushes.

## First-run flow (`init`)

1. Resolve the model: a local `.gguf` path (use as-is), a Hugging Face id
   (`Qwen/Qwen3-0.6B-Q8_0.gguf`), or an Ollama model name (read from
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
  `~/.cache/<tool>/tinycli.sock` (Linux) / `~/Library/Caches/<tool>/…`
  (macOS). No TCP, no port, no network. Protocol is one JSON request /
  one JSON response per connection (`ipc.rs`): the client sends the prompt
  + generation params, the server streams back tokens and a done marker.
- **Lifecycle.** First task run with no server running spawns one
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
  running (the loaded weights are for the old model) and the next task run
  spawns a fresh one with the new model. Never hot-swap weights under a
  live server.
- **Failure handling.** If the server can't start (model file missing or
  corrupt, socket unwritable), the client reports the concrete error and
  stops. If the server dies mid-generation, the client retries once with a
  freshly spawned server, then fails loudly. A task may additionally define
  a fallback for a missing model (see its plan); the platform itself never
  invents output.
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
and its lifecycle, the IPC protocol, eval logging (each turn tagged with
the task name), and the confirm UI primitives. What each task owns: its
input source, its prompt template, its output format and validation, its
sampling params, and what "act" means.

### Task 1: commit messages

A replication of Locommit — see `tasks/commit.md` for the full plan. The
goal for this task is closeness to Locommit, not optimization.

### Task 2: grammar checker (the generality test)

Deliberately the second task because it's the same shape with different
edges: text in, text out, short output, low stakes, easy for a human to
judge — but no git, no schema, and the "act" is different. Full plan in
`tasks/grammar.md` (not written yet); the sketch:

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
  it'll be used), plus a Homebrew tap — the same distribution pattern as
  Locommit.
- MSRV: whatever `llama-cpp-2` requires; pin versions in `Cargo.lock` and
  commit it.

## What this plan deliberately leaves out (v1)

- Loadable task plugins — tasks are compiled in; the trait boundary is
  drawn so plugins are possible later.
- A standalone benchmark harness. Instead, v1 ships always-on eval logging
  (adopted from Locommit — see below): every turn appended to a JSONL log,
  so model quality is measured from real usage. A formal bench (Sloth's
  `bench/` protocol + corpus) can be built later against that collected
  data when choosing between 0.6B / 1.7B / 3B.
- Git hooks / `prepare-commit-msg` integration — the explicit command keeps
  the human in the loop; hooks come later if ever.

## Baseline: Locommit (platform-level)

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

Task-level details of the Locommit baseline (prompt, diff handling,
sampling, validation) live in `tasks/commit.md`, not here — they belong to
the commit task, and the goal there is to match them.

### Where the platform keeps Locommit

- Same client/server architecture: thin client, persistent background
  server over a per-user Unix socket, model loaded once and reused.
- Same first-run download-to-cache pattern with a progress bar.
- Same framing: built for small, frequent, focused work; no state between
  batches.

### Where the platform deviates, and why

| Area | Locommit | tinycli (platform) | Why |
|---|---|---|---|
| Open source | Closed; releases only | MIT, source public from day one | The point of building our own. |
| Scope | Single purpose: commit messages only | General task platform — commit is task one, grammar checker is task two | The architecture is the point: the model server is reusable infrastructure, tasks plug into it. |
| Language | Go + CGO (`llama-go`, hand-built static lib at `~/llama-go`) | Rust + `llama-cpp-2` | Single static binary; the llama.cpp binding builds from source via cargo instead of a manual static-lib step; no cgo pain. |
| Architecture | Client/server split: persistent background server over a Unix socket, model stays loaded | Same shape — client/server split over a per-user Unix socket, server holds the model | The shape is kept; the implementation changes (Rust + `llama-cpp-2` instead of Go + CGO/`llama-go`). The daemon lifecycle is part of the design, not an afterthought: lockfile, stale-socket cleanup, `serve stop`, `-info` status. |
| Model selection | One hardcoded model | Swappable, any GGUF ≤ 2 GB, `init` + `model use`; shared default is Locommit's Qwen3-0.6B-Q8_0 | The stated constraint. The default matches Locommit so the out-of-box behavior matches too. |
| Distribution | Homebrew tap + releases repo, SHA-256 verified | Same pattern, adopted: GitHub Releases + Homebrew tap (after `cargo install` works) | Locommit's distribution is good; copy it. |

### What to adopt from Locommit, not deviate from

- **Always-on eval logging.** The JSONL turn log is how you answer "is the
  small model good enough" with data instead of vibes — accepted/declined,
  latency, truncation flag, model file. Ship the logging from v1, run a
  benchmark later against the collected data.
- **The debug flags.** `-info`, `--diff`, `--debug` are cheap and make the
  tool explainable when it misbehaves.
- **The first-run experience.** Download with a live progress bar before
  anything else, into the platform cache dir, is the right onboarding.

### Verdict (platform)

The platform keeps Locommit's architecture — client/server over a Unix
socket, first-run model download, no state between runs — reimplemented in
Rust instead of Go + CGO. Its deviations are two: it is a general task
platform rather than a single-purpose commit tool, and it is open source.
Everything commit-specific is judged separately, in `tasks/commit.md`,
where the rule is closeness to Locommit, not improvement.

## Open decisions

- **Name.** Decided 2026-12-05: **tinycli** (repo `kevinnguy/tinycli`,
  binary `tinycli`).
- **Shared default model.** Qwen3-0.6B-Q8_0 (Locommit's). Qwen3-1.7B Q8_0
  remains a candidate to try later; it is not the default, so the
  out-of-box behavior matches Locommit.
- **Repo location.** Decided 2026-12-05: `kevinnguy/tinycli`.

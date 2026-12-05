# tinycli

A general local-inference CLI: a small model server that holds a model in
memory, plus pluggable tasks that use it. Commit messages are the first
task; a simple grammar checker is the second.

## Inspiration

tinycli is inspired by [Locommit](https://locommit.com) — a tiny Go binary
that reads your staged `git diff` and generates a commit message with a
small local model (Qwen3-0.6B), running entirely on your machine. Locommit
is closed source (only its release binaries are published); tinycli is an
open-source (MIT) reimagining of the idea, generalized beyond commit
messages: the model server is reusable infrastructure, and tasks plug into
it.

## Status

v1 is implemented: the platform (model server over a Unix socket,
swappable GGUF models, task trait, eval logging) plus the commit task, a
close replication of Locommit. The grammar task exists in the registry but
is a stub that reports "not yet implemented". The full plan is in
[PLAN.md](PLAN.md); the commit task's plan is in
[tasks/commit.md](tasks/commit.md).

## Build

### Prerequisites

- Rust, via [rustup](https://rustup.rs)
- A C++ toolchain: `cmake` and a C++ compiler
- libclang, for bindgen — the `llama-cpp-sys-2` dependency builds llama.cpp
  from source and generates bindings at build time, and it will not compile
  without it
- `just` (optional) for the task shortcuts in `justfile` — `brew install
  just` on macOS, `cargo install just` elsewhere

macOS (Homebrew):

```sh
brew install llvm cmake
export LIBCLANG_PATH="$(brew --prefix llvm)/lib"
```

Set `LIBCLANG_PATH` in the same shell you build from (or add it to your
shell profile).

Debian/Ubuntu:

```sh
sudo apt install libclang-dev cmake g++
```

Then:

```sh
cargo build --release
```

The first build compiles llama.cpp and takes a while (order of 10–15
minutes on a small machine); later builds are incremental. The binary is
at `target/release/tinycli`.

## Usage

First run downloads the default model (Qwen3-0.6B-Q8_0, ~639 MB) from
Hugging Face, verifies its size and SHA-256, caches it, and smoke-tests
it:

```sh
tinycli init
```

Then, in a git repo with staged changes:

```sh
tinycli commit              # generate, confirm, commit
tinycli commit --dry-run    # show the proposal, change nothing
tinycli commit --dry-run --no-confirm  # print the proposal without asking
tinycli commit --critic     # ask the model to argue against its own message first
tinycli commit --diff       # also print the processed diff sent to the model
tinycli commit --reasoning  # also print the model's reasoning (thinking models)
tinycli commit --debug      # verbose llama.cpp logging
```

The model server starts implicitly on first use and stays running in the
background, so later runs don't reload the model. Other commands:

```sh
tinycli -info               # model location and server status
tinycli tasks               # list available tasks
tinycli prompt [--json]     # print the commit prompt template (no model call)
tinycli model list          # cached models, and which one is active
tinycli model use <name>    # switch the active model (path, HF id, or name)
tinycli serve               # run the model server in the foreground
tinycli serve stop          # stop the background server
tinycli grammar <file>      # not yet implemented (stub)
```

Every task turn appends one JSON object to `tinycli-eval.jsonl` in the
current directory (overridable with `TINYCLI_EVAL_LOG`): files changed,
lines added/removed, diff tokens, message, accepted or not, truncated or
not, latency, model file, context size, sampling params, prompt template.

Models are swappable: any GGUF file up to 2 GB, via `tinycli init --model`
or `tinycli model use`. No network is used at inference time — the diff
never leaves the machine.

## Benchmark

`bench/commit_bench.py` replays real commits from a public repo (default:
ripgrep) through tinycli and Locommit and compares the generated messages
with the actual ones on accuracy (ROUGE/BLEU/type match) and speed. See
[bench/README.md](bench/README.md). Run it with `just bench`.

## License

MIT — see [LICENSE](LICENSE).

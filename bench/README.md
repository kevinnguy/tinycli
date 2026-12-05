# Commit benchmark: tinycli vs Locommit

`commit_bench.py` replays real commits from a popular public repo through
both tools and compares the generated message with the actual commit
message — on accuracy (similarity) and speed (generation latency).

## What it measures

- **Accuracy** — similarity between the generated message and the actual
  commit message: ROUGE-1 F1, ROUGE-L F1, BLEU-4, and whether the
  Conventional Commits type (feat/fix/…) matches. ROUGE is the headline
  metric; BLEU-4 is usually near 0 for short messages and is reported for
  completeness.
- **Speed** — wall-clock generation latency per commit (mean, median, p90),
  excluding model load: each tool gets one unscored warm-up run first.

## How to read the results

The actual commit message is a **reference, not ground truth**. A good
generated message can score low while differing from the author's wording,
and the repo's own conventions (terse vs descriptive, Conventional
Commits or not) favor whichever tool's style happens to match. The fair
comparison is the **delta between tinycli and Locommit** on identical
inputs — same staged diff, same model (Qwen3-0.6B-Q8_0), same sampling
temperature 1 — not the absolute scores.

Each tool runs once per commit at temperature 1, so single-commit scores
are noisy. Trust the means over the whole sample, not any one row. Empty
generations (the model sometimes spends its whole token budget thinking
and emits nothing) count as failures with a score of 0.

## Prerequisite setup

Install Locommit before running the benchmark — the harness checks for
it up front and stops with install instructions if it isn't on PATH.

macOS (Homebrew):

```sh
brew install veekaybee/tap/locommit
```

Linux: download a binary from
[veekaybee/locommit-releases](https://github.com/veekaybee/locommit-releases)
and put it on PATH.

Check it's there:

```sh
locommit -info
```

Other prerequisites:

- tinycli built: `just build` (or `cargo build --release`)
- git, Python 3.8+ (stdlib only, no dependencies)
- Both tools download/cache the ~639 MB model on first run; after that
  the model stays cached and later runs are faster

## Running it

```sh
just bench                                  # ripgrep, 20 commits
just bench -- --count 10                    # quicker run
just bench -- --repo https://github.com/sharkdp/fd --count 15
just bench -- --skip-locommit               # tinycli only
python3 bench/commit_bench.py --self-test   # no model, no network
```

### Comparing models, not just tools

`--model` runs tinycli on a different model for the whole run:

```sh
just bench -- --model Qwen/Qwen3-1.7B-GGUF/Qwen3-1.7B-Q8_0.gguf --count 10
```

Qwen3-1.7B-Q8_0 (~1.8 GB, verified on Hugging Face) is the candidate:
it fits the 2 GB cap and is the planned next model to try after 0.6B.
Locommit has no model switching, so it always runs its default
Qwen3-0.6B — a `--model` run compares tinycli@1.7B vs locommit@0.6B.
It answers "does a bigger model write better messages", not "which tool
is better". The model is recorded per row and in the summary header.

Note: `--model` runs `tinycli init --model <spec>` once first, which
downloads the model if needed and changes tinycli's active model.
Switch back afterwards with
`tinycli model use Qwen/Qwen3-0.6B-GGUF/Qwen3-0.6B-Q8_0.gguf`.

Qwen4 and "Inky" were suggested in the Locommit thread but are not
candidates: Qwen4 is a 35B MoE model (GGUF quants are 18–37 GB, far over
the 2 GB cap), and "Inky" is an inference engine for Thinking Machines'
Inkling 2 Mini on Apple M5 Macs, not a GGUF model tinycli can load.

### The critic experiment

`--critic` adds a third tool, `tinycli+critic`, scored the same way:

```sh
just bench -- --critic --count 10
```

Each tinycli+critic run does 2–3 generations (message, critique, maybe
a rewrite), so expect higher latency. Compare its scores against plain
tinycli on the same commits — that is the experiment. The summary notes
how often the critic objected and a rewrite happened; per-row verdicts
are in the `critic_verdict` / `regenerated` columns.

A run of 20 commits takes roughly 15–40 minutes depending on the
machine (each generation is 10–60 s on CPU). The test repo is cloned
once into `~/.cache/tinycli/bench/<name>` and reused; delete it to
re-clone. Results land in `bench/results/<timestamp>/`:
`results.json` (full rows), `results.csv`, and `summary.md` (tables plus
this methodology).

## How it works

1. Clone the test repo (shallow, depth 250) and walk recent history for
   small, text-only, non-merge commits with a non-empty message.
   Commits whose diff is over `--max-diff-tokens` (default 6000, chars/4)
   or contains binary files are skipped.
2. For each sampled commit: check out the parent, stage exactly that
   commit's diff (`git diff parent commit | git apply --cached`), then
   run each tool on the same staged state.
3. tinycli runs as `commit --dry-run --no-confirm` (non-interactive by
   design); Locommit runs with `n` piped to its `[y/N]` prompt. Each
   tool's message is read from its own eval log
   (`TINYCLI_EVAL_LOG` / `LOCOMMIT_EVAL_LOG`), with stdout as fallback.
4. Score, aggregate, and write the outputs. The clone is left on the
   ref it started on.

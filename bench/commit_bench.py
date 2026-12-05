#!/usr/bin/env python3
"""Benchmark tinycli's commit task against Locommit on real commits.

Picks recent small commits from a popular public repo, replays each one's
staged diff through both tools (same diff, same model), and compares the
generated message with the actual commit message on accuracy and speed.

Accuracy here means *similarity to what the author wrote* — the actual
commit message is a reference, not ground truth. A good message can differ
from the author's wording. The fair comparison is tinycli vs Locommit on
identical inputs; the absolute scores matter less than the delta.

Speed is wall-clock generation latency per commit, excluding model load:
both tools get one unscored warm-up run first so the model/server is
already up when timing starts.

Usage (from the tinycli repo root):
    just bench                          # defaults: ripgrep, 20 commits
    just bench -- --count 10            # fewer commits, quicker run
    just bench -- --repo https://github.com/sharkdp/fd --count 15
    just bench -- --model Qwen/Qwen3-1.7B-GGUF/Qwen3-1.7B-Q8_0.gguf
                                        # tinycli on the 1.7B model (locommit stays on 0.6B)
    just bench -- --critic              # also run tinycli+critic as a third tool
    python3 bench/commit_bench.py --self-test   # no model, no network

Prerequisites: tinycli built (`just build`), `locommit` on PATH
(`brew install veekaybee/tap/locommit`, or a binary from
github.com/veekaybee/locommit-releases), git, Python 3.8+ (stdlib only).

Outputs (bench/results/<timestamp>/): results.json, results.csv, summary.md.
"""

import argparse
import csv
import json
import math
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from collections import Counter
from datetime import datetime, timezone

DEFAULT_REPO = "https://github.com/BurntSushi/ripgrep"
DEFAULT_COUNT = 20
CLONE_DEPTH = 250
# Rough token estimate for a diff (chars / 4). Same approximation tinycli uses.
CHARS_PER_TOKEN = 4
CONVENTIONAL_TYPES = {
    "feat", "fix", "docs", "style", "refactor", "perf",
    "test", "build", "ci", "chore", "revert",
}


# --------------------------------------------------------------------------
# text metrics (stdlib only)
# --------------------------------------------------------------------------

def tokenize(text):
    return re.findall(r"[a-z0-9]+", text.lower())


def rouge1_f1(ref_text, gen_text):
    """Unigram-overlap F1 between reference and generated message."""
    ref_toks, gen_toks = tokenize(ref_text), tokenize(gen_text)
    if not ref_toks or not gen_toks:
        return 0.0
    ref_c, gen_c = Counter(ref_toks), Counter(gen_toks)
    overlap = sum((ref_c & gen_c).values())
    precision = overlap / len(gen_toks)
    recall = overlap / len(ref_toks)
    if precision + recall == 0:
        return 0.0
    return 2 * precision * recall / (precision + recall)


def _lcs_len(a, b):
    # Classic DP over token sequences; messages are short, so this is cheap.
    prev = [0] * (len(b) + 1)
    for x in a:
        cur = [0] * (len(b) + 1)
        for j, y in enumerate(b, 1):
            cur[j] = prev[j - 1] + 1 if x == y else max(prev[j], cur[j - 1])
        prev = cur
    return prev[-1]


def rouge_l_f1(ref_text, gen_text):
    """ROUGE-L F1 (longest common subsequence) between two messages."""
    ref_toks, gen_toks = tokenize(ref_text), tokenize(gen_text)
    if not ref_toks or not gen_toks:
        return 0.0
    lcs = _lcs_len(ref_toks, gen_toks)
    precision = lcs / len(gen_toks)
    recall = lcs / len(ref_toks)
    if precision + recall == 0:
        return 0.0
    return 2 * precision * recall / (precision + recall)


def _ngrams(tokens, n):
    return Counter(tuple(tokens[i:i + n]) for i in range(len(tokens) - n + 1))


def bleu4(ref_text, gen_text):
    """BLEU-4 with brevity penalty. Often 0 for short messages with no
    4-gram overlap — that is expected, not a bug; ROUGE is the primary
    similarity metric here."""
    ref_toks, gen_toks = tokenize(ref_text), tokenize(gen_text)
    if not ref_toks or not gen_toks:
        return 0.0
    precisions = []
    for n in range(1, 5):
        ref_n, gen_n = _ngrams(ref_toks, n), _ngrams(gen_toks, n)
        total = sum(gen_n.values())
        if total == 0:
            return 0.0
        overlap = sum((ref_n & gen_n).values())
        if overlap == 0:
            return 0.0
        precisions.append(overlap / total)
    bp = 1.0 if len(gen_toks) >= len(ref_toks) else math.exp(1 - len(ref_toks) / len(gen_toks))
    return bp * math.exp(sum(math.log(p) for p in precisions) / 4)


_TYPE_RE = re.compile(r"^(feat|fix|docs|style|refactor|perf|test|build|ci|chore|revert)(\([^)]*\))?:")


def conventional_type(message):
    m = _TYPE_RE.match(message.strip().lower())
    return m.group(1) if m else None


# --------------------------------------------------------------------------
# git plumbing
# --------------------------------------------------------------------------

def run_git(workdir, *args, timeout=120):
    r = subprocess.run(
        ["git"] + list(args), cwd=workdir, capture_output=True,
        text=True, timeout=timeout,
    )
    if r.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {r.stderr.strip()}")
    return r.stdout


def list_candidate_commits(workdir, limit):
    """Recent non-merge commits, newest first: (sha, parent_sha, subject)."""
    out = run_git(workdir, "log", f"--max-count={limit}", "--no-merges",
                  "--format=%H %P%x09%s")
    commits = []
    for line in out.splitlines():
        if not line.strip():
            continue
        sha_parent, _, subject = line.partition("\t")
        parts = sha_parent.split()
        if len(parts) < 2:
            continue  # root commit: no parent to diff against
        commits.append((parts[0], parts[1], subject))
    return commits


def diff_is_usable(workdir, parent, sha, max_diff_tokens):
    """True if the commit's diff is small, text-only, and non-empty."""
    numstat = run_git(workdir, "diff", "--numstat", parent, sha)
    if not numstat.strip():
        return False, "empty diff"
    added = removed = 0
    for line in numstat.splitlines():
        a, r, _ = line.split("\t", 2)
        if a == "-" or r == "-":
            return False, "binary file in diff"
        added += int(a)
        removed += int(r)
    diff_text = run_git(workdir, "diff", parent, sha)
    tokens = len(diff_text) // CHARS_PER_TOKEN
    if tokens > max_diff_tokens:
        return False, f"diff too large (~{tokens} tokens)"
    return True, ""


def sample_commits(workdir, count, max_diff_tokens):
    """Walk recent history and return `count` usable commits."""
    sampled, skipped = [], 0
    # Scan up to 4x the requested count; history is full of merges and
    # large refactors that don't fit the small-commit benchmark.
    for sha, parent, subject in list_candidate_commits(workdir, count * 4):
        if len(sampled) >= count:
            break
        ok, why = diff_is_usable(workdir, parent, sha, max_diff_tokens)
        if not ok:
            skipped += 1
            continue
        message = run_git(workdir, "log", "-1", "--format=%B", sha).strip()
        if not message or message.lower().startswith("revert "):
            skipped += 1
            continue
        sampled.append({"sha": sha, "parent": parent,
                        "subject": subject, "message": message})
    return sampled, skipped


def stage_commit_diff(workdir, parent, sha):
    """Check out the parent and stage exactly this commit's diff."""
    run_git(workdir, "checkout", "-q", parent)
    diff_text = run_git(workdir, "diff", parent, sha)
    p = subprocess.run(["git", "apply", "--cached"], cwd=workdir,
                       input=diff_text, text=True, capture_output=True,
                       timeout=120)
    if p.returncode != 0:
        raise RuntimeError(f"git apply --cached failed: {p.stderr.strip()}")
    return diff_text


def reset_workdir(workdir):
    run_git(workdir, "reset", "-q", "--hard")


# --------------------------------------------------------------------------
# tool drivers
# --------------------------------------------------------------------------

def read_eval_log(path):
    """Last line of a tool's eval JSONL: message, latencies, model, and
    (for tinycli critic turns) the critic fields. Missing/unparseable
    fields come back as None/False."""
    try:
        with open(path, encoding="utf-8") as f:
            lines = [ln for ln in f if ln.strip()]
        if not lines:
            return None
        obj = json.loads(lines[-1])
        return {
            "message": obj.get("message"),
            "latency_ms": obj.get("latency_ms", obj.get("latency")),
            "truncated": bool(obj.get("truncated", False)),
            "diff_tokens": obj.get("diff_tokens"),
            "model_file": obj.get("model_file", obj.get("model")),
            "critic_verdict": obj.get("critique_verdict"),
            "regenerated": obj.get("regenerated"),
        }
    except (OSError, ValueError):
        return None


class ToolResult:
    def __init__(self, message="", wall_ms=0, server_ms=None, truncated=False,
                 diff_tokens=None, failed=False, error="", model=None,
                 critic_verdict=None, regenerated=None):
        self.message = message
        self.wall_ms = wall_ms
        self.server_ms = server_ms
        self.truncated = truncated
        self.diff_tokens = diff_tokens
        self.failed = failed
        self.error = error
        self.model = model
        self.critic_verdict = critic_verdict
        self.regenerated = regenerated


def run_tinycli(tinycli_bin, workdir, eval_log, timeout, critic=False):
    """tinycli commit --dry-run --no-confirm: non-interactive by design.
    With critic=True, also passes --critic (self-critique experiment)."""
    start = time.monotonic()
    cmd = [tinycli_bin, "commit", "--dry-run", "--no-confirm"]
    if critic:
        cmd.append("--critic")
    try:
        env = dict(os.environ, TINYCLI_EVAL_LOG=eval_log)
        p = subprocess.run(
            cmd, cwd=workdir, stdin=subprocess.DEVNULL, capture_output=True,
            text=True, timeout=timeout, env=env,
        )
    except subprocess.TimeoutExpired:
        return ToolResult(wall_ms=int((time.monotonic() - start) * 1000),
                          failed=True, error=f"timed out after {timeout}s")
    wall_ms = int((time.monotonic() - start) * 1000)
    entry = read_eval_log(eval_log) or {}
    message = entry.get("message")
    if message is None:
        message = p.stdout.strip()
    if p.returncode != 0:
        return ToolResult(message=message or "", wall_ms=wall_ms, failed=True,
                          error=(p.stderr.strip() or p.stdout.strip())[:500])
    return ToolResult(
        message=message or "", wall_ms=wall_ms,
        server_ms=entry.get("latency_ms"),
        truncated=entry.get("truncated", False),
        diff_tokens=entry.get("diff_tokens"),
        model=entry.get("model_file"),
        critic_verdict=entry.get("critic_verdict"),
        regenerated=entry.get("regenerated"),
    )


def run_locommit(locommit_bin, workdir, eval_log, timeout):
    """`locommit` reads the staged diff and asks [y/N]; answer 'n' on stdin
    so nothing is committed. Its eval log is the primary message source."""
    start = time.monotonic()
    try:
        env = dict(os.environ, LOCOMMIT_EVAL_LOG=eval_log)
        p = subprocess.run(
            [locommit_bin], cwd=workdir, input="n\n", capture_output=True,
            text=True, timeout=timeout, env=env,
        )
    except subprocess.TimeoutExpired:
        return ToolResult(wall_ms=int((time.monotonic() - start) * 1000),
                          failed=True, error=f"timed out after {timeout}s")
    wall_ms = int((time.monotonic() - start) * 1000)
    entry = read_eval_log(eval_log)
    message = (entry or {}).get("message")
    if message is None:
        # Fallback: text before the confirm prompt.
        out = p.stdout
        marker = "[y/N]"
        message = out.split(marker)[0].strip() if marker in out else out.strip()
        # Locommit prints progress lines first; the message is the last block.
        message = message.split("\n\n")[-1].strip()
    if p.returncode != 0:
        return ToolResult(message=message or "", wall_ms=wall_ms, failed=True,
                          error=(p.stderr.strip() or p.stdout.strip())[:500])
    return ToolResult(
        message=message or "", wall_ms=wall_ms,
        server_ms=(entry or {}).get("latency_ms"),
        truncated=(entry or {}).get("truncated", False),
        diff_tokens=(entry or {}).get("diff_tokens"),
        # Locommit has no model switching: it always runs its default.
        model=(entry or {}).get("model_file") or "Qwen3-0.6B-Q8_0 (locommit default)",
    )


# --------------------------------------------------------------------------
# scoring + reporting
# --------------------------------------------------------------------------

def score_row(commit, tool, result):
    actual, gen = commit["message"], result.message
    return {
        "commit": commit["sha"][:12],
        "subject": commit["subject"],
        "tool": tool,
        "actual": actual,
        "generated": gen,
        "rouge1": round(rouge1_f1(actual, gen), 4),
        "rougeL": round(rouge_l_f1(actual, gen), 4),
        "bleu4": round(bleu4(actual, gen), 4),
        "type_match": conventional_type(actual) == conventional_type(gen),
        "type_actual": conventional_type(actual),
        "type_generated": conventional_type(gen),
        "len_ratio": round(len(gen) / max(len(actual), 1), 2),
        "empty": gen.strip() == "",
        "failed": result.failed,
        "error": result.error,
        "model": result.model,
        "critic_verdict": result.critic_verdict,
        "regenerated": result.regenerated,
        "latency_wall_ms": result.wall_ms,
        "latency_server_ms": result.server_ms,
        "truncated": result.truncated,
        "diff_tokens": result.diff_tokens,
    }


def summarize(rows, tool):
    rs = [r for r in rows if r["tool"] == tool and not r["failed"]]
    if not rs:
        return None
    lat = sorted(r["latency_wall_ms"] for r in rs)
    return {
        "tool": tool,
        "n": len(rs),
        "failed": sum(1 for r in rows if r["tool"] == tool and r["failed"]),
        "empty": sum(1 for r in rs if r["empty"]),
        "mean_rouge1": round(statistics.mean(r["rouge1"] for r in rs), 4),
        "mean_rougeL": round(statistics.mean(r["rougeL"] for r in rs), 4),
        "mean_bleu4": round(statistics.mean(r["bleu4"] for r in rs), 4),
        "type_match_rate": round(
            statistics.mean(1 if r["type_match"] else 0 for r in rs), 4),
        "latency_mean_ms": int(statistics.mean(lat)),
        "latency_median_ms": int(statistics.median(lat)),
        "latency_p90_ms": int(lat[min(len(lat) - 1, int(len(lat) * 0.9))]),
        "latency_min_ms": lat[0],
        "latency_max_ms": lat[-1],
    }


def write_outputs(outdir, rows, summaries, repo, count, notes, model_label=None):
    outdir.mkdir(parents=True, exist_ok=True)
    with open(outdir / "results.json", "w", encoding="utf-8") as f:
        json.dump({"repo": repo, "count": count, "notes": notes,
                   "rows": rows, "summaries": summaries}, f, indent=2)
    with open(outdir / "results.csv", "w", encoding="utf-8", newline="") as f:
        fields = ["commit", "tool", "rouge1", "rougeL", "bleu4", "type_match",
                  "len_ratio", "empty", "failed", "latency_wall_ms",
                  "latency_server_ms", "truncated", "diff_tokens", "model",
                  "critic_verdict", "regenerated",
                  "actual", "generated", "error"]
        w = csv.DictWriter(f, fieldnames=fields, extrasaction="ignore")
        w.writeheader()
        w.writerows(rows)
    header = (f"Repo: {repo} — {count} sampled commits. tinycli vs Locommit, "
              "same staged diff for both.")
    if model_label:
        header += (f" tinycli ran with --model {model_label}; locommit always "
                   "runs its default Qwen3-0.6B, so this run compares "
                   "tinycli@<model> vs locommit@0.6B, not same-model.")
    else:
        header += " Same model (Qwen3-0.6B-Q8_0) for both."
    lines = [
        f"# Commit benchmark — {datetime.now(timezone.utc).strftime('%Y-%m-%d %H:%M UTC')}",
        "",
        header,
        "",
        "## Summary",
        "",
        "| tool | n | mean ROUGE-1 | mean ROUGE-L | mean BLEU-4 | type match | "
        "empty | mean latency | median latency | p90 latency |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for s in summaries:
        if not s:
            continue
        lines.append(
            f"| {s['tool']} | {s['n']} | {s['mean_rouge1']} | {s['mean_rougeL']} | "
            f"{s['mean_bleu4']} | {s['type_match_rate']} | {s['empty']} | "
            f"{s['latency_mean_ms']} ms | {s['latency_median_ms']} ms | "
            f"{s['latency_p90_ms']} ms |")
    lines += [
        "",
        "## How to read this",
        "",
        "- ROUGE-1 / ROUGE-L measure word overlap with the actual commit "
        "message; BLEU-4 is usually near 0 for short messages and is "
        "reported for completeness, not as the headline metric.",
        "- Type match is the share of commits where the generated message's "
        "Conventional Commits type (feat/fix/…) equals the actual one's.",
        "- The actual message is a reference, not ground truth: a good "
        "generated message can score low while differing from the author's "
        "wording. The fair comparison is the delta between the two tools.",
        "- Each tool ran once per commit at temperature 1, so single-commit "
        "scores are noisy; trust the means over the whole sample, not any "
        "one row.",
        "- Latency is wall-clock generation time per commit, excluding "
        "model load (each tool got one unscored warm-up run first).",
        "- tinycli+critic runs the self-critique experiment (2–3 "
        "generations per commit), so expect higher latency; compare its "
        "scores against plain tinycli on the same commits, not against "
        "locommit's single-generation latency.",
        "- With --model, tinycli runs a bigger model while locommit stays "
        "on 0.6B: that run answers 'does a bigger model write better "
        "messages', not 'which tool is better'.",
        "",
        "## Per-commit results",
        "",
        "| commit | tool | ROUGE-1 | ROUGE-L | type | latency | generated |",
        "|---|---|---|---|---|---|",
    ]
    for r in rows:
        gen = r["generated"].replace("|", "/").replace("\n", " ")[:90]
        lines.append(
            f"| {r['commit']} | {r['tool']} | {r['rouge1']} | {r['rougeL']} | "
            f"{r['type_generated'] or '-'} | {r['latency_wall_ms']} ms | {gen} |")
    lines += ["", "## Notes", ""] + [f"- {n}" for n in notes]
    (outdir / "summary.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return outdir


# --------------------------------------------------------------------------
# main
# --------------------------------------------------------------------------

def ensure_clone(repo_url, workdir):
    if (workdir / ".git").exists():
        print(f"reusing clone at {workdir}")
        return
    print(f"cloning {repo_url} (depth {CLONE_DEPTH}) …")
    subprocess.run(["git", "clone", "--quiet", "--depth", str(CLONE_DEPTH),
                    repo_url, str(workdir)], check=True, timeout=600)


def tool_version(binary, args):
    try:
        p = subprocess.run([binary] + args, capture_output=True, text=True,
                           timeout=30)
        return (p.stdout or p.stderr).strip().splitlines()[0][:120]
    except (OSError, subprocess.TimeoutExpired, IndexError):
        return "unknown"


def parse_args(argv=None):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--repo", default=DEFAULT_REPO,
                    help="public repo to sample commits from")
    ap.add_argument("--count", type=int, default=DEFAULT_COUNT,
                    help="commits to benchmark (default 20)")
    ap.add_argument("--workdir", default=None,
                    help="where to clone the test repo "
                         "(default ~/.cache/tinycli/bench/<name>)")
    ap.add_argument("--out", default=None,
                    help="results dir (default bench/results/<timestamp>/)")
    ap.add_argument("--tinycli", default=None,
                    help="tinycli binary (default ./target/release/tinycli)")
    ap.add_argument("--locommit", default="locommit",
                    help="locommit binary (default: locommit on PATH)")
    ap.add_argument("--skip-locommit", action="store_true",
                    help="benchmark tinycli only")
    ap.add_argument("--skip-tinycli", action="store_true",
                    help="benchmark Locommit only")
    ap.add_argument("--model", default=None,
                    help="tinycli model spec for this run (HF id, path, or "
                         "name, e.g. Qwen/Qwen3-1.7B-GGUF/Qwen3-1.7B-Q8_0.gguf). "
                         "Runs `tinycli init --model <spec>` once first; "
                         "locommit always uses its default Qwen3-0.6B")
    ap.add_argument("--critic", action="store_true",
                    help="also run tinycli with --critic (self-critique "
                         "experiment) as a third tool, tinycli+critic")
    ap.add_argument("--max-diff-tokens", type=int, default=6000,
                    help="skip commits whose diff exceeds this (default 6000)")
    ap.add_argument("--timeout", type=int, default=300,
                    help="seconds per generation (default 300)")
    ap.add_argument("--self-test", action="store_true",
                    help="run internal checks; no model, no network")
    return ap.parse_args(argv)


def main(argv=None):
    args = parse_args(argv)

    if args.self_test:
        return self_test()

    repo_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    tinycli_bin = args.tinycli or os.path.join(repo_root, "target", "release", "tinycli")
    if not args.skip_tinycli and not os.path.exists(tinycli_bin):
        print(f"tinycli binary not found: {tinycli_bin}\nBuild it first: just build",
              file=sys.stderr)
        return 2
    if not args.skip_locommit and not shutil.which(args.locommit):
        print("locommit not found on PATH.\n"
              "macOS: brew install veekaybee/tap/locommit\n"
              "Linux: a binary from github.com/veekaybee/locommit-releases",
              file=sys.stderr)
        return 2

    # --model: switch tinycli to the requested model once, before sampling.
    # This downloads the model if needed and changes the active model;
    # the user switches back afterwards with `tinycli model use`.
    model_label = None
    if args.model and not args.skip_tinycli:
        print(f"tinycli: switching to model {args.model} "
              "(downloads it first if needed) …")
        print("note: this changes tinycli's active model; switch back "
              "afterwards with `tinycli model use "
              "Qwen/Qwen3-0.6B-GGUF/Qwen3-0.6B-Q8_0.gguf`")
        try:
            subprocess.run([tinycli_bin, "init", "--model", args.model],
                           check=True, timeout=1800)
        except subprocess.TimeoutExpired:
            print(f"tinycli init --model {args.model} timed out",
                  file=sys.stderr)
            return 2
        except subprocess.CalledProcessError as e:
            print(f"tinycli init --model {args.model} failed "
                  f"(exit {e.returncode})", file=sys.stderr)
            return 2
        model_label = args.model

    name = args.repo.rstrip("/").split("/")[-1].removesuffix(".git")
    workdir = (os.path.abspath(args.workdir) if args.workdir else
               os.path.expanduser(f"~/.cache/tinycli/bench/{name}"))
    workdir = __import__("pathlib").Path(workdir)
    ensure_clone(args.repo, workdir)
    head_before = run_git(workdir, "rev-parse", "HEAD").strip()

    stamp = datetime.now(timezone.utc).strftime("%Y%m%d-%H%M%S")
    outdir = (__import__("pathlib").Path(args.out) if args.out else
              __import__("pathlib").Path(repo_root) / "bench" / "results" / stamp)

    commits, skipped = sample_commits(workdir, args.count, args.max_diff_tokens)
    print(f"sampled {len(commits)} commits ({skipped} skipped as too large, "
          f"binary, or unusable)")
    if not commits:
        print("no usable commits found", file=sys.stderr)
        return 2

    notes = [
        f"tinycli: {tool_version(tinycli_bin, ['--version'])}",
        f"locommit: {tool_version(args.locommit, ['-info']) if not args.skip_locommit else 'skipped'}",
        f"tinycli model: {model_label or 'default (Qwen3-0.6B-Q8_0)'}",
        "locommit model: default Qwen3-0.6B (locommit has no model switching)",
        f"sample: {len(commits)} commits from {args.repo}, "
        f"max diff ~{args.max_diff_tokens} tokens, {skipped} skipped",
        "first run per tool is a warm-up (model/server load) and is not scored",
    ]
    if args.critic:
        notes.append("tinycli+critic: tinycli with --critic (self-critique experiment)")
    rows = []
    tools = []
    if not args.skip_tinycli:
        tools.append(("tinycli", lambda wd, log: run_tinycli(tinycli_bin, wd, log, args.timeout)))
    if not args.skip_tinycli and args.critic:
        tools.append(("tinycli+critic",
                      lambda wd, log: run_tinycli(tinycli_bin, wd, log, args.timeout, critic=True)))
    if not args.skip_locommit:
        tools.append(("locommit", lambda wd, log: run_locommit(args.locommit, wd, log, args.timeout)))

    try:
        for i, commit in enumerate(commits):
            print(f"[{i + 1}/{len(commits)}] {commit['sha'][:12]} "
                  f"{commit['subject'][:60]}")
            stage_commit_diff(workdir, commit["parent"], commit["sha"])
            try:
                for tool, fn in tools:
                    log = str(outdir / f"eval-{tool}-{commit['sha'][:12]}.jsonl")
                    result = fn(workdir, log)
                    if i == 0:
                        print(f"  {tool}: warm-up, {result.wall_ms} ms "
                              f"(not scored)")
                        result = fn(workdir, log)  # real timed run
                    rows.append(score_row(commit, tool, result))
                    status = "FAILED: " + result.error if result.failed else \
                        f"{result.wall_ms} ms: {result.message[:80]}"
                    print(f"  {tool}: {status}")
            finally:
                reset_workdir(workdir)
    finally:
        # Leave the clone where we found it.
        run_git(workdir, "checkout", "-q", head_before)

    summaries = [summarize(rows, t) for t, _ in tools]
    write_outputs(outdir, rows, summaries, args.repo, len(commits), notes, model_label)
    print(f"\nresults in {outdir}")
    for s in summaries:
        if s:
            print(f"{s['tool']}: n={s['n']} ROUGE-1={s['mean_rouge1']} "
                  f"ROUGE-L={s['mean_rougeL']} BLEU-4={s['mean_bleu4']} "
                  f"type-match={s['type_match_rate']} "
                  f"latency mean={s['latency_mean_ms']} ms "
                  f"median={s['latency_median_ms']} ms p90={s['latency_p90_ms']} ms")
    return 0


# --------------------------------------------------------------------------
# self-test (no model, no network)
# --------------------------------------------------------------------------

def self_test():
    failures = []

    def check(name, cond):
        print(("PASS " if cond else "FAIL ") + name)
        if not cond:
            failures.append(name)

    check("rouge1 identical == 1.0",
          rouge1_f1("fix: crash on empty input", "fix: crash on empty input") == 1.0)
    check("rouge1 disjoint == 0.0",
          rouge1_f1("fix: crash on empty input", "docs: rewrite readme") == 0.0)
    check("rouge1 partial in (0, 1)",
          0 < rouge1_f1("fix: crash on empty input", "fix: handle empty input") < 1)
    check("rougeL identical == 1.0",
          rouge_l_f1("feat: add dark mode", "feat: add dark mode") == 1.0)
    check("rougeL disjoint == 0.0",
          rouge_l_f1("feat: add dark mode", "fix: null pointer") == 0.0)
    check("bleu4 identical == 1.0",
          abs(bleu4("fix: crash on empty input", "fix: crash on empty input") - 1.0) < 1e-9)
    check("bleu4 disjoint == 0.0",
          bleu4("fix: crash on empty input", "docs: rewrite readme") == 0.0)
    check("type feat", conventional_type("feat: add thing") == "feat")
    check("type feat(scope)", conventional_type("fix(parser): handle x") == "fix")
    check("type none", conventional_type("Add thing") is None)

    # New flags parse, and the eval-log reader surfaces critic/model fields.
    parsed = parse_args(["--model", "Qwen/Qwen3-1.7B-GGUF/Qwen3-1.7B-Q8_0.gguf", "--critic"])
    check("parse --model", parsed.model == "Qwen/Qwen3-1.7B-GGUF/Qwen3-1.7B-Q8_0.gguf")
    check("parse --critic", parsed.critic is True)
    defaults = parse_args([])
    check("parse defaults", defaults.model is None and defaults.critic is False)
    with tempfile.TemporaryDirectory() as tmp:
        log = os.path.join(tmp, "eval.jsonl")
        with open(log, "w", encoding="utf-8") as f:
            f.write(json.dumps({"message": "feat: x", "latency_ms": 123,
                                "model_file": "Qwen3-1.7B-Q8_0.gguf",
                                "critic_used": True, "critique_verdict": "flawed",
                                "regenerated": True}) + "\n")
        entry = read_eval_log(log)
        check("eval log carries critic/model fields",
              entry is not None and entry["critic_verdict"] == "flawed"
              and entry["regenerated"] is True
              and entry["model_file"] == "Qwen3-1.7B-Q8_0.gguf")

    # Git plumbing on a scratch repo: sample 3 small commits, stage a diff.
    with tempfile.TemporaryDirectory() as tmp:
        repo = os.path.join(tmp, "repo")
        os.mkdir(repo)
        run_git(repo, "init", "-q")
        run_git(repo, "config", "user.email", "t@t.t")
        run_git(repo, "config", "user.name", "t")
        for n in range(4):
            with open(os.path.join(repo, "f.txt"), "a", encoding="utf-8") as f:
                f.write(f"line {n}\n")
            run_git(repo, "add", "f.txt")
            run_git(repo, "commit", "-qm", f"feat: add line {n}")
        sampled, skipped = sample_commits(repo, 3, 6000)
        check("sampler finds 3 commits (root has no parent to diff)",
              len(sampled) == 3 and skipped == 0)
        c = sampled[0]
        diff_text = stage_commit_diff(repo, c["parent"], c["sha"])
        staged = run_git(repo, "diff", "--cached", "--stat")
        check("staged diff is non-empty", bool(staged.strip()) and bool(diff_text.strip()))
        reset_workdir(repo)
        check("reset clears the index",
              run_git(repo, "diff", "--cached", "--stat").strip() == "")

    print(f"\n{len(failures)} failures" if failures else "\nall self-tests passed")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())

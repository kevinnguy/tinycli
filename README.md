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

Design sketch only — nothing is built yet. The full plan, including the
architecture, the comparison against Locommit, and the open decisions, is
in [PLAN.md](PLAN.md). The first task — commit messages, a close
replication of Locommit — has its own plan in
[tasks/commit.md](tasks/commit.md).

## License

MIT — see [LICENSE](LICENSE).

# tinycli task shortcuts. Requires `just` (brew install just / cargo install just).
# See README.md for build prerequisites (Rust, cmake, libclang).
# Run `just` with no arguments to list recipes.

# List available recipes
default:
    just --list

# Build the release binary
build:
    cargo build --release

# Build the debug binary
dev:
    cargo build

# Type-check without producing a binary
check:
    cargo check

# Run the test suite
test:
    cargo test

# Format code (writes changes)
fmt:
    cargo fmt

# Check formatting without writing changes
fmt-check:
    cargo fmt --check

# Lint with clippy, warnings as errors
lint:
    cargo clippy --all-targets -- -D warnings

# Check, lint, format-check, and test
ci: check lint fmt-check test

# Run the release binary with arguments (builds first if needed)
run *args:
    cargo run --release -- {{args}}

# Download/cache the default model and smoke-test it
init:
    cargo run --release -- init

# Generate a commit message in the current repo
commit *args:
    cargo run --release -- commit {{args}}

# Stop the background model server
stop:
    cargo run --release -- serve stop

# Benchmark the commit task against Locommit (see bench/README.md)
bench *args:
    python3 bench/commit_bench.py {{args}}

# Remove build artifacts
clean:
    cargo clean

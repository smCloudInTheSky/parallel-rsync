#!/usr/bin/env bash
# Run the same validation locally and in CI.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo not found; install a Rust toolchain first" >&2
  exit 1
fi

if ! command -v rsync >/dev/null 2>&1; then
  echo "error: rsync not found; install rsync before running the test suite" >&2
  exit 1
fi

if ! cargo fmt --version >/dev/null 2>&1; then
  echo "error: rustfmt is required; run 'rustup component add rustfmt'" >&2
  exit 1
fi

if ! cargo clippy --version >/dev/null 2>&1; then
  echo "error: clippy is required; run 'rustup component add clippy'" >&2
  exit 1
fi

version="$(
  awk '
    /^\[/ { section = $0 }
    section == "[package]" && /^version[[:space:]]*=/ {
      line = $0
      sub(/^[^"]*"/, "", line)
      sub(/".*$/, "", line)
      print line
      exit
    }
  ' Cargo.toml
)"
if [[ -z "$version" ]]; then
  echo "error: could not read the package version from Cargo.toml" >&2
  exit 1
fi

echo "==> cargo fmt --check"
cargo fmt --all -- --check

echo "==> cargo clippy"
cargo clippy --all-targets --locked -- -D warnings

echo "==> cargo test"
cargo test --all-targets --locked

echo "==> cargo build --release"
cargo build --release --locked

echo "==> smoke test release binary"
binary="target/release/prsync"
if [[ ! -x "$binary" ]]; then
  echo "error: expected release binary at $binary" >&2
  exit 1
fi
version_output="$("$binary" version)"
if [[ "$version_output" != *"$version"* ]]; then
  echo "error: release binary reported unexpected version: $version_output" >&2
  exit 1
fi
"$binary" --help >/dev/null

echo "validate: all checks passed (prsync $version)"

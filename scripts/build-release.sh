#!/usr/bin/env bash
# Build and package prsync release archives for one or more Rust targets.
#
# Usage: scripts/build-release.sh [target ...]
#
# With no arguments the host target is used. Archives are written to dist/ as
# prsync-<version>-<target>.tar.gz, each containing a top-level directory with
# the binary, README.md, and LICENCE.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if ! command -v cargo >/dev/null 2>&1; then
  echo "error: cargo not found; install a Rust toolchain first" >&2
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

if [[ $# -gt 0 ]]; then
  targets=("$@")
else
  host="$(rustc -vV | awk '/^host: / { print $2 }')"
  if [[ -z "$host" ]]; then
    echo "error: could not determine the host target from rustc -vV" >&2
    exit 1
  fi
  targets=("$host")
fi

dist="$repo_root/dist"
mkdir -p "$dist"

stages=()
cleanup() {
  if ((${#stages[@]} > 0)); then
    rm -rf "${stages[@]}"
  fi
}
trap cleanup EXIT

archives=()
for target in "${targets[@]}"; do
  if command -v rustup >/dev/null 2>&1; then
    installed_targets="$(rustup target list --installed)"
    if ! grep -qxF "$target" <<< "$installed_targets"; then
      echo "==> installing Rust target $target"
      rustup target add "$target"
    fi
  fi

  echo "==> cargo build --release --locked --target $target"
  cargo build --release --locked --target "$target"

  binary="target/$target/release/prsync"
  if [[ ! -x "$binary" ]]; then
    echo "error: expected binary not found: $binary" >&2
    exit 1
  fi

  archive_name="prsync-$version-$target"
  stage="$(mktemp -d "${TMPDIR:-/tmp}/prsync-release.XXXXXX")"
  stages+=("$stage")
  mkdir -p "$stage/$archive_name"
  cp "$binary" "$stage/$archive_name/prsync"
  cp README.md LICENCE "$stage/$archive_name/"

  archive="$dist/$archive_name.tar.gz"
  # COPYFILE_DISABLE keeps bsdtar on macOS from adding AppleDouble metadata.
  COPYFILE_DISABLE=1 tar -czf "$archive" -C "$stage" "$archive_name"
  archives+=("$archive")
done

echo "==> built archives"
for archive in "${archives[@]}"; do
  echo "  ${archive#"$repo_root"/}"
done

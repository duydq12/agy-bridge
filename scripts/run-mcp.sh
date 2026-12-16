#!/bin/sh
# Starts the claude-agy MCP server for the Claude Code plugin. A cloned plugin has no binary yet,
# so build it once (std-only Rust, no network needed after the toolchain is installed).
# stdout carries the MCP protocol: every message of this script goes to stderr.
set -eu
root="$(cd "$(dirname "$0")/.." && pwd)"
bin="$root/target/release/claude-agy"
if [ ! -x "$bin" ]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "claude-agy: no binary at $bin and cargo is not installed. Install Rust (https://rustup.rs, 1.89+) and restart, or build it yourself: cargo build --release" >&2
    exit 1
  fi
  echo "claude-agy: building $bin (first start only)..." >&2
  (cd "$root" && cargo build --release --locked --quiet --target-dir "$root/target") >&2
fi
exec "$bin" mcp

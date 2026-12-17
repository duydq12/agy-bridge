#!/bin/sh
# Starts the agy-bridge MCP server for the Claude Code plugin. A cloned plugin has no binary yet,
# so build it once (std-only Rust, no network needed after the toolchain is installed).
# stdout carries the MCP protocol: every message of this script goes to stderr.
set -eu
root="$(cd "$(dirname "$0")/.." && pwd)"
bin="$root/target/release/agy-bridge"
if [ ! -x "$bin" ]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "agy-bridge: no binary at $bin and cargo is not installed. Install Rust (https://rustup.rs, 1.89+) and restart, or build it yourself: cargo build --release" >&2
    exit 1
  fi
  echo "agy-bridge: building $bin (first start only)..." >&2
  (cd "$root" && cargo build --release --locked --quiet --target-dir "$root/target") >&2
fi
# The plugin passes the plan the user picked at install time (userConfig). An empty value or a placeholder that was
# never filled in (starts with "$") means "not configured": use the default (pro). Any other value is validated by the binary.
case "${AGY_BRIDGE_PLAN:-}" in
  ''|'$'*) unset AGY_BRIDGE_PLAN ;;
esac
exec "$bin" mcp

#!/bin/sh
# Starts the agy-bridge MCP server for the Claude Code plugin. A cloned plugin has no binary yet,
# so build it once (std-only Rust, no network needed after the toolchain is installed).
# stdout carries the MCP protocol: every message of this script goes to stderr.
set -eu
root="$(cd "$(dirname "$0")/.." && pwd)"
bin="$root/target/release/agy-bridge"
# The plugin passes the plan the user picked at install time (userConfig). An empty value or a placeholder that was
# never filled in (starts with "$") means "not configured": use the default (pro). Any other value is validated by the binary.
case "${AGY_BRIDGE_PLAN:-}" in
  ''|'$'*) unset AGY_BRIDGE_PLAN ;;
esac
if [ -x "$bin" ]; then
  exec "$bin" mcp
fi
if ! command -v cargo >/dev/null 2>&1; then
  echo "agy-bridge: no binary at $bin and cargo is not installed. Install Rust (https://rustup.rs, 1.89+) and restart, or build it yourself: cargo build --release" >&2
  exit 1
fi
# First start of this version: Claude Code gives a server only 30 s to answer `initialize`, and a build can take longer. So read the
# first request, answer `initialize` here at once, build, then start the real server with that same request replayed (it does not
# answer it a second time). Anything else that arrives meanwhile waits in the pipe.
IFS= read -r first || exit 0
answered=0
case "$first" in
  *'"initialize"'*)
    id=$(printf '%s' "$first" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\("[^"]*"\|[0-9][0-9]*\).*/\1/p')
    ver=$(printf '%s' "$first" | sed -n 's/.*"protocolVersion"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
    if [ -n "$id" ]; then
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"%s","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"agy-bridge","version":"starting"}}}\n' "$id" "${ver:-2024-11-05}"
      answered=1
    fi
    ;;
esac
echo "agy-bridge: building $bin (first start only)..." >&2
(cd "$root" && cargo build --release --locked --quiet --bin agy-bridge --target-dir "$root/target") >&2
if [ "$answered" = 1 ]; then
  export AGY_BRIDGE_SKIP_INIT_REPLY=1
fi
{ printf '%s\n' "$first"; cat; } | "$bin" mcp

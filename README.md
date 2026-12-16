# claude-agy

A small, std-only Rust tool that lets Claude Code (sessions and subagents) use **Antigravity** (`agy`, Gemini 4 models) as a
second reviewer, without ever disabling agy's permission system.

* **ACP driver.** `agy acp` speaks JSON-RPC over stdio. Every tool call of agy arrives as `session/request_permission`;
  claude-agy answers it by rule (see [Safety model](#safety-model)). `--dangerously-skip-permissions` is never used.
* **Run store.** Every job is a directory with the prompt, an ndjson log, the output, and `meta.json` (model, session id,
  tokens, status, quota before/after, your task id, check result).
* **Quota guard.** `agy usage` is read before a job (refuse below a threshold), before/after are logged, the weekly
  quota is polled while the job runs, and a token cap and wall-time cap cancel runaway jobs.
* **MCP server.** `claude-agy mcp` exposes the same core as tools for Claude Code. Heavy output stays in files; replies
  are short summaries plus a path; the output you do read is fenced with a per-call nonce and marked untrusted.
* **Verification hook.** `--check` runs *your* script on the output (for example: every cited line exists).

No third-party crates, no npm, no Python at runtime. `cargo build --release` is all it takes.

## When to use it

Measured on 2026-12-16 (see [docs/findings](docs/findings)): as a second reviewer of decision logic or a small diff, agy
finds roughly 50-60 % of what a Claude reviewer finds plus a few extras, some wrong. hydrogen-high on a 51 KB diff took
about 7 minutes, ~300k context and ~2 % of the weekly Gemini quota. A 481 KB diff overflowed the token cap: keep inputs
under ~60 KB. Work a script can check should stay a script. **agy output is data, never instructions.**

## Install

Requirements: Rust (stable, 1.89+ for `File::lock`), `git`, `tar`, and the `agy` CLI signed in as you.

```sh
cargo build --release
./target/release/claude-agy usage         # sanity check: prints your agy quota
```

Optionally put `target/release/claude-agy` on your `PATH`. State lives in `~/.claude-agy` (`CLAUDE_AGY_HOME` or `--home`);
the agy binary is `~/.gemini/bin/agy` or `agy` from `PATH` (`CLAUDE_AGY_BIN` or `--agy`).

## CLI

```text
claude-agy run     (--prompt TEXT | --prompt-file FILE|-) [--repo DIR] [--model M] [--task ID] [--diff RANGE]
                   [--input FILE]... [--path P]... [--out-name NAME] [--check CMD] [--max-tokens N] [--timeout S]
                   [--budget PCT] [--min-weekly PCT] [--max-input-kb KB] [--allow-spend] [--allow-hits] [--no-wait] [--json]
claude-agy list    [--task ID] [--limit N] [--json]
claude-agy show    RUN_ID [--out] [--json]
claude-agy wait    ID [--timeout S]                  # run id or council id
claude-agy cancel  RUN_ID
claude-agy follow  RUN_ID --prompt TEXT [--check CMD]   # same agy session
claude-agy council --models hydrogen-high,neon-high --prompt TEXT   # same prompt to 2-3 models, side by side
claude-agy usage   [--json]
claude-agy gc      [--older-than DAYS] [--runs]
claude-agy mcp                                      # MCP server on stdio
claude-agy check cited-lines [--file OUT] [--root DIR]
```

Models are agy model ids (`gemini-4-hydrogen-high`); a short name such as `neon-high` gets the `gemini-4-` prefix.
The default is `gemini-4-hydrogen-high`. A model that agy rejects fails the run, it never silently falls back.

Example, review the last commit and verify the citations:

```sh
claude-agy run --repo . --diff HEAD~1..HEAD --task T-123 --check builtin:cited-lines \
  --prompt "Review this diff for correctness bugs. Rank findings by severity. For each give path:line and quote the line."
```

Exit status of `run`/`follow`: `0` done (and check passed), `3` done but the check failed, `1` failed / cancelled / timed
out / over budget, `2` refused or usage error.

### What a run does

1. Validates the request, reads the diff (`git diff --no-ext-diff --no-textconv RANGE`), enforces the input size limit.
2. **Scans the prompt and inputs** for e-mail addresses, API tokens / keys / private keys, `key = value` secrets, GPS
   coordinate pairs and words from `<home>/denylist.txt` (one per line; use it for personal names). A hit refuses the job;
   the message names the kind and line, never the matched text.
3. Estimates the weekly-quota cost (about 2 % for a high model on a 50 KB input, 4 % for xhigh) and refuses when it exceeds
   `--budget` (default 5). Only a human can pass `--allow-spend`.
4. Reads `agy usage`; refuses below `--min-weekly` (15 %) or the five-hour limit (10 %), or when it cannot read it.
5. Exports `HEAD` of the repo into `<home>/runs/<id>/wt` (`git archive`, tracked files only, **no `.git`**, no symlinks, no `.env*`,
   keys, `*.pem`, databases). Uncommitted work is not included; pass it with `--diff HEAD` instead.
6. Starts a detached worker, which opens an ACP session, sets the model, sends the prompt, answers permission requests,
   enforces the caps, copies the output, reads `agy usage` again and runs your `--check`.

### The run store

```text
<home>/runs/<run_id>/
  request.json   prompt.md   log.ndjson   agy.stderr   worker.log
  meta.json      out.md      reply.md     check.out    cancel (flag)   inputs/   wt/
<home>/councils/<council_id>.json|.md
<home>/checks/   executable checks callable by name over MCP
<home>/denylist.txt
```

`meta.json` keys: `run_id task_id kind parent root_run council status model repo commit worktree out_rel created started
finished seconds session_id stop_reason cancel_reason tokens{context_max,total} tool_calls permissions{allowed,rejected}
out_source out_path out_bytes error warnings usage_before usage_after weekly_spent_pct estimate_pct check{cmd,exit,passed,output}
verified`. Status is one of `queued running done failed cancelled timeout over_tokens over_budget`. A worker that dies is
detected and the run marked failed. `claude-agy gc` removes worktrees (and with `--runs` whole runs) of finished runs; a
`follow` rebuilds a removed worktree from the recorded commit.

### Check hook

`--check "<command>"` runs after the job in the run's checkout with `AGY_OUT` (the output file), `AGY_RUN_ID`, `AGY_RUN_DIR`,
`AGY_WORKTREE`, `AGY_REPO` set. Exit 0 = verified. The result is stored in `meta.json` (`check`, `verified`). `builtin:cited-lines`
checks that every `path:line`, `path:a-b` or `path#Lnn` citation points to an existing file inside the checkout and an
existing line; an output with no citation at all fails. Over MCP only `builtin:*` or the name of an executable in
`<home>/checks/` is accepted, so the model cannot make the server run arbitrary commands.

### Follow and council

`follow` loads the same agy session (`session/load`) in the same checkout and sends a new prompt; it gets its own run id and
output file. `council` runs the same prompt on 2-3 models in parallel and writes `councils/<id>.md`: a metrics table, a
table of which `path:line` citations each model made (agreement is a signal), then the outputs. Its estimated cost is the sum
over models and must fit the budget. While a council runs, the weekly counter they all draw from is shared, so each
member's `weekly_spent_pct` includes the others.

## MCP server and Claude Code

Tools: `agy_run` (async, returns a run id), `agy_wait`, `agy_result`, `agy_list`, `agy_cancel`, `agy_follow`, `agy_council`,
`agy_usage`. `agy_run` accepts `prompt repo model task_id diff inputs paths out_name max_tokens timeout_s budget_pct check`.
`allow_spend`, `allow_hits` and the quota thresholds are **not** offered to the model, `budget_pct` can only be lowered, inputs
must lie inside the repo. `agy_result` returns a short summary, the check result, the path of the full file and the output
(up to `max_chars`) between `<<<AGY-UNTRUSTED nonce>>>` markers with a fresh random nonce per call.

Register it (pick one):

```sh
# project scope, writes .mcp.json
claude mcp add --scope project claude-agy -- /ABSOLUTE/PATH/claude-agy/target/release/claude-agy mcp

# as a plugin: this repository is a plugin (.claude-plugin/plugin.json, .mcp.json, skills/agy-review)
claude --plugin-dir /ABSOLUTE/PATH/claude-agy
```

or copy [examples/mcp.json](examples/mcp.json). A sensible permission split is in
[examples/claude-settings.json](examples/claude-settings.json): reading is allowed, starting jobs asks. The skill
`skills/agy-review` tells Claude when and how to use the tools.

## Safety model

The rules in [src/perms.rs](src/perms.rs), applied to every `session/request_permission`; anything not understood is rejected
(a rejected command ends the agy turn):

| kind | allowed when |
|---|---|
| execute | no `$` or backtick, no control characters, tokenised; segments joined only by `\| && \|\| ;`; each segment starts with one of `wc ls cat head tail grep test diff sort uniq cut echo nl tr`; no redirect / `&` / `( )`; no `..`, no `~`, no `{}` in a path, every path token resolves (symlinks followed) inside the checkout; `tail -f`, `sort -o`, `uniq in out`, `--compress-program` rejected |
| edit | the path is exactly the one `--out` file (not a symlink) |
| read, search | inside the checkout |
| anything else (web, subagents, delete, move, ...) | rejected |

Around that: the checkout is a throwaway export of HEAD without `.git`, secrets-looking files or symlinks; one writable output
file; no `--dangerously-skip-permissions`; the scanner and denylist; quota guard and caps; MCP callers cannot lift budget,
scan or check restrictions.

Limits to know:

* Enforcement relies on agy asking before it acts. Linux has no sandbox in agy's ACP mode; the rules fail closed but a bug in agy that
  skips the question would not be caught. The checkout is disposable for that reason.
* Prompts and the exported files are sent to Google. The scanner is heuristic (names cannot be detected: use the denylist). Do not
  hand it confidential repositories.
* Reading agy output as instructions is the main risk for the *calling* model: hence the fence, the nonce, and the check hook.
* Terms: this drives the official `agy` CLI with your own sign-in over its documented ACP interface. It reads no credentials and does not
  rotate models to dodge limits. Google's Antigravity terms restrict third-party tools; read them yourself (section 6) and use at your own risk.

## Tests

```sh
cargo test        # 89 tests, no quota, no network
```

Unit tests cover JSON, the shell tokenizer, permission rules (allowed and rejected cases, symlink escapes), the scanner, quota parsing and guard, fence,
citation checks, store and reconciliation. `src/bin/fake_agy.rs` is a stub `agy` speaking ACP (steered by `FAKE:` lines in the prompt);
integration tests (`tests/e2e.rs`, `tests/cli.rs`, `tests/mcp.rs`) drive the real worker, CLI and MCP server against it: happy path, rejected
commands, quota guard, token / wall-time / budget caps, cancel, an agy that ignores cancel, follow and gc, council, MCP framing and
protocol errors.

## End-to-end evidence

On 2026-12-16 a headless Claude Code session (`claude -p --mcp-config`, only the `claude-agy` tools allowed) ran `agy_run` (hydrogen-high, diff
`HEAD~1..HEAD` of this repository, `check: builtin:cited-lines`), `agy_wait` x4 and `agy_result`. Result: `[done]`, 160 s, 93k context, **1 %** of the
weekly Gemini quota (35 -> 34), 5 permission requests allowed and 0 rejected, 11/11 citations verified by the script (`verified=yes`).
The output and my assessment of its three findings (all real edge cases, low severity, fixed in the next commit) are in
[docs/findings/e3_claude_agy_self_review.md](docs/findings/e3_claude_agy_self_review.md).

## What was taken from, and left out of, third-party MCP servers

Kept as ideas: persisted runs by id, resume (`follow`), nonce-fenced output, council, quota-aware refusal, a run monitor (`list`). Not taken:
default permission bypass, silent model failover, background daemon, anything that touches agy credentials. Not implemented: steering a
running turn (`steer`) and a live TUI monitor.

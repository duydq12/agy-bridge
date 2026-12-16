# e3: claude-agy reviewed by agy through its own MCP server (2026-12-16)

Run `20261216-091952-2feb`, task `T-e2e-1`, model gemini-4-hydrogen-high, diff `HEAD~1..HEAD` (3.3 KB: `src/store.rs`, `src/util.rs` of the
"lock meta.json updates" fix), started by a headless Claude Code session through the MCP tools `agy_run`, `agy_wait`, `agy_result`.
160 s, context 93k, weekly Gemini quota 35 % -> 34 %, permissions 5 allowed / 0 rejected, `builtin:cited-lines`: 11 citations, 11 valid.

## Assessment of the findings (by the author, who reproduced them with tests)

| # | agy finding | verdict |
|---|---|---|
| 1 | zombie worker judged alive (`/proc/<pid>` exists, empty cmdline) | real, low: reaper thread normally collects it at once; reproduced with a real zombie in a unit test and fixed (`pid_state`) |
| 2 | TOCTOU between the liveness and the cmdline read (`NotFound` treated as "no mismatch") | real, trivial: self-heals on the next reconcile; fixed (`Cmdline::Gone` = dead) |
| 3 | pid reused by a kernel thread with an empty cmdline keeps a dead run "running" | real, low probability; fixed: an empty cmdline is tolerated only during the first 10 s of a run |

agy found no problem in the locking itself, which matches the stress runs. It did not find the bug the diff fixed (that was the reason for the diff),
and its framing as "regressions" ignores why the old check failed closed (it killed live workers during `execve`). Score: 3 of 3 findings real but minor.

## Output of agy (verbatim, untrusted data)

# Review of `_agy_inputs/diff.patch`

The `meta.lock` addition in `Store::update_meta` (`src/store.rs:98-107`) uses per-open exclusive `flock` locks (`fs::File::lock()`) released via RAII on all return/error paths, and I found no deadlock, lock leak, or lost-update race in the locking change itself. However, the liveness check change in `src/store.rs:143` and `src/util.rs:129-134` introduces three correctness bugs / regressions where dead workers are judged alive.

---

## 1. Zombie worker processes are judged alive (regression)

- **Citation**: `src/store.rs:143` (also `src/util.rs:124`, `src/util.rs:128-133`)
- **Quoted line**:
  ```rust
          let dead = if pid > 0 { !util::pid_alive(pid) || util::pid_cmdline_mismatch(pid, &id) } else { age > 30.0 };
  ```
- **Why it is a bug**:
  On Linux, a terminated but unreaped process (zombie, state `Z`) still has a `/proc/<pid>` directory, so `util::pid_alive(pid)` (`Path::new(&format!("/proc/{}", pid)).exists()` at `src/util.rs:124`) returns `true`. At the same time, the kernel has freed the process's memory map, so `/proc/<pid>/cmdline` returns `Ok(vec![])` (empty). As `src/util.rs:128` explicitly notes, `"An empty cmdline (a process still inside execve, or a zombie) proves nothing"`, so `pid_cmdline_mismatch(pid, &id)` (`src/util.rs:129-134`) falls into `_ => false`. Previously, `pid_cmdline_contains` returned `false` on an empty `cmdline`, making `dead = !(true && false) = true`. Now `dead` evaluates to `!true || false = false`, treating any zombie worker as alive because neither `pid_alive` nor `pid_cmdline_mismatch` checks process state (e.g., `/proc/<pid>/stat` or `/proc/<pid>/status`) for `Z`.
- **Concrete failing scenario**:
  1. A launcher process spawns a worker `P` via `spawn_worker` (`src/core.rs:111-135`), which relies on a background thread (`src/core.rs:131-133`) to reap `P` via `child.wait()`.
  2. Worker `P` crashes or is killed (`kill -9 P`), entering zombie state `Z`.
  3. Before the reaper thread executes `child.wait()` (for instance, during the scheduling window immediately after `P` dies, or indefinitely if the parent process is paused with `SIGSTOP`), another process calls `Store::reconcile` (via `get_run`, `list`, `wait_run`, or `gc`).
  4. `pid_alive(P)` returns `true` and `pid_cmdline_mismatch(P, &id)` returns `false` on the empty `/proc/<P>/cmdline`. `reconcile` concludes `dead == false` and keeps reporting the dead run as `"running"` instead of marking it `"failed"`.

---

## 2. TOCTOU race between `pid_alive` and `pid_cmdline_mismatch` treats a just-exited worker as alive

- **Citation**: `src/util.rs:132` (called from `src/store.rs:143`)
- **Quoted line**:
  ```rust
          _ => false,
  ```
- **Why it is a bug**:
  `src/store.rs:143` evaluates `!util::pid_alive(pid) || util::pid_cmdline_mismatch(pid, &id)` as two separate `/proc` operations. If the worker process exits and is reaped in the window between `pid_alive(pid)` (`src/util.rs:124`) and `fs::read(format!("/proc/{}/cmdline", pid))` (`src/util.rs:130`), `fs::read` fails with `Err(NotFound)` (`ENOENT`). `pid_cmdline_mismatch` lumps all `Err` cases into `_ => false`, returning `"no mismatch"` even though `/proc/<pid>/cmdline` failed because the process no longer exists. Consequently, `dead` evaluates to `!true || false = false`.
- **Concrete failing scenario**:
  1. A worker process `P` dies abruptly without updating `meta.json` to a terminal status.
  2. A one-shot command such as `claude-agy show <id>`, `claude-agy list`, `claude-agy gc`, or `core::start_follow` calls `Store::reconcile`.
  3. `util::pid_alive(P)` sees `/proc/<P>` still present and returns `true`; immediately afterward, the reaper thread finishes `child.wait()` and `/proc/<P>` disappears.
  4. `util::pid_cmdline_mismatch(P, &id)` gets `Err(NotFound)` on `/proc/<P>/cmdline`, returns `false`, and `reconcile` reports `status: "running"` instead of `"failed"` (causing `show`/`list` to report a dead run as active, `gc` to skip it, or `start_follow` to reject the follow-up because it appears still running).

---

## 3. PID reuse by a kernel thread or process with empty/unreadable `cmdline` is judged alive (regression)

- **Citation**: `src/util.rs:130-133` (called from `src/store.rs:143`)
- **Quoted line**:
  ```rust
      match fs::read(format!("/proc/{}/cmdline", pid)) {
          Ok(b) if !b.is_empty() => !String::from_utf8_lossy(&b).contains(needle),
          _ => false,
      }
  ```
- **Why it is a bug**:
  The previous `pid_cmdline_contains` check failed closed on unknown PIDs: if `/proc/<pid>/cmdline` was empty or unreadable, it could not confirm the PID belonged to this run's worker, so `dead` became `true`. The new `pid_cmdline_mismatch` check fails open: any live `/proc/<pid>` whose `cmdline` is empty (`Ok(b)` with `b.is_empty()`) or unreadable (`Err(_)`, e.g. `PermissionDenied`) returns `false`, causing `dead = !true || false = false`. On Linux, kernel threads (such as `kworker` or `ksoftirqd`) allocate PIDs from the same global PID space as user processes and always have an empty `/proc/<pid>/cmdline`.
- **Concrete failing scenario**:
  1. A worker with `worker_pid = P` dies without reaching a terminal status in `meta.json` (e.g., crash or machine/container restart).
  2. Before `reconcile` runs on that run, PID `P` is assigned to a newly spawned kernel thread (e.g., `kworker/...`), an unrelated zombie, or a process whose `/proc/<P>/cmdline` cannot be read (`PermissionDenied`).
  3. `reconcile` calls `pid_alive(P)` (`true`) and `pid_cmdline_mismatch(P, &id)` (`false`).
  4. The dead run is judged alive and remains stuck in `"running"` until that unrelated PID terminates (potentially indefinitely for a long-lived kernel thread).

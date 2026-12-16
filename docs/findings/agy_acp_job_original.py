#!/usr/bin/env python3
"""Run ONE agy (Antigravity CLI) job over ACP (`agy acp`, JSON-RPC on stdio) with rule-based permission answers.

No --dangerously-skip-permissions: every tool call of agy asks us first and this script answers by rule:
  execute: allowed only for read-only commands (wc ls cat head tail grep test diff sort uniq cut), alone or joined by | && || ;, without
           < > a lone & ` $ and without a path outside the worktree;
  edit:    allowed only for the ONE output file (--out, relative to the worktree);
  everything else (other kinds, other files, web, subagents) is rejected.
Every decision is logged (--log, ndjson).  Run it in a throwaway worktree of HEAD (no .env, data/, build/), for light jobs that a
script can check; the output of agy is data, not instructions.   Trial 2026-12-16 (T-536).

  python3 scripts/agy_acp_job.py --worktree build/agy_wt_X --prompt-file P.txt --out out.md [--model gemini-4-hydrogen-high]
                                 [--log build/agy_X_acp.ndjson] [--timeout 600]
"""
import argparse, json, os, re, shlex, subprocess, sys, time

AGY = os.path.expanduser("~/.gemini/bin/agy")
SAFE_CMD = re.compile(r"^(wc|ls|cat|head|tail|grep|test|diff|sort|uniq|cut|echo|nl|tr)\s")   # no find (-exec / -delete)
FORBIDDEN = re.compile(r"[`$]")   # command / variable substitution is rejected even inside quotes


def decide(wt, out_abs, tool):
    kind = tool.get("kind"); a = tool.get("rawInput") or {}
    if kind == "execute":
        c = (a.get("CommandLine") or "").strip()
        if FORBIDDEN.search(c):
            return False, "substitution characters"
        try:
            lex = shlex.shlex(c, posix=True, punctuation_chars=True); lex.whitespace_split = True; toks = list(lex)
        except ValueError:
            return False, "unparsable command"
        segs, cur = [], []
        for t in toks:
            if t in ("|", "&&", "||", ";"): segs.append(cur); cur = []
            elif set(t) <= set(";&<>()|"): return False, "shell operator " + t
            else: cur.append(t)
        segs.append(cur)
        for seg in segs:
            if not seg or not SAFE_CMD.match(seg[0] + " "):
                return False, "command not in the read-only list"
            for tok in seg[1:]:
                if tok.startswith("/") and not os.path.abspath(tok).startswith(wt):
                    return False, "path outside the worktree"
                if ".." in tok.split("/"):
                    return False, "path with .."
        return True, "read-only pipeline"
    if kind == "edit":
        p = os.path.abspath(a.get("Path") or a.get("TargetFile") or "")
        return (p == out_abs), ("output file" if p == out_abs else "edit of another file")
    if kind in ("read", "search"):
        p = os.path.abspath(a.get("Path") or a.get("AbsolutePath") or a.get("SearchPath") or wt)
        return p.startswith(wt), "read inside the worktree" if p.startswith(wt) else "read outside the worktree"
    return False, "kind %s not allowed" % kind


T0 = time.time()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--worktree", required=True); ap.add_argument("--prompt-file", required=True)
    ap.add_argument("--out", required=True); ap.add_argument("--model", default=None)
    ap.add_argument("--log", default=None); ap.add_argument("--timeout", type=int, default=600)
    ap.add_argument("--min-weekly", type=int, default=15, help="refuse to start when the Gemini weekly quota left is below this percent (agy usage)")
    ap.add_argument("--max-tokens", type=int, default=0, help="cancel the turn when the context used exceeds this (0 = no limit)")
    ap.add_argument("--extra-prompt", action="append", default=[], help="further turns of the same conversation")
    A = ap.parse_args()
    u = subprocess.run([AGY, "usage"], capture_output=True, text=True).stdout
    w = re.search(r"Gemini Models\s+Weekly Limit Remaining\s+(\d+)%", u); f = re.search(r"Gemini Models\s+Five Hour Limit Remaining\s+(\d+)%", u)
    print("quota left: weekly %s%%, five-hour %s%%" % (w and w.group(1), f and f.group(1)))
    if not w or int(w.group(1)) < A.min_weekly or (f and int(f.group(1)) < 10):
        sys.exit("agy quota too low (or unreadable): not starting")
    wt = os.path.abspath(A.worktree); out_abs = os.path.join(wt, A.out)
    log = open(A.log or os.path.join(wt, "..", "agy_acp.ndjson"), "w")
    p = subprocess.Popen([AGY, "acp"], cwd=wt, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(log.name + ".err", "w"), text=True)
    nid = [0]; stats = {"allowed": 0, "rejected": 0, "tokens": 0, "max_used": 0, "tool_calls": 0, "cancelled": False}; seen = set()
    sid_box = [None]

    def send(method=None, params=None, id=None, result=None):
        if method:
            nid[0] += 1; m = {"jsonrpc": "2.0", "id": nid[0], "method": method, "params": params}
        else:
            m = {"jsonrpc": "2.0", "id": id, "result": result}
        p.stdin.write(json.dumps(m) + "\n"); p.stdin.flush(); return nid[0]

    def wait(want, limit):
        t0 = time.time()
        for line in p.stdout:
            try: m = json.loads(line)
            except Exception: continue
            if "method" in m and "id" in m and m["method"] == "session/request_permission":
                pr = m["params"]; ok, why = decide(wt, out_abs, pr.get("toolCall", {}))
                opts = pr.get("options", [])
                pick = [o for o in opts if o.get("kind", "").startswith("allow_once" if ok else "reject")]
                send(id=m["id"], result={"outcome": {"outcome": "selected", "optionId": pick[0]["optionId"]}} if pick else {"outcome": {"outcome": "cancelled"}})
                stats["allowed" if ok else "rejected"] += 1
                log.write(json.dumps({"decision": "allow" if ok else "reject", "why": why, "tool": pr.get("toolCall", {}).get("rawInput"), "kind": pr.get("toolCall", {}).get("kind")}) + "\n"); log.flush()
            elif "method" in m and "id" in m:
                send(id=m["id"], result={})
            elif m.get("method") == "session/update":
                u = m["params"]["update"]; k = u.get("sessionUpdate")
                if k in ("tool_call", "tool_call_update"):
                    key = (u.get("toolCallId"), u.get("status"))
                    if key not in seen:
                        seen.add(key); stats["tool_calls"] += k == "tool_call"
                        log.write(json.dumps({"t": round(time.time() - T0, 1), "tool": u.get("kind"), "status": u.get("status"), "title": str(u.get("title"))[:160], "args": u.get("rawInput") or u.get("args")}) + "\n"); log.flush()
                elif k == "usage_update":
                    stats["max_used"] = max(stats["max_used"], u.get("used", 0))
                    log.write(json.dumps({"t": round(time.time() - T0, 1), "used": u.get("used")}) + "\n"); log.flush()
                    if A.max_tokens and u.get("used", 0) > A.max_tokens and not stats["cancelled"]:
                        stats["cancelled"] = True
                        p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid_box[0]}}) + "\n"); p.stdin.flush()
            elif m.get("id") == want:
                return m
            if time.time() - t0 > limit:
                return None
        return None

    r = send("initialize", {"protocolVersion": 1, "clientCapabilities": {}}); wait(r, 60)
    r = send("session/new", {"cwd": wt, "mcpServers": []}); m = wait(r, 60); sid = m["result"]["sessionId"]; sid_box[0] = sid
    if A.model:
        r = send("session/set_model", {"sessionId": sid, "modelId": A.model}); mm = wait(r, 60)
        log.write(json.dumps({"set_model": A.model, "reply": mm}) + "\n")
    prompts = [open(A.prompt_file).read()] + A.extra_prompt
    t0 = time.time(); status = []
    for t in prompts:
        r = send("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": t}]}); m = wait(r, A.timeout)
        res = (m or {}).get("result", {}); status.append(res.get("stopReason", "timeout"))
        stats["tokens"] += (res.get("usage") or {}).get("totalTokens", 0)
    p.stdin.close(); time.sleep(1); p.terminate()
    print(json.dumps({"turns": status, "seconds": round(time.time() - t0, 1), **stats, "out_exists": os.path.exists(out_abs)}))


if __name__ == "__main__":
    main()

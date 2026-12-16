# agy trial (16/12/2026, T-536): reviewer role over ACP

Setup: `scripts/agy_acp_job.py` (agy over ACP, every tool call answered by rule, no --dangerously-skip-permissions), throwaway worktree of commit 470fe6ce
(run 228 design BEFORE review fixes) with its review.md removed; prompt = review the decision layer of docs/findings/t443/run228/design.md,
read-only, one output file `e1_review.md`. Ground truth = the Claude review of the same design (docs/findings/t443/run228/review.md, F1..F12, found with
recomputation on data). agy had no data/, no Python, only read / grep.

| model | wall | tokens | decisions | Claude findings also found (of F1..F12) | extra findings (not yet verified) |
|---|---|---|---|---|---|
| gemini-4-hydrogen-high | 246 s | 1.13 M | 1 allow, 0 reject | F2 F3 F4 F5 F7 + part of F10 (6) | REV has no matching forward (s, f); PL boundary tolerance below the grid step; LOW point count 16 vs 18; CP 6/6 for most candidates |
| gemini-4-neon-high | 494 s | 0.94 M | 4 allow, 0 reject | F1 F2 F3 F4 F5 F7 + part of F10 (7) | same extras (REV, PL tolerance, CP '.' counted as a class, PR0 controls silently skipped) |

Missed by both: F6 (TAP fixed taps tuned to K13), F8, F9, F11, F12 (need the data or the run 227 context). Findings that needed recomputation (K13 1,116 of 76,176,
the 33 differing RSN contents) were found only as logic defects from the text (ties, survivor bias, bar one point above the null), not as numbers.

Reading: as a second reviewer of decision LOGIC in a text design, agy finds about 50-60 % of what the Claude review found, at no Claude tokens, with quoted
evidence; it cannot replace the recomputing reviewer. Every extra finding must be verified by main before it counts.
Failure seen: the first run died because the permission rule rejected `grep ... | head` (pipes): read-only pipelines are now allowed.

## E2: code review of commit 83d070cc (2026-12-16, hydrogen-high, 426 s, ~310k context, weekly quota 36 -> 34 %)

First two runs on the 481 KB diff of 7fc79c38 were cancelled at the token cap with no output: give a reviewer one small diff (< ~60 KB), never a data-table commit. Output: `e2_code_review_83d070cc_hydrogen_high.md` (2 findings), each checked by main:
- F1 (CP17-33 1920x280 strict-accepted with `--profile hd`): REPRODUCED, but the HD output is byte-identical to SD (same sha256) because HD below long edge 2560 equals the SD encode (measured generic rule `A15_WI_HD_SD_FILE`); no HD receipt of a capped-class PNG exists. Low severity; refusing HD at these three points is the safe change if wanted.
- F2 (`--size` accepted next to `--derivative`): NOT reproduced for `--size 1280x160` (refused: "refused without --size / --match"); `--photos` untested.
Lesson: ~1 real low finding of 2; the review costs ~2 % of the weekly Gemini quota.

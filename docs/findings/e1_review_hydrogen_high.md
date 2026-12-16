1. **Severity: high — `RSN` tie-breaking awards every `K13`/`K2` tie to `K13`, allowing `K2` (and `K0`) to pass `PR7`**
   - **Evidence:**
     - `docs/findings/t443/run228/score_run228.py` lines 361 and 372–380:
       `cl = {"K13": 0, "K2": 0, "K0": 0}`
       `if best is None or abs(fd[1] - fc[1]) < best[0]:`
       `    best = (abs(fd[1] - fc[1]), c)`
     - `docs/findings/t443/run228/predictions.csv` lines 3–5 and 32: out of `RSN=3185` cells (65 contents × 49 steps), `K2` differs from `K13` on only `124` cells (`RSN_differs_from_K13`) and `K0` differs from `K13` on `167` cells, so `K13` and `K2` share the same flip index on most of the 65 contents.
     - `docs/findings/t443/run228/design.md` line 55 (`D7`) and `docs/findings/t443/run228/predictions.csv` line 23 (`PR7`): `K13 closer than K2 to the device threshold in >= 50 % of RSN contents`.
   - **Defect:** Because `cl` iterates `K13` first and uses strict `<`, every exact tie `abs(fd[1] - fc_K13) == abs(fd[1] - fc_K2)` (including `0 == 0` when the device is `K2`) is awarded to `K13`. A `K2` device therefore wins `K13` on all tied contents and passes `>= 50 %` of `nrs`. In addition, the 3-way argmin (`K13`/`K2`/`K0`) undercounts `K13` vs `K2` when `K0` is closest, and contents with `fd[1] is None` are dropped from `nrs` (survivor bias).
   - **Fix:** Replace the 3-way argmin with a pairwise comparison `abs(d_dev - d_K13) < abs(d_dev - d_K2)`, track strict wins, ties (`==`), losses, and missing flips separately over all 65 contents, require strict `K13` wins in `>= 50 %` of contents (or `>= 50 %` of non-tied contents with ties excluded), and emit the pass/fail result in `res["rsn"]` and `verdict`.

2. **Severity: high — `TAP` (`D3` / `PR3`) has survivor bias on out-of-window flips, never evaluates between-tap differences (`> 0.5 u`), and conflates symmetric shifts with asymmetry**
   - **Evidence:**
     - `docs/findings/t443/run228/score_run228.py` lines 290–303:
       `if s == per[t] and v[1] is not None and (rs, j) in fl_dev and fl_dev[(rs, j)][1] is not None:`
       `    dl.append(v[1] - fl_dev[(rs, j)][1])`
       `if len(dl):`
       `    tot_cases += len(dl)`
       `    ok_cases += int((np.abs(dl) <= 0.35).sum())`
     - `docs/findings/t443/run228/design.md` line 51 (`D3`) and line 118:
       `|d_tap - d_flat| <= 0.35 u in >= 90 % of the (ladder, tap, j) cases` ... `a difference > 0.5 u at a majority of the j of a ladder = tap-dependent arithmetic` ... `Groups where the device shows no flip in the window print "no flips": that is not a refutation (fixed taps were chosen for K13)`
       `TAP windows are narrower (+-16 indices, 1.1-2.8 u reach).`
     - `docs/findings/t443/run228/predictions.csv` line 19 (`PR3`):
       `A difference between tap positions larger than 0.5 u at a majority of the j of a ladder = tap-dependent arithmetic` and `K13 ... predicts the TAP cells as well as it predicts the flat ones.`
   - **Defect:** (1) Every `(ladder, tap, j)` case where `v[1] is None` (`"no flips"` or `"lo"` in the narrow `+-16` window) is omitted from `tot_cases`, so a tap-asymmetric device whose differing tap shifts outside the window scores 100% on the surviving taps. (2) `score_run228.py` never compares `t0..t3` against one another (`|d_tap_a - d_tap_b| > 0.5 u`) and never compares K13's mismatch rate on `TAP` vs `TAPREF`. (3) A tap-symmetric rule whose fixed-tap interaction shifts all four taps equally away from `TAPREF` fails `|d_tap - d_flat| <= 0.35 u` despite having zero tap asymmetry.
   - **Fix:** Evaluate tap symmetry directly via `max_t d_tap - min_t d_tap` across `t0..t3` at each `(ladder, j)` (counting any `j` where some tap flips in-window and another misses the window as asymmetric, not dropping it), separate between-tap symmetry (`<= 0.5 u`) from `TAP`-vs-`TAPREF` match (`<= 0.35 u`), compare K13 `TAP` vs `TAPREF` mismatch rates, and compute the D3 verdict in `score_run228.py`.

3. **Severity: high — `REV` (`D6` / `PR6`) references nonexistent forward `(s, f)` ladders, uses signed median for `K13_o210`, and is not evaluated by the scorer**
   - **Evidence:**
     - `probing/probesets/make_run228_ci_420_merged_tap_boundary.py` line 80:
       `REV_PTS = [("cb", 117, 0.52), ("cb", 124, 0.54), ("cb", 127, 0.55), ("cr", 125, 0.46), ("cr", 126, 0.48), ("cr", 120, 0.44)]`
     - `probing/probesets/make_run228_ci_420_merged_tap_boundary.py` lines 72–76 and `docs/findings/t443/run228/design.md` line 40: `PL_CB_C2` has `s <= 0.50, k >= 126`, `PL_CB_C1` has `s <= 0.49, k >= 128`, `PL_CR_C1` has `s >= 0.51`, and `PL_CR_C2` skips `cr c2 s.44 x 4 k, s.46 x 3 k, s.48 x 2 k` (leaving only `s = 0.50` at `k = 126`, because `cB < 0` makes `s < f` infeasible for B readout).
     - `docs/findings/t443/run228/predictions.csv` line 22 (`PR6`) and `docs/findings/t443/run228/design.md` line 54 (`D6`):
       `REV: the device flip shift against K13 is the same as in the forward ladders of the same (s, f) (0 .. 1 u), i.e. no order effect; K13_o210 (the reversed order) is not better than K13 on REV`
     - `docs/findings/t443/run228/score_run228.py` lines 344–345:
       `d_dev - d_K13_o210: median {np.median(sh210) if sh210 else float('nan'):+.2f}`
   - **Defect:** (1) Because `REV` swaps `B` and `R` (`cB > 0` vs `cR < 0` on `cb`, `cB < 0` vs `cR > 0` on `cr`), all 6 `REV_PTS` lie on the opposite side of `s = f` from forward B-readout ladders; zero forward ladders in `PL` or `CP` share `(s, f)` with any `REV` point, so the matched `(s, f)` comparison in D6/PR6 can never fire. (2) `score_run228.py` prints only the signed `np.median(sh210)`, where symmetric `±1u` lattice differences cancel to `~0`, and never prints `max|.|` or `median(|sh210|)`. (3) Neither `XRO` (`jumps within 0.3 u`) nor `REV` (`K13_o210` vs `K13`) is evaluated or included in `res`/`verdict`.
   - **Fix:** Replace the impossible matched-`(s, f)` forward comparison with direct comparisons on `REV` using `median(|d_dev - d_cand|)`, `max|.|`, and `REV` cell mismatches (`K13` vs `K13_o210`/`K13_o120`/`K13_o201`), compute `XRO` jump-position differences (`<= 0.3 u`), and record D6 pass/fail in `res` and `verdict`.

4. **Severity: high — `CP` (`D2` / `PR2`) gives `6/6` (`100 %`) for `K0`, `K2`, `K13`, `K14`, and `K16`, accepts `"."` failures as `100 % same class`, and mis-implements PR2's `"every composition"` rule**
   - **Evidence:**
     - `probing/probesets/make_run228_ci_420_merged_tap_boundary.py` line 76:
       `CP_TARGETS = [("cb", 135, 0.4104), ("cb", 135, 0.4011), ("cr", 120, 0.5169), ("cr", 120, 0.5014), ("cr", 120, 0.4894), ("cr", 90, 0.4126)]`
     - `docs/findings/t443/run228/predictions.csv` line 18 (`PR2`):
       `at matched (e, f) the class of the staircase is the same for every composition (c1 / c2 / c3 / c4, fixed 2^-2 / 2^-3 / random) in >= 80 % of the matched targets`
     - `docs/findings/t443/run228/score_run228.py` lines 266–270:
       `cl = {nm: (cls[s][0] if s in cls else ".") for nm, s in lst}`
       `majority = max(set(cl.values()), key=list(cl.values()).count) if cl else "."`
       `frac = sum(1 for v in cl.values() if v == majority) / max(1, len(cl))`
       `n_same += frac >= 0.8`
   - **Defect:** (1) At all 6 `CP_TARGETS`, `(e + 2*f)/3` lies in `0.374..0.491 < 0.494` and `min(e, f) <= 0.473 < 0.494`, so `K0`, `K2`, `K13`, `K14`, and `K16` each produce a constant staircase class across all compositions at all 6 targets (`6/6 = 100 %`), giving no separation among those models. (2) `score_run228.py` includes `"."` (unclassified/missing staircases) as a valid `majority` value, so a target where all compositions fail to classify scores `100 % same class`. (3) PR2 requires the same class for *every* composition in `>= 80 %` of targets (`5/6` at `100 %`), whereas `score_run228.py` uses `frac >= 0.8` per target (letting 1–2 discordant compositions pass at every target) and never evaluates `n_same >= 0.8 * n_t` in `verdict`.
   - **Fix:** Exclude `"."` from `majority` (fail any target where valid classes are missing or `"."` is majority), align `score_run228.py` with PR2 on strict `100 %` vs `>= 80 %` within-target agreement, and evaluate `n_same >= 0.8 * n_t` in `verdict`.

5. **Severity: high — `LOW` (`D5` / `PR5`) cites 18 points instead of 16, mis-states `K14` as `min(s, f)` instead of `(s + 2*x_final)/3`, sets a `>= 70 %` bar barely above the `K13`/`K2` null (`62.5 %`), and hides `u/2` jumps**
   - **Evidence:**
     - `docs/findings/t443/run228/design.md` lines 33 and 53 (`D5`) vs line 40:
       `18 ladders` / `device class = K14 class at >= 70 % of 18 points` vs `Skipped as infeasible ... LOW 2 (cb k48 / k56 at s .175)`.
     - `docs/findings/t443/run228/predictions.csv` line 21 (`PR5`):
       `the lattice of the early step is 4 ulp of the binade of min(s, f) (u for [0.125, 0.25), 2u for [0.25, 0.5), u/2 for [0.0625, 0.125)); K14 (binade halving) predicts it, K13 / K2 do not; designer's expectation (estimate): K14's class matches the device class in >= 70 % of the LOW points`
     - `docs/findings/t443/run227/candidate_k13.py` lines 26–28 (called by `cand228.py` line 66):
       `c = (1.0 - lam) * xf + lam * s` and `g = 4 * U * 2.0 ** (-np.minimum(np.maximum(np.ceil(np.log2(xb / np.maximum(c, 1e-9))), 0), 6))`
     - `docs/findings/t443/run228/score_run228.py` lines 122 and 214:
       `cls[sid] = classify(e, W, 0.65 if fam == "LOW" else 0.7) + (fam,)`
   - **Defect:** (1) Only 16 `LOW` points exist (`cb k48/k56 s.175` were skipped). (2) `PR5` describes `K14` as halving on the binade of `min(s, f)` (predicting `'1'` on 12 of 16 points), whereas `cand228.py` (`K14`) halves on `c = (s + 2*x_final)/3` relative to `XB = 0.494`, predicting `'2'` (identical to `K13` and `K2`) on 10 of 16 points and `'1'` on only 6 (`cb s=0.19/0.22 k=64`, `cb s=0.185 k=48/56`, `cr s=0.2 k=32/48`). (3) Thus `K13` and `K2` already achieve `10 / 16 = 62.5 %` agreement with `K14`, leaving only a 2-point margin (`12 / 16 = 75 %`) to pass `>= 70 %`. (4) `classify(..., 0.65)` filters out `0.5 u` (`u/2`) jumps mentioned in PR5, misclassifying a `u/2` lattice as `'0'` (no jump).
   - **Fix:** Update `D5` from 18 to 16 points, reconcile PR5 with `cand228.py` (either define the decision bar on the 6 points where `K14` differs from `K13`/`K2`, or add a `min(s, f)` candidate), lower the `LOW` jump threshold below `0.5 u` (e.g. `0.35 u`) with an explicit `'0.5'` class, and evaluate `D5` in `verdict`.

6. **Severity: high — `PL` (`D1` / `PR1`) boundary tolerance `+-0.01` in `s` is narrower than the `0.02..0.04` grid step, `near` ignores unmatched K13 boundaries, and `D1` conflicts with `PR1`**
   - **Evidence:**
     - `probing/probesets/make_run228_ci_420_merged_tap_boundary.py` lines 72–74:
       `PL_CB_C2 = dict(s=[0.34, 0.36, 0.38, 0.40, 0.42, 0.44, 0.46, 0.48, 0.50], ...)` (step `0.02`)
       `PL_CB_C1 = dict(s=[0.38, 0.42, 0.46, 0.49], ...)` (steps `0.04`, `0.04`, `0.03`)
       `PL_CR_C1 = dict(s=[0.51, 0.53, 0.55, 0.57], ...)` (step `0.02`)
     - `docs/findings/t443/run228/design.md` line 49 (`D1`) and `docs/findings/t443/run228/predictions.csv` line 17 (`PR1`):
       `device class = K13 class at >= 90 % of the points and the boundary within +-0.01 in s in >= 50 % of the rows with a boundary` (`>= 90 %` is absent from `PR1`).
     - `docs/findings/t443/run228/score_run228.py` lines 249 and 253:
       `store.append(((ch, c, k), 0.5 * (svals[a] + svals[a + 1])))`
       `near = sum(1 for r in bd if r in b13 and abs(bd[r] - b13[r]) <= 0.01)`
   - **Defect:** Measured row boundaries are midpoints between adjacent `s` grid points, quantised in steps of `0.02` (`cb c2`, `cr c1`) or `0.035..0.04` (`cb c1`). Any one-cell shift in a row moves the midpoint by `0.02..0.04 > 0.01`, so `<= 0.01` requires landing in the exact same grid interval even if the underlying continuous boundary differs by `< 0.005`. Also, `near` divides only by `len(bd)` (ignoring rows where K13 has a boundary and the device does not, and risking `0/0` if `len(bd) == 0`), while `D1`'s `>= 90 %` point-agreement gate is absent from `PR1` and unevaluated by `score_run228.py`.
   - **Fix:** Set the boundary tolerance to at least the local grid spacing (`+-0.02` for `0.02`-step rows, `+-0.04` for `cb c1`), score boundary agreement over the union `bd.keys() | b13.keys()` with a `len == 0` guard, and unify `D1`, `PR1`, and `score_run228.py` on the `>= 90 %` and `"pair class dominant"` checks.

7. **Severity: high — `TZ` (`D4` / `PR4`) pair-spacing tolerance `1.0 +- 0.1 u` is narrower than the `0.126 u` ladder step, `PR4` contradicts itself on `261`, and `classify` hides ramps**
   - **Evidence:**
     - `probing/probesets/make_run228_ci_420_merged_tap_boundary.py` lines 71 and 83:
       `TZ_N, TZ_SP, TZ_RD = 48, 7.5e-9, 1.5e-8` (`7.5e-9 / 2^-24 = 0.1258 u`; `1.5e-8 / 2^-24 = 0.2517 u`)
       `TZ_SIDS = [235, 258, 260, 262, 261]`
     - `docs/findings/t443/run228/design.md` line 12:
       `pair (... ladders 235 237 258 259 260 262 265)` (ladder `261` is clean `2u`, not `pair`).
     - `docs/findings/t443/run228/predictions.csv` line 20 (`PR4`):
       `the two jumps of a pair are 1.0 +- 0.1 u apart (not a ramp) at all 5 ladders, the jump heights are 2.0 +- 0.3 u, the period is 4.0 +- 0.2 u; clean 2u ladders show jumps 2.0 +- 0.15 u apart.`
     - `docs/findings/t443/run228/score_run228.py` lines 122, 214, and 306–314:
       `jumps = [(0.5 * (e[t] + e[t + 1]), float(W[t + 1] - W[t])) for t in range(len(W) - 1) if abs(W[t + 1] - W[t]) > thr]` (`thr = 0.7`, and PR4 metrics are never evaluated).
   - **Defect:** (1) Jump positions `0.5 * (e[t] + e[t+1])` sit on a `TZ_SP = 0.126 u` grid, so an exact `1.0 u` spacing quantises to `7 * 0.126 = 0.88 u` or `9 * 0.126 = 1.13 u`, failing `1.0 +- 0.1 u` (half-width `0.1 u < 0.126 u` step); jump heights `W[t+1] - W[t]` likewise carry up to `+-0.25..0.35 u` readout-midpoint quantisation (`TZ_RD >= 0.25 u`) against `+-0.3 u`. (2) `PR4` simultaneously requires pair spacing `"at all 5 ladders"` and clean-`2u` spacing on `261`, which cannot both hold across all 5 `TZ_SIDS`. (3) A ramp with step jumps `< 0.7 u` is dropped by `thr = 0.7` in `classify`, reporting class `'0'` instead of a ramp.
   - **Fix:** Widen pair-spacing tolerance to `1.0 +- 0.15 u` (and height tolerance to `2.0 +- 0.4 u`), scope pair checks to the 4 pair ladders (`235, 258, 260, 262`) and clean-`2u` checks to `261`, detect ramps from sub-`1 u` jumps (or `thr = 0.35 u` / slope residuals on `TZ`), and evaluate all D4/PR4 checks in `score_run228.py`.

8. **Severity: medium — `score_run228.py` does not evaluate decisions `D1`–`D7` and omits `TZ`, `XRO`, `REV`, and `RSN` from `verdict`**
   - **Evidence:**
     - `docs/findings/t443/run228/design.md` lines 49–55 (`D1`–`D7`): defines quantitative thresholds and branches for `PL`, `CP`, `TAP`, `TZ`, `LOW`, `XRO`/`REV`, and `PERM`/`RSN`.
     - `docs/findings/t443/run228/score_run228.py` lines 390–392:
       `res["verdict"] = (f"NO CANDIDATE EXACT; best {best} ({sum(cm[best].values())} cells); PL class = K13 at {nagree['K13'][0]}/{nagree['K13'][1]} points, boundary within 0.01 of K13 in {near}/{len(bd)} rows; "`
       `f"CP same-class targets {n_same}/{n_t}; TAP symmetric cases {ok_cases}/{tot_cases}; LOW = K14 {n14}/{nlow}; PERM invariant {n_inv}/{len(perm_sids)}; read the tables")`
     - `docs/findings/t443/run228/score_run228.py` line 443 (`selftest`): checks only `K13` on `r["pl"]`, `r["tap"]`, and `r["perm"]`.
   - **Defect:** Under `D9` (the expected branch, `PR8 < 5 %`), `score_run228.py` omits `TZ`, `XRO`, `REV`, and `RSN` from `res["verdict"]`, never evaluates any of the D1–D7 decision thresholds (`>= 90 %`, `>= 80 %`, `>= 70 %`, `>= 62/65`, `>= 50 %`), and leaves `selftest` blind to wrong-candidate decision behavior.
   - **Fix:** Implement explicit D1–D7 evaluation functions returning pass/fail and branch labels in `res`, print one verdict line per `PR0`..`PR8` (matching `score_run228.py` line 11), and assert expected D1–D7 outcomes for `K13`, `K2`, `K0`, `K14`, and `K13_o210` in `selftest()`.

9. **Severity: medium — Freeze-order gaps (`predictions.sha256` omits `cand228.py`, `score_run228.py`, and `design.md`) and prose-only/contradictory rules**
   - **Evidence:**
     - `docs/findings/t443/run228/design.md` line 3: `nothing committed. ... Predictions are frozen as soon as main commits predictions.csv / predictions.sha256` ... `Nothing in the generator, cand228.py or the scorer may change after the run starts`
     - `docs/findings/t443/run228/predictions.sha256` line 1: `2c61d6e845a9e101032c0e924c0d881c0db2f08ae1a705d6e1286369b8e3258e  predictions.csv` (and `generated_files.txt` lines 1–7 hash only probe artifacts).
     - `docs/findings/t443/run228/score_run228.py` line 405 vs `design.md` line 48 (`D0`) and `predictions.csv` line 16 (`PR0(e)`): `rep_expected(D) if os.path.exists(S.RUN226_DUMP) else None` silently skips the `REP` control if `RUN226_DUMP` is absent, whereas `PR0` only allows skipping `TAPREF` (`PR0(f)`).
     - `design.md` line 49 (`D1` `>= 90 %` and `"pair class dominant"`) is missing from `predictions.csv` `PR1` (line 17); `predictions.csv` line 19 (`PR3` `"K13 ... predicts the TAP cells as well as it predicts the flat ones"`) is missing from `design.md` `D3` (line 51).
   - **Defect:** `predictions.sha256` does not freeze `cand228.py`, `score_run228.py`, the generator, or `design.md`'s decision table, leaving the scorer and candidate logic unprotected from post-freeze drift; meanwhile three decision rules differ between prose (`design.md`), `predictions.csv`, and `score_run228.py`.
   - **Fix:** Freeze sha256 digests of `cand228.py`, `score_run228.py`, `make_run228_ci_420_merged_tap_boundary.py`, and `design.md` alongside `predictions.sha256` (verified by `check_design.py` and `score_run228.py`), fail `PR0` if the `REP` baseline dump is missing, and make `D0..D9`, `PR0..PR8`, and `score_run228.py` match verbatim.

10. **Severity: low — `classify()` on `0.5 u` (`PL`/`CP`/`XRO`/`REV`) and `0.25 u` (`LOW`) staircases can misclassify `'p'` as `'2'`/`'m'` and `'1'` as `'0'`/`'2'`**
    - **Evidence:**
      - `docs/findings/t443/run228/score_run228.py` lines 126–133:
        `if sz.min() >= 1.4 and sz.max() <= 2.9:`
        `    pos = [p for p, _ in jumps]`
        `    return ("p" if any(b - a <= 1.35 for a, b in zip(pos, pos[1:])) else "2"), jumps`
        `if sz.max() <= 1.5:`
        `    return "1", jumps`
        `return "m", jumps`
      - `docs/findings/t443/run228/design.md` line 119: `a pair window of 1 u is resolved by only 2 ladder values (TZ at 0.13 u is the check).`
      - `probing/probesets/make_run228_ci_420_merged_tap_boundary.py` lines 69–70: `PL_N, PL_SP, PL_RD = 12, 3.0e-8, 2.4e-8` (`PL_SP ≈ 0.503 u`, `PL_RD ≈ 0.403 u`); `LOW_N, LOW_SP, LOW_RD = 16, 1.5e-8, 1.2e-8` (`LOW_RD ≈ 0.201 u`).
    - **Defect:** At `0.503 u` ladder spacing (or slightly wider after `round` in `mL`), two `2u` jumps `1.0 u` apart that straddle 3 grid steps yield `b - a ≈ 1.51 u > 1.35 u`, misclassifying `'p'` as `'2'`. On `1u` staircases, readout-midpoint quantisation of `+-0.20..0.40 u` can push a `1u` jump below `thr = 0.65 / 0.7` (yielding `'0'`) or above `1.4 u` (yielding `'2'` or `'m'`, which line 248 also excludes from boundary detection).
    - **Fix:** Classify `'p'` vs `'2'` using `b - a <= 1.6 u` (or modulo-4u jump phase separation) on `0.5 u`-spaced ladders, and guard `1u` vs `'0'`/`'m'` classification against readout-step quantisation.

1. **Severity: high** — `CP17-33` (`1920x280`) is strict-accepted with `--profile hd` without any HD receipt

   **Quoted evidence** (`simulators/chatpix/exactness.py`, diff lines 143–144; also working tree `simulators/chatpix/exactness.py:4234-4241`, `simulators/chatpix/exactness.py:13008-13013`, `simulators/chatpix/apps/whatsapp_ios.py:932-940`, and `simulators/regress/strict_rules_status.csv` diff line 319):
   ```python
   +WI_P3_CAPPED_PNG_POINTS = {("a15_ios26", 2600, 330, "sd", 1600), ("a15_ios26", 1920, 280, "sd", 1600), ("a15_ios26", 3600, 360, "sd", 1600)}
   +WI_P3_CAPPED_PNG_DERIV = {(2600, 330): (1800, 228), (1920, 280): (1800, 262), (3600, 360): (1800, 180)}
   ```
   ```python
   def _wi_p3_capped_png_point(s, o):
       if (o["cell"].device, s.width, s.height, o.get("profile", "sd"), _wi_edge(o)) not in WI_P3_CAPPED_PNG_POINTS or o.get("save_all") or not o.get("derivative"):
           return False
   ```
   ```csv
   +ios26_capped_png,a15_ios26,points,T-486.11,"... T-486.11.3 (2026-12-16) added 1920x280 and 3600x360 (receipts = the frozen predictions; 3 points, not a class); every other size / kind / app / HD stays refused: one send each",...
   ```

   **Why it is wrong**:
   Unlike `2600x330` and `3600x360`, the newly added `1920x280` point (`CP17-33`) has `s.long = 1920 < 2560` (`A15_WI_HD_SWITCH`), which falls inside `A15_WI_HD_SD_FILE["png"] = (640, 2559)`. Before `_rule_reasons` runs, `exactness._prepare` (`exactness.py:13008-13013`) and `whatsapp_ios.main` (`whatsapp_ios.py:1014-1016`) call `hd_effective_profile` (`whatsapp_ios.py:932-940`), which rewrites `profile="hd"` (without `--save-all` or `--size`, in `"resource"`/`"save_image"`) to `"sd"` for any PNG with `640 <= s.long <= 2559` — even when `--derivative` is passed and the PNG is in `photos_png.a11_capped_class`. `_wi_p3_capped_png_point` then inspects `o.get("profile", "sd")`, sees `"sd"`, and accepts `--profile hd` for `1920x280` even though no HD send of any capped-class PNG or `--derivative` PNG has a receipt.

   **Concrete fix**:
   In `whatsapp_ios.hd_effective_profile` (`simulators/chatpix/apps/whatsapp_ios.py:933-940`), do not remap `profile="hd"` to `"sd"` when `photos_png.a11_capped_class(s.width, s.height)` is True (and also record or pass the requested profile into `exactness` / `_wi_p3_capped_png_point` so an HD request for a capped-class PNG is never matched against `"sd"` points).

2. **Severity: medium** — `_wi_p3_capped_png_point` accepts arbitrary `--size` overrides (and `--photos`) when `--derivative` is given

   **Quoted evidence** (`simulators/chatpix/exactness.py`, diff lines 129–131, 150–159, 168–169; also working tree `simulators/chatpix/exactness.py:4530`, `simulators/chatpix/exactness.py:13073-13078`):
   ```python
   +            and not _wi_p3_capped_png_point(s, o) \
   ```
   ```python
   +    if _a15_p3_png(s, o) or _a15_wi_matrix_png_point(s, o) or _wi_p3_capped_png_point(s, o):
   ```
   ```python
    def _wi_p3_capped_png_point(s, o):
        if (o["cell"].device, s.width, s.height, o.get("profile", "sd"), _wi_edge(o)) not in WI_P3_CAPPED_PNG_POINTS or o.get("save_all") or not o.get("derivative"):
            return False
        if s.fmt != "png" or png_mode(s) != "rgb" or s.alpha or s.bits != 8 or _a15_png_icc_kind(s) != "p3" or o["cell"].app != "whatsapp_ios":
            return False
        ...
   -            return d.size == WI_P3_CAPPED_PNG_DERIV and wi.jpeg_colour(d) is True
   +            return d.size == WI_P3_CAPPED_PNG_DERIV[(s.width, s.height)] and wi.jpeg_colour(d) is True
   ```

   **Why it is wrong**:
   `_wi_size` (`exactness.py:4530`) returns `None` immediately whenever `o.get("derivative")` or `o.get("photos")` is truthy, and `reasons()` (`exactness.py:13073-13078`) re-evaluates `reasons` with `size` and `match` stripped. Because `_wi_p3_capped_png_point` is now waived across `_ios26_capped_png`, `_a15_gaps`, and `_wi_icc` without checking `o.get("size")` or `o.get("photos")`, passing an unmeasured `--size` (e.g. `--size 1280x160` or `--size 100x100`) alongside `--derivative` for `2600x330`, `1920x280`, or `3600x360` is strict-accepted, even though `whatsapp_ios.simulate` (`whatsapp_ios.py:552-553`) produces that arbitrary size and only the 1600 px fit of each 5005.JPG has a receipt.

   **Concrete fix**:
   Reject `o.get("photos")` in `_wi_p3_capped_png_point`, and reject `o.get("size")` unless `o.get("match")` is set and `_size_tuple(o["size"])` equals the receipt's exact output size (`(1600, 202)` for `(2600, 330)`, `(1600, 233)` for `(1920, 280)`, `(1600, 160)` for `(3600, 360)`).

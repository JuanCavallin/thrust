# Calibration & Eval Findings (2026-12-19)

Notes from running Tier 1 (`planner` / `planner-low`), Tier 2 (`cargo xtask sim sweep`), Tier 3 (`auto`, `native`, `thrust-4`), and zero-spend diagnostics on `main` (`0aef5f6`).

## 1. Key Findings

### Tier 1: Planner Replay (`eval/history/*`)
- **Initial live run (`eval-t1-targeted`, 6 tasks x 2 arms, `$1.00` spend)**: `0/12` valid plans because Claude emitted `interfaces.needs` as `[]` (empty array) or `[{"task": "...", "kind": "..."}]`, which failed `parse_plan_file_lenient` before `plan repair` could run.
- **After fixing `parse_plan_file_lenient` + `repair::normalize_interfaces` (zero-spend re-score of the 12 saved plans)**:
  - `autonomy-core` (`planner` & `planner-low`): `clean=True, recall=1.00, precision=0.80, spillover=0, collisions=0, barriers=0`
  - `hooks-guard` (`planner`): `clean=True, recall=1.00, precision=0.86, spillover=0, collisions=0, barriers=0`
  - `ledger` (`planner-low`): `clean=True, recall=1.00, precision=1.00, spillover=0, collisions=0, barriers=0`
  - `gate-t4` (`planner` & `planner-low`): `clean=False, recall=0.60, precision=1.00, spillover=4` (missed cross-cutting CLI/store/test files)
  - The remaining 6 plans (`checkpoints`, `hooks-guard/low`, `ledger`, `merge-holds`) failed on `interfaces.needs` written as `[{"task", "kind"}]` instead of `{"<sig>": "compile"|"behavior"}`. Added explicit `{ "<sig>": "compile"|"behavior" }` syntax to `SECTIONS` in `crates/thrust/src/cli/plan/prompt.rs`.

### Tier 2: Mock-Worker Discrete-Event Sweep (`cargo xtask sim sweep`)
Over the 15 single-task `eval/history/*` plans (`knee=80k`, `spinup=0.5m / 20k tok`, `merge_gate=3.0m`):
- `maxFiles=15` (unsplit): `1.00x` speedup, `12.3%` orchestration tax, `0.000` collision prob.
- `maxFiles=5, workers=2..8`: `1.14x` speedup, `17.7%` orchestration tax, `0.113` collision prob.
- `maxFiles=2, workers=8`: `1.41x` speedup, `31.4%` orchestration tax, `0.428` collision prob.
- **Conclusion**: Single-feature PRs (≤12 files) hit the coordination-tax ceiling below `1.5x` speedup when over-split.

### Tier 3: Live Execution (`eval-t2-route`: `board-w4`, `board-w6`, `board-w8`, `edge-gain15`)
- `native` landed `4/4` (`17s–31s`, `$0.06–$0.10`).
- All `thrust` board runs (`thrust-4` x4, `auto` on `board-w8`) hit `USAGE_HANDOFF` (`claude plan window 99% used`) and waited until `maxWallSec` (`900s–1500s`), misclassified as `timeout` instead of `infra`.
  - **Fixed**: `THRUST_HEADLESS_EVAL=1` exits `thrust run` immediately on `USAGE_HANDOFF` pauses, and `xtask/src/eval.rs` classifies `USAGE_HANDOFF` / `plan window` pauses as `infra` (`plan_limit`).
- `plan route` routed `board-w4/w6/w8/edge-gain15` to `single` because live host memory admission capped `workers` at `1` (`0.88x–0.96x` simulated speedup), which also caused `optimize::improve` to emit 6–28 `fuse` suggestions.

---

## 2. Achieving >= 3x Wall-Time Speedup at < 1.5x Token Spend

From the `sim sweep` cost model (`N` parallel tasks, total work `W` min, `workers` concurrency):
$$\text{token\_ratio} = \frac{W \cdot 6000 + N \cdot (\text{spinup\_tokens} + \text{handoff})}{W \cdot 6000 + \text{spinup\_tokens}}$$
$$\text{makespan} \approx \max\left(\text{critical\_path}, \frac{W}{\text{workers}}\right) + N \cdot \text{merge\_gate\_min}$$

To achieve **both `speedup >= 3.0x` and `token_ratio < 1.5x`** simultaneously:
1. **Merge gate must be fast (`<= 0.5–1.0 min/task`, via `prefetch` + batched verify + fast `check`)**: With a 3.0 min serial gate across 6 tasks, the merge queue alone takes 18 min, capping speedup at ~2.2x on a 40 min board.
2. **Spin-up + handoff overhead must stay `<= 10k–12k` tokens/task**: Rely on shared prompt-prefix caching (`claude -p` worker flags), lean worker prompts (`--effort low` on well-pinned leaf tasks), and avoid splitting small tasks (`W / N >= 10–15 min` work per task).
3. **Critical-path share `<= 30%` across `>= 4–6` independent tasks**: Verified in `xtask::sim_sweep::tests::sweep_hits_3x_speedup_under_1_5x_tokens_on_parallel_board_with_fast_gate` (6 parallel 15m tasks, 6 workers, `spinup=10k`, `gate=0.5m` → `>= 3.0x` speedup and `< 1.5x` token ratio).
4. **Decouple plan-time routing from transient host RAM**: Do not let momentary free-RAM admission (`workers=1`) trigger `fuse` suggestions in `plan route`.

---

## 3. Next Steps & Corpus Expansion
1. **Expand `eval/history/*` from 15 to 50+ PRs** by mining wave-level merges (3–8 tasks, 10–30 files) from `b_26303254`, `b_b482e647`, `b_b7c21f97`, and `b_9780518d`.
2. **Add 6–10 external-repo v2 fixtures** in TypeScript/Python with fast suites (`100–300 ms`) and explicit `interfaces.produces`/`consumes`.
3. **Re-run Tiers 1–3 after Claude window resets (`2026-12-21T17:00Z`)**:
   - Tier 1 (`planner,planner-low`) to verify `interfaces.needs` prompt + repair fixes.
   - Tier 2 (`cargo xtask sim sweep --merge-gate-min 0.5 --spinup-tokens 10000`) on the expanded history set.
   - Tier 3 paired A/B (`auto`, `native`, `thrust-4`, `thrust-thrifty`) on ≥ 6 pairs, then `thrust tune promote`.

# Economy foundation research/calibration scripts

Offline-only tooling for the generic economy estimation/forecasting foundation
and adaptive overlays. Real demo-derived inputs/outputs stay gitignored under
`eval/`; no real player names/IDs or raw demo data are committed.

- `analyze_corpus.mjs` — summarizes BOTH teams' economy drivers from
  `eval/enemy-economy/ground-truth` (team/player buy tags, spend/save ratios,
  cash/equipment/loadout, streaks/score/pistol/half/OT, survivor carry, income
  recurrence/late-spend, context tables). Output: gitignored
  `eval/economy-foundation/corpus-analysis.json`.
- `calibrate_adaptive_policy.mjs` — fits the committed aggregate
  `fixtures/economy-foundation/adaptive-2025.12.json` from generic-foundation
  arm predictions + ground truth and runs causal LODO/online bandit simulations
  (`fixed priors`, `online adaptive`, `online from neutral`). Output report:
  gitignored `eval/economy-foundation/adaptive-simulation.json`.
- `calibrate_interval_calibration.mjs` — fits the committed aggregate
  directional conformal interval calibration
  `fixtures/economy-foundation/interval-calibration-2025.12.json` from raw
  particle predictions (`intervalRegime` observable evidence class) + demo
  ground truth, with leave-one-demo-out (LODO) coverage/width evaluation and a
  global-target-only ablation. Output report: gitignored
  `eval/economy-foundation/interval-calibration-report.json`.

## Commands

```sh
# historical both-team analysis (after generating ground truth)
node scripts/enemy-economy/extract_ground_truth.mjs \
  --demos-dir /home/k0valik/projects/demo_lab/demos \
  --out-dir eval/enemy-economy/ground-truth
node scripts/economy-foundation/analyze_corpus.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/economy-foundation/corpus-analysis.json

# generic foundation predictions (both roles/teams, public + killfeed)
cargo build --locked -p gegenschlag-engine --bin economy-foundation-eval
./target/debug/economy-foundation-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/predictions \
  --modes public,killfeed --particles 64

# calibrate adaptive policy fixture + causal simulation report
node scripts/economy-foundation/calibrate_adaptive_policy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables.jsonl \
  --predictions-dir eval/economy-foundation/predictions \
  --modes public,killfeed \
  --out fixtures/economy-foundation/adaptive-2025.12.json \
  --report-out eval/economy-foundation/adaptive-simulation.json
```

Generate metrics reports with `scripts/enemy-economy/evaluate.mjs` per
`eval/economy-foundation/predictions/<mode>/<arm>.jsonl` (enemy side) or
`<arm>_own.jsonl` (own-team side). See
[`docs/economy-estimation-foundation.md`](../../docs/economy-estimation-foundation.md)
for results, hypotheses and limitations.

## Iteration 2: multi-round horizons, interval calibration and smoothing

```sh
# multi-round forecasts (h1/h2/h3; speculative vs evaluation-only oracle future outcomes)
./target/release/economy-foundation-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter2_predictions \
  --modes public,killfeed \
  --arms generic-rules,enemy-economy-particle --particles 64 \
  --forecast-horizons 1,2,3 \
  --forecast-arms generic-rules,enemy-economy-particle \
  --forecast-policies speculative,oracle

# raw particle predictions -> interval calibration fixture + LODO report
./target/release/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter2_raw_predictions \
  --modes all --particles 512 --no-interval-calibration
node scripts/economy-foundation/calibrate_interval_calibration.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter2_raw_predictions \
  --out fixtures/economy-foundation/interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/interval-calibration-report.json

# post-match team smoothing (prior-only vs sparse/dense noisy snapshots)
./target/release/economy-smoothing-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/smoothing_predictions --grid-step 250
```

See [`docs/economy-estimation-iteration2.md`](../../docs/economy-estimation-iteration2.md)
for methods, full result tables, ablations and limitations.


## Iteration 3: future-outcome model, forecast/smoothing interval calibration

- `calibrate_future_outcome.mjs` — fits `future-outcome-2025.12.json` from
  ground truth + observable public contexts with LODO ablation report
  (`eval/economy-foundation/future-outcome-report.json`).
- `calibrate_forecast_intervals.mjs` — fits
  `forecast-interval-calibration-2025.12.json` (hierarchical step/regime/role/
  width-bucket/target conformal scales) from multi-horizon forecast JSONL.
- `calibrate_smoothing_intervals.mjs` — fits
  `smoothing-interval-calibration-2025.12.json` (evidence/state-prior/target
  conformal scales) from smoothing scenario JSONL.
- `evaluate_forecasts.mjs` — summarizes per-horizon/mode/arm/role/policy
  pre/post/spent/equip point/interval metrics and future-outcome
  Brier/log-loss/calibration bins from forecast prediction trees.

Updated iteration 2 scripts: `calibrate_interval_calibration.mjs` now fits the
refined evidence regimes (`killfeed_noisy`, `kda_noisy`,
`scoreboard_money_precise`) and version `interval-conformal-2025.12.2`.
Full commands/results are in
[`docs/economy-estimation-iteration3.md`](../../docs/economy-estimation-iteration3.md).


## Iteration 4: joint outcome model, player-aware smoothing and smoothing calibration refinement

- `calibrate_future_outcome.mjs` — fits `future-outcome-2025.12.2`
  (`future-outcome-2025.12.json`): both-team economy features for win
  probability, round-end objective labels, and winner-side planted-given-
  non-objective models; report includes LODO ablations for default, side
  constant, public-only, v1 target-only and joint both-team models plus 4/6-
  class Brier/log-loss and planted calibration bins.
- `evaluate_smoothing.mjs` — evaluates team and pooled per-player smoothing
  bands (MAE/bias/RMSE/coverage/width, exact-cap violations and per-demo
  spread) from `economy-smoothing-eval` JSONL.
- `calibrate_smoothing_intervals.mjs` now fits distinct team-only,
  player-team and per-player target keys (`pre`/`post`/`spent`/`end_cash`,
  `player_team_*`, `player_*`) for
  `smoothing-interval-calibration-2025.12.2`.

Full commands and results are in
[`docs/economy-estimation-iteration4.md`](../../docs/economy-estimation-iteration4.md).


## Iteration 5: saved-session post-match smoothing evaluation

- `evaluate_session_smoothing.mjs` — builds simulated persisted sessions from
  local demo observables (base raw payloads + ledger outcome/killfeed +
  sparse/dense noisy scoreboard rows or caller team snapshots), drives the
  real engine `session.smooth` protocol over NDJSON stdio, and writes
  prediction JSONL files consumable by `evaluate_smoothing.mjs`. Outputs stay
  under gitignored `eval/`.
- `validate_real_session_smooth.py` — loads a `demo_to_gsi` stream through the
  real engine listener and validates deterministic `session.smooth` and
  `session.replay.postMatchSmoothing` on the persisted session. Offline/local
  only; streams/reports stay in gitignored `eval/`.

Full commands/results/limitations are in
[`docs/economy-estimation-iteration5.md`](../../docs/economy-estimation-iteration5.md).

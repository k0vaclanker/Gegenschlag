# Economy foundation calibration fixtures

All committed fixtures are aggregate-only (no player identifiers, names, raw
rows or demo identifiers), embedded via `include_str!` and fitted offline from
the local 12-demo corpus. Eval reports remain gitignored under `eval/`.

## Adaptive policy (`adaptive-2025.12.json`)

`adaptive-2025.12.json` (`AdaptivePolicy`, version `adaptive-2025.12.1`)
contains hierarchical aggregate context/arm reward statistics
(`side|bucket|role|evidence` etc.). It can be overridden by `adaptivePolicy`
in local `<dataDir>/calibration.json`.

```sh
node scripts/economy-foundation/calibrate_adaptive_policy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables.jsonl \
  --predictions-dir eval/economy-foundation/predictions \
  --modes public,killfeed \
  --out fixtures/economy-foundation/adaptive-2025.12.json \
  --report-out eval/economy-foundation/adaptive-simulation.json
```

## Interval calibration (`interval-calibration-2025.12.json`)

`interval-calibration-2025.12.json` (`IntervalCalibration`, version
`interval-conformal-2025.12.2`) holds aggregate directional conformal scale
factors per observable evidence regime (`public`, `killfeed`,
`killfeed_noisy`, `kda_only`, `kda_noisy`, `scoreboard_money`,
`scoreboard_money_precise`, `scoreboard_equip_only`) and team target (`pre`,
`post`, `spent`, `equip`, `next`), plus per-target fallback. Fit + LODO
evaluation (raw particle predictions excluding `rule_intervals`/`static_prior`
by default):

```sh
./target/release/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter3_raw_predictions \
  --modes all --particles 512 --no-interval-calibration
node scripts/economy-foundation/calibrate_interval_calibration.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter3_raw_predictions \
  --out fixtures/economy-foundation/interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/interval-calibration-report.json
```

The particle estimator applies it after manual overrides and to next-round
pre-buy forecasts; exact zero-width rules/direct intervals stay exact and
team-level factors are not applied to per-player intervals. Disable with
`EnemyEstimatorConfig.use_interval_calibration=false` or override via
`interval_calibration`.

## Future-outcome probability model (`future-outcome-2025.12.json`)

`future-outcome-2025.12.json` (`FutureOutcomeModel`, version
`future-outcome-2025.12.2`) contains aggregate logistic both-team win/objective models,
winner-side planted-given-non-objective models and bucket economy means fitted
by `calibrate_future_outcome.mjs` (LODO report
at `eval/economy-foundation/future-outcome-report.json`). Embedded in
`FutureOutcomeModel::builtin()`; overridable via `futureOutcomeModel` in
`<dataDir>/calibration.json`.

```sh
node scripts/economy-foundation/calibrate_future_outcome.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables.jsonl \
  --out fixtures/economy-foundation/future-outcome-2025.12.json \
  --report-out eval/economy-foundation/future-outcome-report.json
```

## Forecast interval calibration (`forecast-interval-calibration-2025.12.json`)

`forecast-interval-calibration-2025.12.json` (`ForecastIntervalCalibration`,
version `forecast-interval-conformal-2025.12.2`) stores hierarchical
directional conformal scales for expected multi-horizon forecast intervals
(step × observable evidence regime × role × relative-width bucket × target,
with progressively simpler fallback levels). Fit + LODO evaluation:

```sh
node scripts/economy-foundation/calibrate_forecast_intervals.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter4_raw_mixture_predictions \
  --policies calibrated,speculative \
  --out fixtures/economy-foundation/forecast-interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/forecast-interval-calibration-report.json
```

Overridable via `forecastIntervalCalibration` in `<dataDir>/calibration.json`;
per-request disable with `ForecastOptions.useForecastIntervalCalibration=false`.

## Smoothing interval calibration (`smoothing-interval-calibration-2025.12.json`)

`smoothing-interval-calibration-2025.12.json` (`SmoothingIntervalCalibration`,
version `smoothing-interval-conformal-2025.12.2`) stores hierarchical
directional conformal scales by smoothing evidence class
(`prior_only`/`observed`/`interpolated`), causal state-prior flag and target
(team-only or `player_team_*`), causal state-prior flag, target (pre/post/
spent/end_cash/`player_*`), fitted on static + causal prior smoothing scenarios
(including player observation modes). Fit + LODO evaluation:

```sh
# generate raw (uncalibrated) ablation scenarios with
#   economy-smoothing-eval ... --smoothing-interval-calibration false
node scripts/economy-foundation/calibrate_smoothing_intervals.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/smoothing_iter4_raw \
  --fit-variants ratio_pre,ratio_post \
  --out fixtures/economy-foundation/smoothing-interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/smoothing-interval-calibration-report.json
```

Override via `TeamSmoothingConfig.interval_calibration`; disable with
`useIntervalCalibration=false`.

See
[`docs/economy-estimation-iteration3.md`](../../docs/economy-estimation-iteration3.md)
and
[`docs/economy-estimation-iteration2.md`](../../docs/economy-estimation-iteration2.md)
for methods, metrics, ablations and limitations.


## Iteration 4 updates

- `future-outcome-2025.12.json` version `future-outcome-2025.12.2` adds
  both-team economy features (`oppPreBuy*`, `oppEquip*`, differentials),
  round-end objective labels, and `plantedModels` keyed by winner side.
- `smoothing-interval-calibration-2025.12.json` version
  `smoothing-interval-conformal-2025.12.2` is fitted on team-only, player-team
  and per-player smoothing targets (`player_team_pre`/`post`/`spent`/
  `end_cash` and `player_pre`/`post`/`spent`/`end_cash`) from the offline raw
  ablation runs; no identifiers or raw rows are committed.

See [`docs/economy-estimation-iteration4.md`](../../docs/economy-estimation-iteration4.md)
for evaluation commands/results.


## Iteration 5 saved-session smoothing

See [`scripts/economy-foundation/README.md`](../../scripts/economy-foundation/README.md)
(`evaluate_session_smoothing.mjs`, `validate_real_session_smooth.py`) and
[`docs/economy-estimation-iteration5.md`](../../docs/economy-estimation-iteration5.md).
No new calibration fixture was fitted in iteration 5; residual calibration
slices/coverage tradeoffs are reported there.

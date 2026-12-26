# Economy foundation calibration fixtures

`adaptive-2025.12.json` is the embedded aggregate adaptive strategy-selection
policy (`AdaptivePolicy`, version `adaptive-2025.12.1`) for the generic economy
foundation. It is fitted offline from demo ground-truth + generic-foundation
arm predictions by:

```sh
node scripts/economy-foundation/calibrate_adaptive_policy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables.jsonl \
  --predictions-dir eval/economy-foundation/predictions \
  --modes public,killfeed \
  --out fixtures/economy-foundation/adaptive-2025.12.json \
  --report-out eval/economy-foundation/adaptive-simulation.json
```

It contains only aggregate hierarchical context/arm reward statistics
(`side|bucket|role|evidence` etc.), no player identifiers, names, raw rows or
demo identifiers. It is embedded via `include_str!` and can be overridden by an
optional `adaptivePolicy` object in local `<dataDir>/calibration.json` (ruleset
guarded and validated). Real eval reports/simulation artifacts remain
gitignored under `eval/economy-foundation/`.

See [`docs/economy-estimation-foundation.md`](../../docs/economy-estimation-foundation.md)
for architecture, adaptivity simulation results, limitations and validation.

## Interval calibration fixture

`interval-calibration-2025.12.json` (`IntervalCalibration`, version
`interval-conformal-2025.12.1`) holds aggregate directional conformal scale
factors per observable evidence regime (`public`, `killfeed`, `kda_only`,
`scoreboard_money`, `scoreboard_equip_only`) and team target (`pre`, `post`,
`spent`, `equip`, `next`), plus per-target fallback. It contains no player
identifiers, raw rows or demo names and is embedded via `include_str!` in
`gegenschlag-core::economy_estimation::interval_calibration`. Fit + LODO
evaluation:

```sh
node scripts/economy-foundation/calibrate_interval_calibration.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter2_raw_predictions \
  --out fixtures/economy-foundation/interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/interval-calibration-report.json
```

The particle estimator applies it after manual overrides and to forecast
next-round pre-buy; exact zero-width rules/direct intervals are unchanged and
team-level factors are not applied to per-player intervals. Disable with
`EnemyEstimatorConfig.use_interval_calibration=false` or override via
`interval_calibration`. See
[`docs/economy-estimation-iteration2.md`](../../docs/economy-estimation-iteration2.md)
for methods/metrics/limitations.

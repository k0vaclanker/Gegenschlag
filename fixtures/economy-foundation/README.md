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

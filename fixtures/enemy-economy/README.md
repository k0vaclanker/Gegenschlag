# Enemy-economy behavior calibration fixture

`behavior-2025.12.json` is the aggregate, versioned
`EnemyBehaviorCalibration` fitted from offline demo ground truth by
`scripts/enemy-economy/calibrate_enemy_economy.mjs` (12 demos / 249 rounds /
498 team-rounds; no real player names, SteamIDs, raw rows or demo data are
present — only trees, linear weights, residual quantile tables, outcome death
patterns, award/late-spend distributions and static-prior bucket stats).

It is embedded via `include_str!` as the built-in behavior model in
`gegenschlag-core::enemy_economy::behavior` and can be overridden by an
optional `enemyBehavior` object in local `<dataDir>/calibration.json`
(ruleset-version guarded/validated like other overlays). Regenerate with:

```sh
node scripts/enemy-economy/calibrate_enemy_economy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out fixtures/enemy-economy/behavior-2025.12.json \
  --version behavior-2025.12.1
```

The fixture is calibrated on professional demo matches; treat it as a
transparent prior with domain-shift risk for local friend-stack sessions, and
recalibrate locally when session data is available. See
`docs/enemy-economy-estimation.md`.

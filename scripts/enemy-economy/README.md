# Enemy-economy research: ground truth, observables, evaluation harness, pilots

Offline-only research tooling for estimating the enemy team's money / buy
state / equipment from live-observable evidence. Nothing here is live input;
real demos and outputs stay gitignored under `eval/` (they contain real player
IDs/names). See [`docs/enemy-economy-research-handoff.md`](../../docs/enemy-economy-research-handoff.md)
for the full problem definition, mathematical options, pilot results and
handoff to the second agent.

## Files

- `extract_ground_truth.mjs` — parses all local demos (via DemoLab's parser)
  and writes per-demo ground truth: per-round winner/reason/bomb events/kills,
  loss-bonus/win/CT bonus/planter/defuser/T-defused/kill-award income lines,
  per-team/per-player pre-buy money, post-buy money, spent, equipment value,
  inventory/loadout, actual structural buy tags, next-round pre-buy money,
  residuals and cumulative match stats.
- `extract_observables.mjs` — derives per-demo/POV/round **observable**
  records from ground truth (no enemy truth fields): `publicBefore` (what GSI
  reveals before round start), `scoreboardKdaFreeze` (roster + K/D/A/HS/damage),
  `scoreboardMoneyFreeze` (optional money/equipment snapshot; visibility in
  real CS2 is unvalidated), and `roundEvents` (killfeed kills + bomb events +
  round outcome) that must only be consumed **after** predicting that round.
- `evaluate.mjs` — prediction-vs-ground-truth metrics harness (MAE/RMSE/bias/
  median AE/within-$ thresholds/interval coverage/width, buy-tag accuracy,
  confusion, Brier/log-loss, macro-F1, per-player metrics, breakdowns by
  actual buy tag, round bucket, side, demo, evidence regime).
- `pilot_estimators.mjs` — first-agent pilot baselines/probes (static
  calibration prior; public-only rules particle filter; +killfeed;
  +scoreboard-money snapshot); kept for history/feasibility comparison.
- `calibrate_enemy_economy.mjs` — fits the versioned
  `EnemyBehaviorCalibration` (CART team policy/tag trees, per-player linear
  spend/equip models + hierarchical residual quantile tables, death outcome
  patterns, kill-award/late-spend/static-prior tables) from demo ground truth;
  supports `--out` for the full aggregate fixture or `--lodo-dir` for
  leave-one-demo-out fold models. Aggregate parameters only; no identifiers.
- The Rust core implementation lives in
  [`crates/gegenschlag-core/src/enemy_economy/`](../../crates/gegenschlag-core/src/enemy_economy/)
  and is evaluated by the engine binary
  [`crates/gegenschlag-engine/src/bin/enemy_economy_eval.rs`](../../crates/gegenschlag-engine/src/bin/enemy_economy_eval.rs)
  (`enemy-economy-eval`); outputs prediction JSONL consumed by `evaluate.mjs`.
  See [`docs/enemy-economy-estimation.md`](../../docs/enemy-economy-estimation.md)
  for methods, calibration/LODO results, ablations and blockers.

## Rust estimator / calibration / evaluation commands

```sh
# fit aggregate calibration fixture + LODO folds
node scripts/enemy-economy/calibrate_enemy_economy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out fixtures/enemy-economy/behavior-2025.12.json \
  --version behavior-2025.12.1
node scripts/enemy-economy/calibrate_enemy_economy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --lodo-dir eval/enemy-economy/calibration/lodo

# run Rust estimator modes (list: enemy-economy-eval --list-modes)
cargo build --locked -p gegenschlag-engine --bin enemy-economy-eval
./target/debug/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/enemy-economy/predictions_rust_final \
  --modes all --particles 512
# held-out LODO run
./target/debug/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/enemy-economy/predictions_rust_lodo_final \
  --lodo-calibration-dir eval/enemy-economy/calibration/lodo \
  --modes scoreboard_money_noisy --particles 512
# evaluate any prediction JSONL with evaluate.mjs (as above)
```

Final key results (full calibration, 512 particles, 498 team-rounds; see
docs/enemy-economy-estimation.md for full tables and LODO):

| Mode | team pre MAE | post MAE | equip MAE | player post MAE | team tag acc |
| --- | ---: | ---: | ---: | ---: | ---: |
| public | 3853 | 4356 | 3113 | — | 0.791 |
| killfeed | 3039 | 3498 | 2853 | 1022 | 0.813 |
| scoreboard_kda | 3069 | 3527 | 2876 | 1023 | 0.811 |
| scoreboard_money_noisy | 1382 | 1554 | 1095 | 407 | 0.875 |
| killfeed_scoreboard_money_oracle | 135 | 0 | 0 | 0 | 0.938 |

Iteration 2 note: particle-estimator intervals now keep posterior spread for
noisy vision rows and apply the versioned per-regime conformal calibration
fixture by default (pass `--no-interval-calibration` for raw quantile
intervals); see
[`docs/economy-estimation-iteration2.md`](../../docs/economy-estimation-iteration2.md).
`enemy-economy-eval` supports deterministic OCR/identity noise modes
(`killfeed_noisy`, `killfeed_heavy_noise`, `scoreboard_kda_noisy`,
`scoreboard_money_noisy`, `scoreboard_money_heavy_noisy`,
`scoreboard_money_partial_noisy`, `scoreboard_money_sparse_noisy`,
`scoreboard_equip_only_noisy`, ...), `--noise-seed`, `--noise-scale`,
`--particles`, `--calibration`, and `--lodo-calibration-dir`. Real
demo-derived eval artifacts must stay under gitignored `eval/`.

## Original pilot commands

```sh
# 1) Ground truth for all local demos (12 demos, 249 rounds, 498 team-rounds)
node scripts/enemy-economy/extract_ground_truth.mjs \
  --demos-dir /home/k0valik/projects/demo_lab/demos \
  --out-dir eval/enemy-economy/ground-truth

# 2) Observable observation records (2 POVs per demo: one initial CT, one initial T)
node scripts/enemy-economy/extract_observables.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/enemy-economy/observables.jsonl

# 3) Pilot predictions (writes one JSONL per mode)
node scripts/enemy-economy/pilot_estimators.mjs \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/enemy-economy/predictions \
  --modes prior,public,killfeed,scoreboard_money

# 4) Evaluate against ground truth
node scripts/enemy-economy/evaluate.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions eval/enemy-economy/predictions/killfeed.jsonl \
  --out eval/enemy-economy/reports/killfeed.report.json
```

## Ground-truth schema (`eval/enemy-economy/ground-truth/<slug>.json`)

- `demo`: file, map, tickrate, patchVersion, rounds, players.
- `rounds[]`: `round`, `halfStart`, `overtime`, tick bounds, `winner`,
  `reason`, bomb facts (`planted/plantedTick/planter/bombSite`,
  `defused/defusedTick/defuser`, `exploded/explodedTick`), `tDeaths`/
  `tDeathsCount`/`ctTeamKillBonusPerPlayer`, `lossBonusPaid{CT,T}`,
  `scoreBefore/After`, `lossStreakBefore/After`, `expectedStartMoney`,
  `bombEvents[]`, `kills[]` (attacker/victim/assister/team/weapon/headshot/
  teamkill/award/tick), `teams{CT,T}`.
- `teams[side].players[steamid]`:
  - freeze-end truth: `preBuyMoney` (`balance + cash_spent_this_round` before
    buys), `postBuyMoney` (`balance` after freeze buys), `spent`
    (`cash_spent_this_round` at freeze end), `spentAtEnd`, `lateSpend`,
    `preEndMoney` (balance at `endTick-1`), `endTickMoney`, `equipValue`,
    `inventory`, `armorValue`, `hasHelmet`, `hasDefuser`, `nadeCount`,
    `primary`, `rifles`, `actualTag` (observed-loadout heuristic
    `full/half/force/eco`).
  - income truth: `incomeLines[]`, `roundEndIncomeLines[]`, `roundEndIncome`,
    `totalRoundIncome`, `lateKillAwards`, `latePlantBonus`,
    `predictedNextMoney` (using `preEndMoney + late awards + round-end income`
    capped at $16,000), `nextPreBuyMoney` (observed next round freeze pre-buy),
    `incomeResidual` (`null` on last round or next-half reset), plus
    `killAwards`, `plantBonus`, `defuseBonus`, `winReward`, `lossBonus`,
    `tDefusedBonus`, `ctTeamBonus`, `timeoutZero`, `roundKills`,
    `roundHeadshots`, `aliveAtEnd`, `diedAtTick`, `diedAfterEndTick`.
  - scoreboard-like stats: `matchStatsBefore/After`
    `{kills,assists,deaths,headshots,damage}`.
- `teams[side].totals`: sum/avg `preBuyMoney`, `postBuyMoney`, `spent`,
  `equipValue`, `avg*`; `teams[side].structureTag` (structural label:
  `full` if >=4 rifle/AWP + armor, `half` if >=2 rifles or >=3 primaries,
  `force` if >=2 primaries / 1 primary / equip thresholds, else `eco`),
  `demoLabAvgEquipTag`, `playerTagVotes`.
- `index.json`: demos, corpus totals, income-model exactness summary.

**Ground-truth accuracy:** corpus 12 demos / 249 rounds / 498 team-rounds /
1,647 kills / 35 players; outcomes `t_killed 88, ct_killed 74,
bomb_exploded 43, bomb_defused 29, time_ran_out 15`; bombs planted 134,
defused 29, exploded 52. Next-money residual is exact on **2,225 / 2,230
(99.78%)** player-round transitions; the 5 mismatches are the known
post-round bomb-explosion timing edge in one inferno round (documented in
`docs/rules.md`).

## Observables schema (`eval/enemy-economy/observables.jsonl`)

One line per `(demo, POV, round)` (default 2 POVs per demo, 498 total):

- `publicBefore`: map/round/halfStart/overtime/expectedStartMoney/scoreBefore/
  lossStreakBefore + local POV freeze-end state (money post-buy, equip,
  inventory, armor/helmet/kit, actual tag).
- `scoreboardKdaFreeze[]`: all 10 players' roster (steamid/name/side) +
  `kills/deaths/assists/headshots/damage` before the round (roster identity
  source for OCR resolution).
- `scoreboardMoneyFreeze[]`: all 10 players' true freeze-end
  `moneyPostBuy`/`equipmentValue` — an oracle-like snapshot for assimilation
  studies; **real CS2 TAB scoreboard money visibility is unvalidated** (may be
  mode/observer dependent).
- `roundEvents`: `kills[]` (full killfeed facts with awards),
  `bombEvents[]` (type/tick/player/site), `outcome` (winner/reason, bomb
  flags/ticks, loss bonus paid, score/streak after). **These happen during/
  after the round and must not be used to predict the same round's freeze-end
  state**; consume them only to update state for the next round.

## Prediction schema (JSONL)

```json
{
  "demo": "g2-vs-ninjas-in-pyjamas-m1-nuke",
  "round": 5, "side": "T", "phase": "freeze_end",
  "targets": {
    "team_pre_buy_money": {"point": 12000, "low": 8000, "high": 16000},
    "team_post_buy_money": {"point": 3000, "low": 1000, "high": 6000},
    "team_spent": {"point": 9000, "low": 5000, "high": 12000},
    "team_equip_value": {"point": 18000, "low": 12000, "high": 24000},
    "team_next_pre_buy_money": {"point": 9000, "low": 5000, "high": 13000},
    "team_buy_tag": {"point": "full", "distribution": {"full": 0.6, "half": 0.2, "force": 0.1, "eco": 0.1}},
    "players": {
      "<steamid or name>": {
        "pre_buy_money": {"point": 2400},
        "post_buy_money": {"point": 600},
        "spent": {"point": 1800},
        "equip_value": {"point": 3600},
        "buy_tag": {"point": "full"}
      }
    }
  },
  "evidence": ["public", "killfeed"],
  "pov": "<local POV steamid>"
}
```

`demo` accepts slug (filename without `.dem`) or filename; `side` is the
enemy side being predicted. Optional `phase` defaults to `freeze_end`.
Missing targets are reported as missing coverage, not scored as zero.
`team_next_pre_buy_money` truth is the sum of enemy players' observed next
round pre-buy money (null on final round); it is intended for round-end
forecasts (consume current round outcome/events first). Buy tags are scored
against `teams[side].structureTag` (`full/half/force/eco`; `pistol`/unknown
input tags are mapped to `eco`).

## Pilot results (exploratory, in-sample, **not** final estimator)

Hand-tuned behavioral particle filter (240 particles, deterministic seeded,
10th/90th percentile intervals), evaluated on all 498 team-rounds:

| Evidence regime | post-buy MAE | post-buy RMSE | post-buy cover | equip MAE | pre-buy MAE | spent MAE | team tag acc / macroF1 / Brier |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| Static calibration prior | 7,117 | 10,597 | 30% | 10,117 | 8,794 | 7,108 | 59.0% / 0.300 / 0.677 |
| Public rules particle filter | 8,104 | 10,790 | 58% | 4,953 | 6,782 | 5,530 | 79.7% / 0.553 / 0.344 |
| + killfeed + roster KDA | 7,953 | 10,266 | 55% | 4,941 | 6,484 | 5,581 | 77.5% / 0.528 / 0.348 |
| + scoreboard money/equip snapshot | 0 | 0 | 100% | 0 | 107 | 107 | 76.3% / 0.599 / 0.320 |

Additional killfeed-regime per-player metrics (2,490 player-rounds):
`post_buy_money` MAE 1,797 (bias +1,020), `pre_buy_money` MAE 1,480,
`equip_value` MAE 1,112, per-player buy-tag accuracy 77.2% / macroF1 0.454.
The scoreboard-money regime per-player post-buy/equip MAE 0 by
construction (direct snapshot assimilation), per-player buy-tag accuracy 95.1%.

Interpretation/caveats:

- The crude particle filter systematically over-estimates carried cash (hidden
  spend/intent modeling dominates error); killfeed exact income/deaths only
  modestly reduces error without buy observation.
- A scoreboard money/equipment measurement (if real vision can provide it)
  is by far the strongest evidence: post-buy/equip errors collapse and
  pre-buy money tracking becomes excellent because rules income + killfeed are
  nearly exact; team buy-intent tag remains harder.
- Scoreboard money was used as an oracle snapshot (visible at freeze end), and
  the behavior model is hand-tuned in-sample; treat metrics as feasibility
  signals, not final accuracy claims.

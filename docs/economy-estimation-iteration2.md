# Economy estimation/forecasting iteration 2: multi-round horizons, interval calibration and post-match smoothing

Status: **iteration 2 complete on branch `feature/economy-estimation-iteration2`** (continued by [`economy-estimation-iteration3.md`](economy-estimation-iteration3.md): calibrated future-outcome model, quantile/conformal forecast intervals, causal-prior smoothing, refined interval regimes)
(created from `main` at `f174ce9`), 2026-12-27. This slice extends the generic
economy foundation ([`economy-estimation-foundation.md`](economy-estimation-foundation.md))
and enemy-economy calibration/estimation with three additive improvements:

1. **Multi-round scenario forecasting** (`RuleScenarioForecaster` horizon
   `1..=4`, per-step `horizonSteps`, optional `futureStepScenarios`, exact
   rules inside horizon recursion, explicit speculative vs direct/scenario
   basis).
2. **Interval uncertainty fix + versioned conformal calibration**: noisy
   vision scoreboard rows no longer collapse reported intervals to zero-width,
   plus a deterministic per-observable-regime/target directional conformal
   calibration fixture with LODO evaluation.
3. **Post-match (non-causal) team smoothing**: a deterministic grid
   forward-backward/MAP smoother over completed rounds with sparse noisy
   post-buy snapshots, exposed as a pure core API and a stateless additive
   protocol method (`economy.smooth`), evaluated offline on all 12 demos.

All real-demo-derived artifacts remain gitignored under `eval/`; committed
files contain code, aggregate fixture parameters, scripts, synthetic tests and
docs only. No Windows/live CS2 validation is claimed; live behavior priors
remain calibrated from the local 12-demo corpus.

---

## 1. Multi-round scenario forecasting

### Implementation

- `crates/gegenschlag-core/src/economy_estimation/forecast.rs`:
  - `ForecastOptions.horizon` now accepts `1..=MAX_FORECAST_HORIZON` (`4`);
    horizon 1 keeps the exact original shape/behavior. `horizon > 1` requires
    `includeNextBuy=true` (next-round purchases are needed to evolve later
    state); clear `INVALID_REQUEST` errors otherwise.
  - `ForecastOptions.futureStepScenarios: Vec<Vec<ForecastScenario>>` lets
    callers supply explicit/scenario-aware outcomes for future unobserved
    rounds (index 0 = step 2 / round `from_round + 2`, etc.). Missing/empty
    entries fall back to transparent default branches built from
    `defaultWinProbability` / `defaultObjectiveProbability` (basis
    `speculative`).
  - `EconomyForecast` adds `horizonSteps: Vec<ForecastStep>` (empty for
    horizon 1 to preserve the original wire shape). Each `ForecastStep` has
    `step`, `targetRound`, `branches`, `expected`, `assumptions`, `unknowns`.
    For horizon > 1 the top-level `branches`/`expected` mirror the terminal
    step and `targetRound = from_round + horizon`.
  - Recursion reconstructs a per-path freeze-end `EconomyEstimate` from the
    previous step's `nextRound*` metrics, advances the loss-bonus tracker and
    a synthetic public frame (score/streak/round/half-start/start-money), and
    expands the next step over the configured/transparent scenarios. Branch
    labels are path-joined (`parent>child`); branch probabilities are joint
    path probabilities; `expected` weights by normalized path probability and
    emits a conservative envelope interval (not a calibrated multi-step
    quantile mixture).
  - Exact deterministic rules remain exact conditioned on each path: half/OT
    resets (`$800*5` / `$12,500*5`), loss-bonus update/reset, win/objective
    rewards, caps. Calibrated behavior drives hidden spend/equipment/deaths;
    unknown future killfeed/deaths remain explicit unknowns/assumptions.
- Docs/protocol: `docs/protocol.md` `economy.forecast` section documents
  horizon/futureStepScenarios/horizonSteps; engine `economy.forecast` already
  forwards deserialized `ForecastOptions` through `forecast_subjects`.
- Tests: `horizon_two_forecasts_half_reset_and_future_scenarios`
  (round 13 $4,000 and round 25 $62,500 exact resets inside horizon, explicit
  future-step scenario path labels), `horizon_validation_errors_are_explicit`,
  plus an engine runtime replay/determinism test for horizon 2.

### Offline evaluation (12 demos, 498 team-rounds per mode; release binary)

Harness: `economy-foundation-eval --forecast-horizons 1,2,3
--forecast-arms generic-rules,enemy-economy-particle
--forecast-policies speculative,oracle`, predictions keyed at target round and
scored with `scripts/enemy-economy/evaluate.mjs` against demo ground truth.
`speculative` uses default 0.5 win / 0.3 objective branches for future rounds;
`oracle` is an **evaluation-only non-causal** scenario supplying actual future
outcomes to isolate propagation/behavior error from outcome-uncertainty error.

Enemy-side `team_pre_buy_money` forecast MAE (coverage / mean width) at target
round `from_round + h`; n = 474/450/426 for h = 1/2/3:

| Mode | Arm | Policy | h=1 | h=2 | h=3 |
| --- | --- | --- | --- | --- | --- |
| public | particle | speculative | 4020 (0.94 / $18.7k) | 5746 (1.00 / $38.3k) | 7021 (1.00 / $50.8k) |
| public | particle | oracle-future | 4020 (0.94 / $18.7k) | 4591 (1.00 / $28.7k) | 5439 (1.00 / $38.3k) |
| public | generic-rules | speculative | 6749 (1.00 / $47.6k) | 7814 (1.00 / $58.9k) | 7675 (1.00 / $61.9k) |
| public | generic-rules | oracle-future | 6749 (1.00 / $47.6k) | 6673 (1.00 / $51.0k) | 6694 (1.00 / $52.9k) |
| killfeed | particle | speculative | 3201 (0.98 / $19.6k) | 4574 (1.00 / $44.2k) | 6340 (1.00 / $58.9k) |
| killfeed | particle | oracle-future | 3201 (0.98 / $19.6k) | 3093 (1.00 / $34.7k) | 4156 (1.00 / $46.4k) |
| killfeed | generic-rules | speculative | 3009 (1.00 / $44.5k) | 4774 (1.00 / $58.2k) | 6410 (1.00 / $63.0k) |
| killfeed | generic-rules | oracle-future | 3009 (1.00 / $44.5k) | 3283 (1.00 / $50.2k) | 4441 (1.00 / $53.2k) |

Full target metrics (post/spent/equip/tag) were also generated under gitignored
`eval/economy-foundation/iter2_forecast_reports/` (enemy + own roles). Own-team
results follow the same pattern (e.g. killfeed particle oracle-future pre:
h1 $2,530, h2 $2,824, h3 $3,995; speculative h3 $6,221).

Interpretation / honest limits:

- With actual future outcomes (`oracle-future`), recursive rule propagation
  remains informative at h2 (`$3,093` killfeed particle, near h1 `$3,201`) and
  degrades moderately by h3 (`$4,156`, +30%) due to compounding calibrated
  hidden-purchase uncertainty and coarse branch envelopes.
- With transparent default future probabilities (`speculative`), error rises
  steeply with horizon (killfeed particle pre `$3,201 → $4,574 → $6,340`). The
  default 0.5/0.3 split is **not a learned win-probability model**; result
  labels/basis stay `speculative` for those branches and top-level basis
  reflects the worst branch. A calibrated round-outcome model (score/loss
  streak/side/economic state → winner × objective) is the clear next lever.
- h2/h3 intervals cover 100% with very wide envelopes (`$28k–$63k` pre width)
  because `expected_branch` takes the union envelope across branch/metric
  intervals. They are honest conservative bounds, not efficient 80% intervals;
  branch-envelope quantile calibration/pruning is remaining work.
- Deterministic rules checks pass inside the recursion (half/OT resets exact;
  branch paths deterministic). No live/win-probability claim is made.

---

## 2. Interval uncertainty and conformal calibration

### 2.1 Noisy observation interval fix (point estimates unchanged)

Finding from report inspection: noisy vision scoreboard modes showed very low
per-player post-buy/equipment interval coverage (e.g. `scoreboard_money_noisy`
player post coverage 34.8%, equip 26.4% in the previous slice) because whenever
a slot/team row had an observed value, the reported interval collapsed to
zero width around the noisy observed/assimilated value (`low == point ==
high`). That is only honest for exact/direct observations, not noisy OCR/vision
rows.

Fix in `crates/gegenschlag-core/src/enemy_economy/estimator.rs`:

- `ObservationFlags` tracks per-slot observation precision
  (`enemy_money_precise`, `enemy_equip_precise`): direct GSI/manual rows are
  precise; vision rows are precise only when confidence ≥ 0.999 (e.g. oracle
  confidence-1.0 snapshots); noisy confidence rows stay fused with the prior.
- Exact zero-width reporting is now only used when all observed rows are
  precise (`all_precise_money`/`all_precise_equip`) or per player when that
  slot is precise. Noisy observed rows use posterior quantiles around the
  fused posterior mean, so measurement/OCR uncertainty is retained.
- Point estimates/MAE are unchanged; only interval widths/coverage change.
  Regression test `noisy_vision_money_rows_keep_interval_spread`.

Measured effect on the same 512-particle, 12-demo raw predictions (old → new):

| Mode | Metric | Old coverage / width | New coverage / width | MAE |
| --- | --- | --- | --- | ---: |
| scoreboard_money_noisy | player post | 0.35 / $1,245 | 0.90 / $1,565 | 407 |
| scoreboard_money_noisy | player equip | 0.26 / $807 | 0.79 / $1,184 | 350 |
| scoreboard_money_noisy | team post | 0.79 / $5,285 | 0.87 / $5,436 | 1554 |
| scoreboard_money_noisy | team equip | 0.74 / $3,889 | 0.85 / $4,118 | 1095 |
| killfeed_scoreboard_money_noisy | player post | 0.34 / $1,041 | 0.89 / $1,356 | 382 |
| killfeed_scoreboard_money_noisy | player equip | 0.26 / $774 | 0.79 / $1,150 | 344 |
| scoreboard_money_heavy_noisy | player post | 0.73 / $2,943 | 0.93 / $3,078 | 823 |
| scoreboard_money_heavy_noisy | player equip | 0.57 / $1,817 | 0.80 / $2,010 | 610 |
| scoreboard_money_sparse_noisy | player post | 0.77 / $2,960 | 0.95 / $3,065 | 808 |
| scoreboard_money_sparse_noisy | player equip | 0.64 / $2,015 | 0.80 / $2,138 | 610 |

Public/killfeed modes without noisy snapshots are unchanged by this fix.

### 2.2 Per-regime directional conformal interval calibration

Remaining team-level mismatches after 2.1: public/killfeed post/spent and
heavy-noise killfeed under-cover (~0.71–0.78) while scoreboard-money regimes
over-cover pre/post/next (~0.84–0.90). One global inflation factor cannot fit
both. Added:

- `crates/gegenschlag-core/src/economy_estimation/interval_calibration.rs`:
  - `IntervalRegime` derived only from observable evidence:
    `public`, `killfeed`, `kda_only`, `scoreboard_money`,
    `scoreboard_equip_only` (priority money rows > equip rows > killfeed >
    KDA-only > public; helpers for generic frames and legacy enemy
    observations).
  - `IntervalCalibration` (`version`, nominal/target coverage, per regime ×
    target directional `IntervalScale {lower, upper, samples}`, per-target
    fallback, notes) with validation, JSON round-trip, `builtin()`, and
    `apply_money`/`apply_numeric`/`apply_enemy_estimate`/`apply_enemy_forecast`/
    `apply_economy_estimate`.
  - Scaling is around the point: `low' = point - lower*(point-low)`,
    `high' = point + upper*(high-point)`, bounded to `[0,$80k]` for cash,
    preserving point values. Zero-width exact rules/direct observations stay
    unchanged. Only team-level targets (`pre`, `post`, `spent`, `equip`,
    `next`) are calibrated; per-player posterior intervals are not rescaled by
    team factors.
  - Applied inside the particle estimator after manual overrides and to
    next-round pre-buy forecasts; configurable via additive
    `EnemyEstimatorConfig.use_interval_calibration` (default true) and
    optional `interval_calibration` override. A calibration note with version,
    regime and scale factors is appended to affected metric assumptions.
- Fixture: `fixtures/economy-foundation/interval-calibration-2025.12.json`
  (version `interval-conformal-2025.12.1`, aggregate scales only; no demo/raw
  rows). Fitted by new script
  `scripts/economy-foundation/calibrate_interval_calibration.mjs`.
- Calibration procedure: per `(regime, target)`, compute normalized lower/upper
  residual ratios from all nonzero-width intervals
  (`(point-truth)/(point-low)`, `(truth-point)/(high-point)`); use empirical
  quantile at level `1-(1-0.8)/2 = 0.9` per tail (directional conformal two-sided
  ~80% target; exact zero-width intervals excluded from fitting and untouched
  at apply time). Fitting uses 12-demo raw particle predictions across all 20
  evidence/noise modes (44,388 target samples). Evaluation uses
  leave-one-demo-out (LODO) fold scales.

LODO held-out results (overall and selected regime/target; raw → LODO):

| Slice | Raw cov / width | LODO cov / width |
| --- | --- | --- |
| Overall (n=44,388) | 0.827 / $7,042 | 0.817 / $6,958 |
| LODO global target-only ablation | — | 0.816 / $6,857 |
| scoreboard_money pre | 0.875 / $4,371 | 0.828 / $3,812 |
| scoreboard_money post | 0.882 / $4,406 | 0.844 / $3,964 |
| scoreboard_money next | 0.877 / $4,517 | 0.814 / $3,864 |
| scoreboard_money equip | 0.877 / $3,609 | 0.843 / $3,287 |
| scoreboard_money spent | 0.829 / $5,901 | 0.804 / $5,638 |
| killfeed post | 0.746 / $10,313 | 0.799 / $10,761 |
| killfeed spent | 0.733 / $10,545 | 0.802 / $11,688 |
| killfeed pre | 0.778 / $9,107 | 0.808 / $9,570 |
| public equip | 0.861 / $8,250 | 0.800 / $7,104 |
| public spent | 0.768 / $10,596 | 0.798 / $11,006 |
| scoreboard_equip_only spent | 0.741 / $11,664 | 0.803 / $12,707 |
| scoreboard_equip_only equip | 0.826 / $4,923 | 0.792 / $4,689 |
| kda_only spent | 0.753 / $10,151 | 0.803 / $11,060 |

Ablation: global target-only scaling fixes some overall width but badly
mixes regimes (LODO killfeed post coverage 0.747 and public/killfeed next
0.746–0.754 under-cover, while scoreboard_money pre/post/next over-cover
0.861–0.879 and public equip 0.830), whereas regime-specific scaling moves
each observable regime close to nominal. For
snapshot regimes, width shrinks meaningfully (`scoreboard_money` pre -13%,
next -14%, post -10%, equip -9%) while coverage drops from over-covered ~0.88
to ~0.81–0.84. For hidden-cash/killfeed/public spent/post under-coverage,
intervals widen 4–11% to restore ~80% coverage.

Runtime verification (full-fit fixture embedded, selected modes, 512
particles; raw-new → calibrated; MAE unchanged):

| Mode | pre cov/width | post cov/width | spent cov/width | equip cov/width | next cov/width |
| --- | --- | --- | --- | --- | --- |
| public | 0.80/10285 → 0.81/10395 | 0.75/11423 → 0.78/11734 | 0.73/12046 → 0.77/12511 | 0.82/9243 → 0.75/7922 | 0.78/10826 → 0.82/11199 |
| killfeed | 0.81/8695 → 0.86/9140 | 0.79/9844 → 0.83/10253 | 0.78/10288 → 0.84/11417 | 0.83/8875 → 0.83/8810 | 0.81/9133 → 0.85/9589 |
| scoreboard_money_noisy | 0.90/5045 → 0.85/4398 | 0.87/5436 → 0.83/4899 | 0.84/7219 → 0.81/6911 | 0.85/4118 → 0.80/3752 | 0.89/5597 → 0.84/4798 |
| scoreboard_money_heavy_noisy | 0.86/8221 → 0.80/7398 | 0.82/9193 → 0.80/8562 | 0.76/10536 → 0.75/10375 | 0.86/6949 → 0.80/6324 | 0.86/8832 → 0.77/7905 |
| scoreboard_money_sparse_noisy | 0.84/8281 → 0.82/7880 | 0.82/8971 → 0.82/8934 | 0.78/10930 → 0.80/11049 | 0.86/7250 → 0.80/6306 | 0.84/8871 → 0.84/8843 |
| killfeed_scoreboard_money_noisy | 0.88/3936 → 0.82/3435 | 0.85/4557 → 0.80/4114 | 0.83/5898 → 0.80/5646 | 0.84/3973 → 0.81/3621 | 0.88/4285 → 0.81/3675 |
| scoreboard_money_oracle | 0.88/1584 → 0.87/1390 | exact/exact | 0.88/1584 → 0.87/1513 | exact/exact | 0.89/1864 → 0.87/1603 |
| scoreboard_equip_only_noisy | 0.81/10284 → 0.81/10197 | 0.77/11407 → 0.79/11530 | 0.74/11896 → 0.80/12987 | 0.72/4218 → 0.82/4207 | 0.80/10835 → 0.79/10713 |

Limits: pooled regimes include slightly heterogeneous sub-modes (e.g. pure
`public` equip lands at 0.75 coverage after scaling despite LODO regime 0.80;
heavy-noise next lands at 0.77); oracle/equip-only exactness is preserved.
`generic-rules`/rule-envelope intervals are intentionally not recalibrated
(they remain wide deterministic envelopes). Calibration scales are inherited
from pro-demo behavior/noise assumptions, not a guarantee for friend-stack
matches; the pre-observation interval method fix generalizes to any vision
input because it only distinguishes precise vs noisy observation confidence.

---

## 3. Post-match (non-causal) team smoothing

### Implementation

- `crates/gegenschlag-core/src/economy_estimation/smoothing.rs`
  (`economy-postmatch-smoothing-2025.12.1`, method `team_grid_map_smoother_v1`):
  - `SmoothingRoundInput`: round, `team_income` (exact/expected deterministic
    team income between post-buy and next pre-buy), `income_sigma`,
    optional `pre_reset` (half/OT start exact team pre-buy total),
    optional `observed_post_buy` + `observation_sigma`, per-round spend-ratio
    prior (`spend_ratio_mean`/`spend_ratio_sigma`/`spend_sigma_floor`).
  - `TeamSmoothingConfig`: grid step (default `$250`), max cash (`$80,000`),
    posterior interval quantiles (10th–90th), optional initial pre-buy prior
    for sequences not starting at a reset.
  - `smooth_team_rounds`: deterministic forward-backward dynamic programming
    over discretized team end-of-round cash states; Gaussians in log space
    including the normalizer; exact income recurrence
    `end_r = pre_r - spend_r + income_r`, feasibility `0 <= spend_r <= pre_r`;
    observation Gaussian likelihood on post-buy snapshots; half/OT resets split
    independent segments; forward-backward pairwise marginals produce spend
    posterior bands. Outputs `pre_buy_money`, `post_buy_money`, `spent`,
    `end_cash` bands plus `team_income`, `has_observation`, explicit
    `post_match: true`, `causal: false`, method/version, nominal coverage and
    assumptions. No IO/RNG/network; deterministic replay.
  - Explicit approximation: team-level `$80k` cap rather than exact per-player
    `$16k` cap/individual attribution; team income supplied by caller; spend
    prior is caller-supplied ratio prior (e.g. causal/static calibration).
- Engine/protocol seam: additive stateless method `economy.smooth`
  (`protocol.rs` dispatch + `Engine::economy_smooth` in `engine.rs`) taking
  `{rounds: [...], config?: {...}}` and returning
  `{postMatch: true, causal: false, method, version, rounds: [...]}`. It does
  not touch live session state; contract (`contracts/demolab-contract.json`)
  and `docs/protocol.md` updated. Tests cover half-reset exactness,
  determinism, future-observation influence, segment independence and
  validation errors.
- Offline evaluator `crates/gegenschlag-engine/src/bin/economy_smoothing_eval.rs`
  (`economy-smoothing-eval`): reads observables (12 demos, 2 POVs = 498
  team-rounds), computes team income from observable outcomes + perfect
  simulated killfeed via `cs2-2025.12` rules (loss ladder, objective/win
  reward, planter/defuser/T-defused/CT-bonus/kill awards/timeout-zero), builds
  spend-ratio priors from the embedded static bucket (`spent_mean/pre_mean`,
  sigma from p10–p90), simulates noisy team post-buy snapshots from observable
  scoreboard rows (team-level Gaussian sigma `$450`, 4% gross outliers
  `±$1500`, deterministic seeded), runs three post-match scenarios
  (`prior_only`, `sparse_noisy` every 3rd round, `dense_noisy` every round)
  and emits predictions with explicit `postMatch: true, causal: false`.
  (No ground truth is used as an estimator input; the snapshot simulation
  starts from observable freeze money rows like the other eval harnesses.)

### Offline results (498 team-rounds, 12 demos, grid step $250)

| Scenario | pre MAE / coverage / width | post MAE / coverage / width | spent MAE / coverage / width |
| --- | --- | --- | --- |
| prior_only (no snapshots) | $5,719 / 0.63 / $14,057 | $6,597 / 0.59 / $15,883 | $5,751 / 0.69 / $16,643 |
| sparse_noisy (every 3rd round, σ$450 + outliers) | $3,529 / 0.67 / $8,540 | $3,740 / 0.67 / $9,169 | $5,423 / 0.62 / $13,788 |
| dense_noisy (every round, σ$450 + outliers) | **$357 / 0.79 / $926** | **$348 / 0.79 / $1,039** | **$515 / 0.77 / $1,418** |

For reference, causal particle-filter killfeed (no snapshots) pre/post/spent
MAE is `$3,039/$3,498/$3,648`; causal noisy scoreboard-money pre/post/spent
is `$1,382/$1,554/$2,199`. Observations:

- Post-match smoothing with sparse future snapshots cuts prior-only pre/post
  error by ~38–43% (`$5,719→$3,529` pre, `$6,597→$3,740` post) and brings
  interval widths down roughly 40%; dense noisy snapshots collapse error to
  `$350–$500` (near oracle-snapshot causal levels) and ~0.79 coverage.
- Sparse smoothing is roughly comparable to causal killfeed without snapshots
  on pre error and worse on post/spent because the smoother's prior is a
  static bucket ratio rather than the causal particle posterior, and it
  approximates per-player caps/attribution at team level. Feeding causal
  estimates as per-round priors (and wiring saved-session snapshots/ledger
  into the engine replay path) is the natural next step.
- Intervals are honest but under-cover in prior-only/sparse (0.62–0.69 vs
  nominal 0.80) because unmodeled late-spend/caps/prior shift adds process
  error; dense coverage approaches nominal (`0.79/0.79/0.77`). Smoothing
  intervals are not yet conformal-calibrated; report point/interval together
  and treat non-causal smoothing as an offline refinement tool.
- Outputs are deterministically seeded and always marked `postMatch: true`,
  `causal: false`; no live path consumes them automatically.

---

## 4. Reproducible commands

```sh
# baseline/target release build (all offline eval harnesses)
cargo build --release --locked -p gegenschlag-engine \
  --bin enemy-economy-eval --bin economy-foundation-eval --bin economy-smoothing-eval

# 1) multi-round horizon forecasts (h1/h2/h3, speculative vs evaluation-only oracle)
./target/release/economy-foundation-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter2_predictions \
  --modes public,killfeed \
  --arms generic-rules,enemy-economy-particle --particles 64 \
  --forecast-horizons 1,2,3 \
  --forecast-arms generic-rules,enemy-economy-particle \
  --forecast-policies speculative,oracle
# evaluate each forecast JSONL with scripts/enemy-economy/evaluate.mjs

# 2a) raw particle predictions across all 20 evidence/noise modes (calibration fit input)
./target/release/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter2_raw_predictions \
  --modes all --particles 512 --no-interval-calibration

# 2b) fit committed conformal interval fixture + LODO report
node scripts/economy-foundation/calibrate_interval_calibration.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter2_raw_predictions \
  --out fixtures/economy-foundation/interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/interval-calibration-report.json

# 2c) verify runtime calibration on selected modes (remove --no-interval-calibration)
./target/release/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter2_calibrated_predictions \
  --modes public,killfeed,killfeed_noisy,killfeed_heavy_noise,scoreboard_money_noisy,scoreboard_money_heavy_noisy,scoreboard_money_sparse_noisy,scoreboard_money_oracle,scoreboard_equip_only_noisy,killfeed_scoreboard_money_noisy \
  --particles 512
# evaluate with scripts/enemy-economy/evaluate.mjs

# 3) post-match team smoothing evaluation (prior-only vs sparse/dense noisy snapshots)
./target/release/economy-smoothing-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/smoothing_predictions --grid-step 250
# evaluate eval/economy-foundation/smoothing_predictions/{prior_only,sparse_noisy,dense_noisy}.jsonl
```

All eval artifacts stay under gitignored `eval/`. Remaining work / limitations:
live Windows GSI validation, calibrated future-round outcome probabilities and
forecast interval calibration for horizons > 1, smoothing over causal priors
and exact per-player caps/attribution plus saved-session replay wiring, and
more granular/online-conformal interval calibration if new evidence regimes or
local behavior shifts appear.

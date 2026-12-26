# Enemy-team economy estimation: research, methods, calibration and evaluation

> Iteration 2 note (branch `feature/economy-estimation-iteration2`): noisy
> vision observation intervals no longer collapse to zero width, particle
> team intervals apply a versioned per-regime conformal calibration fixture,
> and post-match team smoothing/horizon-2+ forecasting are documented in
> [`economy-estimation-iteration2.md`](economy-estimation-iteration2.md). The
> results below remain the slice-4 point-in-time baseline.

Status: **second-agent research/implementation slice complete on branch
`feature/enemy-economy-research`**, 2026-12-26. This document extends the
first-agent handoff [`enemy-economy-research-handoff.md`](enemy-economy-research-handoff.md)
with the estimator design, calibrated behavior model, method comparison,
held-out evaluation, ablations, live-engine integration and blockers.

Continuation note (2026-12-26): the single-purpose enemy estimator now also
backs a generic both-team foundation (`docs/economy-estimation-foundation.md`)
with pluggable strategies/forecasts, observation/vision ingestion and adaptive
bandit/online overlay; the legacy `enemyEconomy` API and this document remain
valid.

The core deliverable is a pure, deterministic, versioned Rust module
[`gegenschlag-core::enemy_economy`](../crates/gegenschlag-core/src/enemy_economy/)
with an additive live snapshot field (`enemyEconomy`) and an offline
evaluation binary (`enemy-economy-eval`). Real demo-derived ground truth,
observables, predictions and reports stay gitignored under `eval/`; only
aggregate calibration parameters (`fixtures/enemy-economy/behavior-2025.12.json`),
scripts, tests, docs and the anonymized protocol fixture are committed.

---

## 1. Problem and target definitions

For the enemy side (opposite the local POV team), predict at freeze end of
each round, causally (only evidence available before/at freeze end for the
current round; round outcome/killfeed of previous rounds is consumed only
after their freeze prediction):

- team `pre_buy_money` (cash before freeze-time purchases = players'
  balance + cash spent this round),
- team `post_buy_money` (remaining cash after freeze-time buys),
- team `spent` (freeze-time purchases),
- team `equip_value` (post-buy equipment value; naive item price sums match
  observed equip value only ~56.6%, so this is a learned/observed value, not
  a price-derived truth),
- team `next_pre_buy_money` (post-round forecast after consuming the current
  round outcome/events),
- team structural buy tag `full/half/force/eco` (ground-truth definition in
  `scripts/enemy-economy/extract_ground_truth.mjs`: full ≥4 rifles/AWP+armor;
  half ≥2 rifles or ≥3 primaries; force ≥2 primaries / 1 primary / equip
  thresholds; else eco),
- when roster identities are resolved: per-player `pre_buy_money`,
  `post_buy_money`, `spent`, `equip_value` and observed-loadout buy tag.

Every output carries point + interval + provenance (`rules`/`gsi`/`vision`/
`manual`/`inferred`/`unknown`), confidence, assumptions, explicit unknowns,
estimator/calibration/ruleset versions, method and evidence summary.

### Delivery / observability constraints (from handoff + this slice)

| Evidence | Live availability | What it yields |
| --- | --- | --- |
| GSI map/round/phase/score/loss streak | high confidence, exact | half/OT boundaries, winners, loss-bonus state (via `LossBonusTracker`), public context |
| GSI local player state | exact for local player | local side, own money/equip/loadout, local match stats deltas (own kills/deaths) as weak public constraints |
| GSI `round.bomb` | planted/defused/exploded flags in demos; real live availability still needs Windows validation | objective win vs elimination reward, T-defused +$600, planter/defuser team totals; **no planter/defuser identity** |
| GSI spectated `player` block | when local is dead/spectating; can be teammate **or enemy** | direct observation of one enemy's money/equipment/weapons/alive if spectating an enemy (assimilated as GSI, highest precedence) |
| Killfeed OCR | perfect in demo simulation; real OCR has drops/duplicates/identity/weapon errors | exact kills/awards/deaths/survival/T deaths/timeout/CT kill bonus via weapon table; weapon class also carries award info |
| Scoreboard KDA OCR | roster + cumulative K/D/A/damage before each round | roster identity, per-player deaths/kills deltas for the previous round (survival/gear loss, T deaths, CT bonus, kill counts → estimated awards) |
| Scoreboard money/equipment OCR | **unvalidated in real CS2 UI**; simulated oracle/noisy/partial/sparse/equip-only | direct post-buy cash and equip observations for enemy rows; collapses post-buy/equip error when present |
| Manual enemy overrides | user input | first-class manual values (team average money/equipment, buy tag, per-player money/equipment/tag/roster); precedence GSI > manual > vision > inferred/rules |
| Hidden quantities | never directly observed in default GSI | enemy freeze-time spend/intent, enemy cash when no scoreboard money, enemy positions, planter/defuser identity, exact kill awards without killfeed/KDA, late buys/drops, exact equipment-value semantics |

Important data-quality finding from this slice: demo ground-truth bomb events
sometimes occur **after** `endTick` (13/249 rounds: 9 bomb explosions and 4
plants after the round ended, e.g. all CT killed before detonation). Ground
truth income lines use the round `reason` (`ct_killed` → $3,250), while a raw
"exploded anywhere in the round" flag would wrongly pay $3,500. We fixed
`extract_observables.mjs` to expose objective flags only when the event
occurred at/before `endTick` (late events remain separately recorded). This
removed a ~$1,200/team systematic error in oracle-snapshot checks.

---

## 2. Runtime estimator architecture

### 2.1 Pure core module

`crates/gegenschlag-core/src/enemy_economy/`:

- `types.rs` — observation DTOs (`FreezeObservation`, `PublicRoundContext`,
  `RosterEntry`, `ScoreboardRowObservation`, `KillEventObservation`,
  `RoundOutcomeObservation`, `PlayerDirectObservation`,
  `LocalPlayerObservation`, ...), estimate DTOs (`EnemyTeamEstimate`,
  `EnemyPlayerEstimate`, `MoneyEstimate`, `TagEstimate`,
  `TagDistribution`, `EstimateUnknown`, `EvidenceUsed`,
  `EnemyNextRoundForecast`), versions.
- `behavior.rs` — serializable behavior calibration (`EnemyBehaviorCalibration`,
  `DecisionTree`, `LinearModel`, residual tables, `ElitePriorBucket`/static
  prior), deterministic SplitMix64 `Rng`, inverse-CDF sampling, embedded
  calibration fixture.
- `estimator.rs` — causal state machine `EnemyEconomyEstimator`
  (`predict_round`, `on_round_end`, `forecast_next_pre_buy`, static-prior
  baseline), rule income/commit propagation, particle/ensemble filter,
  scoreboard/direct measurement assimilation, manual override merge.
- `interval.rs` — deterministic `RuleIntervalEstimator` (rule propagation +
  calibrated min/max interval envelope, no Monte Carlo).

No IO, network, game access, model files or randomness beyond the seeded PRNG.
`EnemyEconomyEstimator::predict_round` and `on_round_end` are deterministic
for fixed inputs/seed; repeated replay yields identical DTOs (unit tested).

### 2.2 API flow (causal)

1. `predict_round(&FreezeObservation)` at freeze end:
   - resolve roster identities (roster/KDA/money/spectated/manual rows),
   - compute scoreboard KDA deltas vs the previous snapshot (previous round's
     per-player deaths/kills),
   - consume local player match-stats deltas (weak public constraint),
   - **half start**: reset particles exactly to start money (`$800` regulation,
     `$12,500` OT), zero carried gear, alive = 5;
     otherwise finalize the pending previous round using outcome + killfeed
     (if supplied) or KDA deltas (if supplied) or calibrated outcome death
     patterns (public-only), applying exact rules income, caps, late-spend
     noise, carry-over gear/survival;
   - sample freeze-time purchases for every particle:
     - sample latent team structural intent tag from the calibrated CART
       policy tree (forced `eco` at `$800` half starts where structural tag is
       deterministically eco),
     - per-player `spent` from a linear model conditioned on pre-buy cash,
       alive/dead carry state, previous equipment, side, round bucket and
       latent team tag, with hierarchical residual quantile tables,
     - `post_buy = pre_buy - spent`, `equip_value` from a linear model
       conditioned on `spent`, previous equipment, alive/dead, side, bucket,
       tag + hierarchical residual tables, per-player tag from equipment
       thresholds (`≥3500 full`, `≥2000 half`, `≥1000 force`, else `eco`;
       these thresholds reproduce ground-truth per-player actual tags on
       100% of the corpus),
   - assimilate current freeze observations:
     - scoreboard money/equipment rows: ensemble/Kalman-style square-root
       measurement update per player using prior ensemble mean/variance + a
       variance floor and OCR observation sigma scaled by row confidence,
       including gross-outlier downweighting (low confidence → larger sigma);
     - spectated enemy GSI block (when supplied): direct measurement with
       `Source::Gsi` precedence;
   - build team/player estimates (weighted posterior mean point, quantiles
     with calibrated inflation, tag distributions from calibrated CART tag
     tree/player equip posterior, evidence, assumptions, unknowns), then apply
     manual enemy overrides with precedence GSI > manual > vision > inferred.
2. `on_round_end(&RoundOutcomeObservation)`:
   - update `LossBonusTracker` with the winner (rules handle half/OT resets),
   - store outcome (winner, planted/defused/exploded, killfeed kills if
     available) and loss-bonus payments for the next commit.
3. `forecast_next_pre_buy()`:
   - deterministic clone/commit of current post-buy posterior through the
     stored outcome/killfeed (no future freeze snapshot), returning next-round
     team pre-buy point/interval; exact rules value when next round is a half
     start.

### 2.3 Exact deterministic rules applied

All income/cash updates use `docs/rules.md` / `rules.rs` (`cs2-2025.12`):

- half/OT resets at rounds 1, 13, 25, 28, 31, ... ($800 / $12,500; loadout
  and cash reset);
- loss ladder `[1400,1900,2400,2900,3400]` with first-loss-of-half/pistol
  override $1,900 and win-reduction rule (tracked by `LossBonusTracker`);
- win reward $3,500 objective (bomb exploded/defused at/before end) vs $3,250
  elimination/time; defuser +$300; planter +$300; T planted+defused +$600 per
  T; CT team +$50 per unique T death (win or loss); timeout-no-plant alive T
  $0 round-end income (dead T retain loss bonus);
- kill awards by weapon: pistols/rifles/LMG/grenades $300; MP9/MAC-10/MP7/
  MP5-SD/UMP-45/PP-Bizon $600; P90 $300; Nova/MAG-7/Sawed-Off $900; XM1014
  $300; AWP/Zeus $100; knife $1,500; teamkill -$300; world/`planted_c4` $0;
- per-player $16,000 cap (applied per particle end balance; team aggregate
  reported as sum of five players).

`RoundOutcomeObservation` can carry optional planter/defuser identity
(manual/vision/spectator); default GSI/killfeed leaves it unknown, so the
known team-level $300/$600 bonuses are allocated to a latent slot per
particle (affects per-player estimates only; team totals stay exact on
income).

### 2.4 Manual override precedence

`apply_manual_overrides` merges `EnemyTeamOverride` onto the estimate:

- manual team `averageMoney` is treated as average post-buy player cash →
  team post-buy = value × team size (manual/high), pre-buy derived with
  inferred spend; `equipmentValue` similarly average per-player equipment
  value → team equip total (manual/high); `buyTag` sets manual tag
  distribution/provenance;
- manual `players` entries match by SteamID/name key, creating entries if
  absent; manual player `money`/`equipmentValue`/`buyTag` override inferred
  fields with `Source::Manual`/`Confidence::High`; manual equipment value
  also derives a tag when no manual tag is given;
- if a direct GSI spectated value exists for the same field and differs, GSI
  wins and the conflict is recorded in assumptions (precedence
  `gsi > manual > vision > inferred`); conflicts with vision observations are
  recorded in assumptions while manual wins per protocol precedence.

### 2.5 Engine integration (additive)

- `gegenschlag-engine/src/enemy_runtime.rs`:
  - `estimate_enemy_economy(tracker, model, overrides)` replays public
    outcomes from the current half-start reset (from `recorded_rounds` /
    `map_round_wins`) with the current local/spectated GSI state and manual
    enemy overrides, using public/spectated evidence only (live engine still
    has no killfeed/scoreboard OCR ingestion in this slice);
  - deterministic fingerprint (`enemy_estimate_fingerprint`) caches the
    estimate in `SessionRuntime` per round/phase/winner/bomb/spectated/
    overrides fingerprint so payloads within a round do not re-run history;
- `snapshot.rs`: additive top-level field
  `EconomySnapshot.enemyEconomy: Option<EnemyTeamEstimate>` (omitted when
  unavailable; existing `enemyTeam`/`enemyEstimates` semantics unchanged);
- `engine.rs`: live snapshot rebuild uses cached estimate; `session.replay`
  recomputes it deterministically; `hello.features` adds `enemy-economy`;
- Protocol fixture [`fixtures/protocol/slice4.jsonl`](../fixtures/protocol/slice4.jsonl)
  documents the additive `enemyEconomy` field and manual override behavior;
  `hello`/`runtime` tests validate shapes and manual/spectated precedence;
- `<dataDir>/calibration.json` can optionally supply an `enemyBehavior`
  calibration object (validated by `EnemyBehaviorCalibration::validate`) —
  otherwise the embedded committed aggregate fixture is used.

**DemoLab follow-up needed (do not edit DemoLab here):** mirror the additive
`enemyEconomy` snapshot object and `hello.features` entry `enemy-economy` in
the DemoLab fake engine/contract tests and UI parsing when ready. No existing
protocol method/field was removed or renamed; existing fixtures/tests remain
valid.

---

## 3. Methods / hypotheses compared

We implemented and evaluated the following mathematical approaches on the
same causal corpus/harness (predictions JSONL → `evaluate.mjs`):

### M0 — Calibrated static context prior (`static_prior`)

Predicts team targets from side × round-bucket (`pistol/early/mid/late/ot`)
empirical means/p10-p90 and tag distribution only; ignores prior rounds and
observations. It is the cheap baseline showing how much context alone explains.

### M1 — Deterministic rule propagation + interval envelope (`rule_intervals`)

Team-level interval propagation without Monte Carlo:

- exact rules for half resets, loss bonus, win rewards, caps;
- per-player spend/equip point and min/max bounds evaluated from the linear
  behavior model over (alive/dead × pre-bounds × carried-equip bounds × latent
  tags) with calibrated p01..p99 residual ranges; team post-buy bounds =
  pre-bounds minus spend bounds;
- public-only round commit uses calibrated outcome-conditioned death patterns
  to bound latent kill awards (min/max local deaths × award range), CT team
  bonus (`$250 × T deaths`), timeout-zero (dead/alive T count bounds), and
  late spend;
- `advance` returns next cash/gear/alive interval state; `forecast_next_pre_buy`
  returns deterministic next-round bounds; no probability distribution.

It produces honest wide envelope intervals (100% coverage, width ~60k) and a
deterministic point estimate; it is biased/less accurate than the filter
because interval arithmetic ignores correlations and mean-reversion.

### M2 — Deterministic mean-field recurrence (particle filter with N = 1)

Same transition/observation model as M3 but one particle: deterministic
expected spend/equip/income trajectory with zero-width intervals. This is the
"deterministic expected-state filter" ablation; it isolates the value of
posterior sampling/distribution effects (and provides a cheap deterministic
point predictor).

### M3 — Ensemble/particle sequential Monte Carlo state-space filter (default)

State per particle: 5 enemy player slots `(pre_buy, post_buy, spent, equip,
prev_equip/carried, alive_prev, tag)` + sampled latent team tag. Transition:
calibrated team policy tree → latent structural intent; conditional linear
spend/equip models + hierarchical residual tables; death/survival either
observed (killfeed/KDA) or sampled from outcome-conditioned empirical death
patterns; exact rule income/cap/late-spend; gear carry for survivors. Observation
update: killfeed exact deaths/awards/timeout/T deaths; KDA count deltas;
scoreboard money/equip via deterministic ensemble square-root Kalman update
(`mean' = mean + K(y-mean)`, `x_i' = mean' + sqrt(1-K)(x_i-mean)`,
`K = var/(var+σ_obs²)`, variance floor) preserving particle diversity and
avoiding importance-weight degeneracy under high-dimensional exact snapshot
rows; direct GSI spectated row is conditioned similarly. Deterministic
SplitMix64 RNG seeded per session/round/slot; 512 particles in reported runs
(N ≥ 64 converged in ablation). Posterior mean is the point (expectation),
10th/90th weighted quantiles widened by calibrated interval inflation
(1.25 cash, 1.0 equipment by default).

Why not a discrete HMM/grid filter? A factored per-player grid over cash ×
equipment × loadout × alive with team coordination would either explode
jointly (5 players) or require mean-field approximations; the particle/ensemble
filter supports continuous cash/caps and calibrated conditional models while
remaining fast enough for cached snapshots. Exact HMM/MAP smoothing remains a
natural post-match extension (see §7).

### M4 — Scoreboard-snapshot assimilation variants

Treats scoreboard money/equipment rows as noisy observations with per-row
confidence; tested oracle exact rows, noisy rows (Gaussian + 4% gross
outliers + row/money/equip occlusion), partial snapshots (2–3 enemy rows
only), sparse snapshots (one every 3rd round), heavy-noise (2.5×), and
equipment-only rows (money hidden). Also tested with/without killfeed/KDA.

### M5 — Behavioral calibration (cross-cutting, fitted offline)

`scripts/enemy-economy/calibrate_enemy_economy.mjs` fits from demo ground
truth (never at runtime):

- **Team intent policy tree**: CART depth 4, min 10 samples, Laplace 0.3,
  features side/bucket/round, pre-sum, alive count, carried equip sum/count
  ≥3500, loss streak, score diff, round.
- **Team tag classifier tree**: CART depth 3, features side/bucket, pre/post/
  spent/equip mean-min-max, equipment count thresholds 3.5k/2.5k/2k/1.5k/1k,
  per-player tag vote counts, alive count, carried equip sum; predicts class
  probabilities (macro behavior; LODO accuracy 92.4–93.2% on oracle equip
  features, 79–81% on inferred features).
- **Per-player spend linear model** (16 features): intercept, side, alive,
  carried equip if alive, pre-buy, high-cash hinge `max(0,pre-5200)`,
  bucket dummies, latent team tag dummies × alive interactions; residuals
  stored as hierarchical empirical quantile tables keyed by
  side/alive/bucket/pre-cash-bin → side/alive/bucket → side/alive → alive → global.
- **Per-player equip linear model** (14 features): intercept, side, alive,
  carried equip, spent, bucket dummies, alive×spent, alive×carried, team tag
  dummies; hierarchical residual quantiles keyed by
  side/alive/tag/bucket → side/alive/tag → side/alive/bucket → side/alive → alive.
- **Death outcome patterns**: empirical `(enemy_deaths, local_deaths)` counts
  keyed by enemy side/won/bomb category (`exploded`/`defused`/`planted`/`none`),
  with side/outcome fallback.
- **Kill-award distribution** (from corpus weapons/teamkills), mean award for
  unknown/KDA-only kills (~$292), late-spend probability (~3.8%) and positive
  magnitude quantiles, static-prior bucket stats, player tag thresholds.

Two calibration bugs were found and fixed during evaluation: (1) residual
tables were initially stored with sign `prediction - truth` (doubling bias
when sampled); now `truth - clamped_prediction`; (2) global residuals ignored
pistol/early heteroscedasticity causing a ~$650–725/team pistol spend bias;
hierarchical residual tables by side/alive/bucket/pre-bin fix that. The
remaining residual bias is a concrete behavior-model/complexity limit.

All results below report both **full-corpus fitted** (embedded default
`behavior-2025.12.1`) and **leave-one-demo-out (LODO)** calibration (for each
held-out demo, behavior fitted only on the other 11 demos; predictions made
with that fold model). The narrow gap between in-sample and LODO shows the
calibration does not materially overfit.

---

## 4. Experimental setup and noise models

- Corpus: 12 real demos, 249 rounds, 498 team-rounds, 1,647 kills, 35
  players; two POVs per demo (one initial CT, one initial T) cover **both
  enemy sides for every round** (all 498 team-rounds); per-player outputs only
  when roster is observed.
- Causal iteration per `(demo, POV)`: freeze prediction at round r then
  outcome events consumed for the next round; `team_next_pre_buy_money` is a
  post-round forecast from that state/outcome only.
- Extra all-POV run: all 10 initial POVs per demo (2,490 records) were
  generated and deduplicated by team-round to check POV/local-stat sensitivity.
- Evidence regimes:
  - `public`: public GSI only (outcomes/bomb/score/loss streak/local player),
  - `killfeed`: public + roster identity + perfect killfeed kills (dedup safe),
  - `killfeed_noisy`: killfeed OCR noise (4% dropped kills, 2% attacker
    identity swap, 2% victim identity swap, 8% weapon corruption, 3% missing
    weapon, 3% duplicate rows, 5% headshot flip); `killfeed_heavy_noise` uses
    2.5× these probabilities,
  - `scoreboard_kda`: roster + scoreboard KDA (Deltas) no killfeed;
    `scoreboard_kda_noisy` adds 5% row drops, 4% kills ±1, 3% deaths ±1,
  - `scoreboard_money_oracle`: exact freeze-end enemy money/equip rows,
  - `scoreboard_money_noisy`: per snapshot 20% row occlusion, 20% money
    column missing, 15% equip column missing, money σ=$150 + 4% gross ±$1200
    outliers (confidence 0.3), equip σ=$200 + 4% ±$1500 outliers,
  - `scoreboard_money_heavy_noisy`: 2.5× noise probabilities,
  - `scoreboard_money_partial_noisy`: only 2–3 randomly selected enemy rows
    per snapshot plus noise/occlusion,
  - `scoreboard_money_sparse_noisy`: noisy snapshots only every 3rd round
    (other rounds propagate from state),
  - `scoreboard_equip_only_noisy`: money column always hidden, noisy equip
    rows only,
  - combinations with killfeed/killfeed-noisy/KDA.
- Metrics: MAE, RMSE, bias, median AE, within-$250/500/1000/2000, interval
  coverage/mean width; tag accuracy, per-class precision/recall/F1, macro-F1,
  Brier, log-loss; breakdowns by actual tag/bucket/side/demo/evidence;
  missing/unmatched accounted by `evaluate.mjs`.

---

## 5. Results

### 5.1 Main comparison (full calibration, 512 particles, 498 team-rounds)

`p*` columns are per-player metrics (2,490 player-rounds when roster known).
Intervals are nominal 80% (10th–90th posterior quantile × inflation 1.25
cash / 1.0 equip). Team tag metrics use the calibrated tag classifier.

| Mode | Team pre MAE / bias / cov | Post MAE | Spent MAE | Equip MAE | Next MAE | Player post MAE | Player pre MAE | Player equip MAE | Team tag acc / macroF1 / Brier | Player tag acc / macroF1 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `static_prior` | 6013 / +65 / 95.0% | 6611 | 5247 | 4513 | — | — | — | — | 0.771 / 0.501 / 0.336 | — |
| `rule_intervals` | 3647 / -1314 / 100% | 4074 | 4383 | 3490 | 3832 | — | — | — | 0.741 / 0.447 / 0.424 | — |
| `public` | 3853 / -449 / 79.9% | 4356 | 4531 | 3113 | 4051 | — | — | — | 0.791 / 0.518 / 0.274 | — |
| `killfeed` | 3039 / -78 / 81.3% | 3498 | 3648 | 2853 | 3193 | 1022 | 882 | 805 | 0.813 / 0.538 / 0.259 | 0.825 / 0.471 |
| `killfeed_noisy` | 3043 / -50 / 78.3% | 3504 | 3740 | 2934 | 3196 | 1026 | 907 | 824 | 0.801 / 0.571 / 0.270 | 0.805 / 0.459 |
| `killfeed_heavy_noise` | 3207 / +130 / 73.3% | 3681 | 3909 | 3003 | 3370 | 1069 | 962 | 844 | 0.797 / 0.568 / 0.286 | 0.796 / 0.456 |
| `scoreboard_kda` | 3069 / -175 / 83.9% | 3527 | 3685 | 2876 | 3296 | 1023 | 883 | 808 | 0.811 / 0.549 / 0.261 | 0.820 / 0.468 |
| `scoreboard_kda_noisy` | 3422 / -447 / 77.9% | 3896 | 4058 | 2982 | 3625 | 1093 | 961 | 825 | 0.795 / 0.535 / 0.269 | 0.815 / 0.463 |
| `killfeed_scoreboard_kda` | 3053 / -94 / 82.5% | 3512 | 3672 | 2874 | 3209 | 1026 | 884 | 809 | 0.807 / 0.533 / 0.262 | 0.821 / 0.462 |
| `scoreboard_money_oracle` | **434** / +45 / 87.5% | **0** | 434 | **0** | 488 | **0** | 207 | **0** | 0.938 / 0.897 / 0.097 | 1.000 / 1.000 |
| `scoreboard_money_noisy` | 1382 / +205 / 90.0% | 1554 | 2199 | 1095 | 1530 | 407 | 443 | 350 | 0.875 / 0.755 / 0.164 | 0.908 / 0.776 |
| `scoreboard_money_heavy_noisy` | 2616 / -22 / 85.9% | 3021 | 3706 | 2128 | 2827 | 823 | 752 | 610 | 0.817 / 0.619 / 0.227 | 0.855 / 0.611 |
| `scoreboard_money_partial_noisy` | 2219 / -80 / 87.5% | 2593 | 3209 | 1767 | 2423 | 688 | 650 | 520 | 0.843 / 0.669 / 0.206 | 0.873 / 0.667 |
| `scoreboard_money_sparse_noisy` | 2780 / -121 / 83.9% | 3064 | 3841 | 2064 | 3013 | 808 | 771 | 610 | 0.815 / 0.586 / 0.228 | 0.844 / 0.556 |
| `scoreboard_equip_only_noisy` | 3772 / -362 / 80.5% | 4259 | 4442 | 1316 | 3967 | 1080 | 972 | 385 | 0.843 / 0.689 / 0.183 | 0.900 / 0.759 |
| `killfeed_scoreboard_money_oracle` | **135** / -16 / 93.0% | **0** | 135 | **0** | 147 | **0** | 49 | **0** | 0.938 / 0.897 / 0.097 | 1.000 / 1.000 |
| `killfeed_scoreboard_money_noisy` | 1142 / +143 / 87.9% | 1356 | 1854 | 1069 | 1236 | 382 | 332 | 344 | 0.872 / 0.738 / 0.162 | 0.909 / 0.771 |
| `killfeed_noisy_scoreboard_money_noisy` | 1311 / +12 / 83.1% | 1446 | 2005 | 1155 | 1423 | 398 | 386 | 360 | 0.859 / 0.720 / 0.175 | 0.904 / 0.760 |
| `scoreboard_kda_money_noisy` | 1138 / +154 / 87.4% | 1360 | 1866 | 1072 | 1352 | 382 | 343 | 345 | 0.874 / 0.741 / 0.162 | 0.908 / 0.771 |
| `killfeed_scoreboard_kda_money_noisy` | 1142 / +145 / 87.0% | 1355 | 1854 | 1073 | 1234 | 380 | 331 | 345 | 0.875 / 0.753 / 0.163 | 0.910 / 0.773 |

Additional per-player/team details for key modes:

- `killfeed`: player spent MAE 1089; per-player equip ~$805; player pre
  MAE 882; player post 1022 (bias around −50 to −100).
- `public` has no roster identities unless observed; per-player metrics absent.
- `rule_intervals` intervals cover 100% with huge widths (pre ~$60k, post
  ~$63k, equip ~$38k); `static_prior` pre intervals ~$27.6k wide / 95% cover.
- `scoreboard_money_oracle` without killfeed still gives team pre MAE $434
  because income/deaths are latent; adding killfeed collapses pre to $135 and
  player pre/spent to $49 (residual from hidden late purchases and
  planter/defuser individual attribution, roughly ±$50–$150/team).
- `scoreboard_money_noisy` is the most realistic positive vision scenario:
  pre MAE ~$1.4k, post ~$1.55k, equip ~$1.1k, player post ~$407; heavy noise
  degrades gracefully to ~$2.6k pre; partial 2–3 rows ~$2.2k; equip-only helps
  equip/tag but not cash (pre ~$3.8k, same as public).

### 5.2 Held-out (leave-one-demo-out) calibration generalization

Each demo evaluated with a behavior model fitted on the other 11 demos (512
particles, final interval inflation):

| Mode | Pre MAE / bias / cov | Post MAE | Equip MAE | Next MAE | Player post | Player pre | Player equip | Team tag acc / macroF1 / Brier |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `static_prior` | 6312 / -214 / 93.4% | 7010 | 4759 | — | — | — | — | 0.755 / 0.455 / 0.349 |
| `rule_intervals` | 3756 / -1299 / 100% | 4213 | 3653 | 3947 | — | — | — | 0.741 / 0.506 / 0.422 |
| `public` | 3950 / -447 / 77.7% | 4487 | 3236 | 4154 | — | — | — | 0.787 / 0.501 / 0.285 |
| `killfeed` | 3128 / -81 / 81.3% | 3616 | 2983 | 3286 | 1042 | 898 | 819 | 0.805 / 0.522 / 0.273 |
| `killfeed_noisy` | 3133 / -56 / 76.7% | 3630 | 3069 | 3290 | 1044 | 922 | 839 | 0.793 / 0.541 / 0.285 |
| `scoreboard_kda` | 3166 / -186 / 82.3% | 3655 | 3010 | 3402 | 1044 | 900 | 821 | 0.791 / 0.506 / 0.276 |
| `scoreboard_kda_noisy` | 3509 / -443 / 77.3% | 4019 | 3094 | 3716 | 1114 | 978 | 838 | 0.781 / 0.494 / 0.284 |
| `scoreboard_money_oracle` | 439 / +47 / 87.4% | 0 | 0 | 492 | 0 | 207 | 0 | 0.924 / 0.875 / 0.119 |
| `scoreboard_money_noisy` | 1419 / +202 / 89.0% | 1602 | 1146 | 1570 | 414 | 447 | 357 | 0.861 / 0.727 / 0.179 |
| `scoreboard_money_partial_noisy` | 2274 / -74 / 85.9% | 2667 | 1866 | 2483 | 701 | 660 | 530 | 0.829 / 0.637 / 0.220 |
| `scoreboard_money_sparse_noisy` | 2845 / -110 / 82.5% | 3147 | 2179 | 3081 | 818 | 779 | 623 | 0.799 / 0.550 / 0.241 |
| `killfeed_scoreboard_money_noisy` | 1178 / +142 / 87.2% | 1408 | 1125 | 1275 | 390 | 338 | 352 | 0.861 / 0.724 / 0.178 |

LODO degradation is modest (e.g. killfeed pre MAE +2.9%, noisy money pre
+2.7%, team tag accuracy −0.5 to −1.6 points) — the calibration generalizes
across held-out demos, though all demos are pro matches (domain shift risk to
friend-stack matches remains).

### 5.3 Interval calibration (coverage vs width)

Nominal coverage is 80% (10th–90th percentile). With default inflation 1.25
cash / 1.0 equip:

| Mode | pre cov / width | post cov / width | equip cov / width | next cov / width |
| --- | --- | --- | --- | --- |
| `public` | 79.9% / $10,285 | 75.3% / $11,423 | 81.7% / $9,243 | 78.3% / $10,826 |
| `killfeed` | 81.3% / $8,695 | 78.5% / $9,844 | 83.3% / $8,875 | 81.0% / $9,133 |
| `killfeed_noisy` | 78.3% / $8,642 | 76.1% / $9,793 | 79.7% / $8,461 | 77.6% / $9,078 |
| `scoreboard_money_oracle` | 87.5% / $1,584 | 100% / $0 | 100% / $0 | 88.8% / $1,864 |
| `scoreboard_money_noisy` | 90.0% / $5,045 | 78.5% / $5,285 | 74.3% / $3,889 | 89.0% / $5,597 |
| `scoreboard_money_heavy_noisy` | 85.9% / $8,221 | 82.1% / $9,191 | 85.9% / $6,949 | 85.9% / $8,832 |
| `scoreboard_money_partial_noisy` | 87.5% / $7,250 | 83.9% / $8,042 | 86.1% / $6,359 | 86.1% / $7,805 |
| `scoreboard_money_sparse_noisy` | 83.9% / $8,281 | 78.9% / $8,925 | 82.7% / $7,169 | 83.8% / $8,871 |
| `killfeed_scoreboard_money_oracle` | 93.0% / $307 | 100% / $0 | 100% / $0 | 92.8% / $334 |
| `killfeed_scoreboard_money_noisy` | 88.0% / $3,936 | 75.7% / $4,412 | 73.5% / $3,748 | 88.2% / $4,285 |

Observations: public/killfeed cash intervals are near nominal 80%; equip
intervals are slightly over-covered (~81–84%); snapshot regimes over-cover
pre/next (~88–93%) and some equip/post intervals (75–79%) because one shared
inflation factor cannot match regime-specific posterior misspecification.
Widening cash intervals at base inflation 1.0 → 1.25 was calibrated on
coverage; oracle exact snapshots have zero-width post/equip intervals by
construction (only intervals for inferred fields remain nonzero). For
production we recommend regime-specific conformal/calibration or reporting
coverage alongside intervals.

### 5.4 Particle count / deterministic mean-field convergence

`public` and `killfeed` at N=1, 16, 64, 256, 1024 particles (256/1024 nearly
identical; 512 used for final results):

| N | public pre MAE / cov / width | public post MAE | public equip MAE | killfeed pre MAE / cov / width | killfeed post MAE | killfeed equip MAE | player post MAE | player equip MAE |
| ---: | --- | ---: | ---: | --- | ---: | ---: | ---: | ---: |
| 1 (deterministic mean) | 4461 / 10.8% / $0 | 4906 | 3426 | 3856 / 11.0% / $0 | 4548 | 4024 | 1411 | 1171 |
| 16 | 3808 / 76.9% / $10,373 | 4290 | 3174 | 3086 / 78.5% / $8,530 | 3553 | 2944 | 1061 | 843 |
| 64 | 3863 / 76.7% / $10,076 | 4375 | 3136 | 3031 / 81.9% / $8,625 | 3482 | 2875 | 1031 | 812 |
| 256 | 3834 / 78.7% / $10,248 | 4332 | 3107 | 3043 / 81.7% / $8,731 | 3499 | 2858 | 1024 | 805 |
| 1024 | 3847 / 79.5% / $10,294 | 4352 | 3103 | 3045 / 82.3% / $8,715 | 3505 | 2859 | 1023 | 806 |

The deterministic mean field is 16–27% worse and cannot express uncertainty;
SMC variance is negligible by ~64–256 particles. (N=1 coverage 10.8% is the
artifact of zero-width intervals containing the truth only on exact
pistol/near-equal rounds.)

### 5.5 Noise robustness, OCR severity, and extra runs

- **Noise-seed stability** (3 seeds, 256 particles, base noise model):
  `scoreboard_money_noisy` pre MAE mean 1408 (range 1393–1428), post 1571
  (1522–1596), equip 1057 (1003–1141), player post 434 (431–436), tag 0.883;
  `killfeed_scoreboard_money_noisy` pre 1165 (1148–1173), post 1378
  (1338–1407), equip 1026 (984–1090), player post 401 (392–412), tag 0.888;
  `killfeed_noisy` pre 3174 (3127–3252), post 3628 (3575–3701), equip 2933
  (2892–2976), player post 1059 (1044–1082), tag 0.803;
  `scoreboard_money_partial_noisy` pre 2269 (2256–2292), equip 1795
  (1771–1832), tag 0.844. Variance across noise realizations is small
  relative to evidence-regime gaps.
- **All-POV run** (`observables` generated with `--povs all`, 2,490 records,
  128 particles, deduplicated by team-round for evaluation): `public` pre MAE
  3823, post 4332, equip 3097, tag 0.795; `killfeed` pre 3037, post 3494,
  equip 2857, player post 1028, tag 0.819 — consistent with the 2-POV results.
  The spread across POVs for the same team-round pre-buy point was mean
  $744 / max $3,866 (public) and $561 / max $1,726 (killfeed), driven by
  each local player's own match-stat deltas acting as weak constraints; team
  enemy estimates remain stable.
- **Killfeed weapon-class survivor gear-floor constraint**: using primary
  weapon classes observed in killfeed (AK/AWP/SMG/etc.) as a conservative
  lower bound on surviving killers' carried gear for the next round gave a
  small but consistent improvement in killfeed modes: team pre-buy MAE
  $3057→$3039, post $3514→$3498, spent $3702→$3648, equip $2881→$2853
  (latter pre-floor values from the initial full run; -$54 spent, -$28 equip),
  with no change in oracle-snapshot modes (where
  observed equipment already pins carry). Killfeed weapons still matter most
  for exact $100/$300/$600/$900/$1500 kill awards, deaths, timeout-zero/CT
  bonus and elimination reasoning; weapon-class constraints only act through
  survivor carry-over because kills occur after freeze.
- **Scoreboard money visibility ablation** (`scoreboard_equip_only_noisy`):
  hiding money while exposing noisy equipment helps equip (MAE $1,316 vs
  $4,283 public/equip $3,113 killfeed) and tag accuracy (0.843), but team cash
  (pre $3,772, post $4,259) remains at public-only levels — confirm that
  money visibility is the dominant value, and equip-only is a useful but
  insufficient fallback.

### 5.6 Breakdowns (pre-buy team MAE, 512 particles)

By actual structural tag (`public` / `killfeed` / `money_noisy`):

| Actual tag | n | public pre MAE / tag acc | killfeed pre MAE / tag acc | money_noisy pre MAE / tag acc |
| --- | ---: | --- | --- | --- |
| full | 335 | 4780 / 0.964 | 3736 / 0.985 | 1620 / 0.958 |
| half | 53 | 2084 / 0.226 | 1580 / 0.208 | 986 / 0.528 |
| force | 38 | 3480 / 0.053 | 3010 / 0.079 | 1527 / 0.605 |
| eco | 72 | 1038 / 0.792 | 1010 / 0.833 | 488 / 0.889 |

- Full/eco are mostly separated; rare half/force are often misclassified as
  full (especially without money/equip observations), pulling macro-F1 down
  (killfeed macro-F1 0.536; money-noisy 0.755; oracle 0.897). Team accuracy is
  dominated by the majority full class; per-class recall is the honest read.
- By side/bucket (`public` / `killfeed` / `money_noisy` pre MAE):
  - side T: 3284 / 2661 / 1329; side CT: 4422 / 3454 / 1435 (CT cash drift
    harder under hidden savings; calibrated residual tables reduced CT bias
    from ~−1.2k to ~−0.27k in killfeed).
  - pistol rounds ($800 half starts): exact pre-buy (rules) and all-eco
    structural tag; early rounds: 1664 / 1543 / 919; mid: 4882 / 3704 / 1922;
    late: 7171 / 5497 / 1627; OT rounds: 1050 / 846 / 753. Late-half hidden
    savings dominate public/killfeed error; a money snapshot narrows this
    substantially.
- By demo (pre MAE ranges): public 2688–4659; killfeed 2318–3663;
  money_noisy 975–1653 — all 12 demos behave consistently (no single-demo
  outlier).
- Per-player metrics (`killfeed`): post MAE 1021 / RMSE ~1440 / bias −57;
  pre MAE 882; equip MAE 809; spent MAE 1092; player tag 0.822. With noisy
  money snapshot: post 407 / pre 443 / equip 350 / tag 0.908. With oracle
  money snapshot: post/equip 0, pre/spent 207, tag 1.000 (equip-threshold
  definition aligns exactly on this corpus).

---

## 6. What works, what fails / realistic expectations

**Works / high confidence:**
1. Public rules mechanics are exact: half resets, loss ladder, objective vs
   elimination rewards, cap, timeout/T-defused/CT-bonus rules; income
   transitions reproduce ground truth at 99.78% (the 5 known edge mismatches
   remain a demo timing quirk) and oracle-snapshot pre-buy residual is ~$135
   (killfeed) / ~$49 per player (late-spend/individual bonuses).
2. Calibrated behavior + gear-carry state dramatically beats the pilot
   (killfeed team post MAE ~$3.5k vs pilot ~$8k; player post ~$1.0k vs ~$1.8k)
   and generalizes in LODO.
3. Team tag classification from game state + equip posterior reaches 79–81%
   (inferred) / 87–88% (noisy money) / 93.8% (oracle snapshot) accuracy;
   per-player tag follows equip thresholds (82% inferred / 91% noisy / 100%
   oracle).
4. Scoreboard money/equip is the highest-value evidence by a wide margin:
   noisy full rows reduce team pre/post/equip MAE from ~$3.1–3.5k to
   ~$1.1–1.6k; partial 2–3 rows to ~$2.2–2.6k; even sparse every-3rd-round
   snapshots to ~$2.8–3.1k. Killfeed/KDA add their largest value when money
   snapshots are present (pre $434→$135 oracle; noisy $1382→$1142).
5. Killfeed vs scoreboard KDA are nearly equivalent for team/player accuracy
   on this corpus (KDA-only 3069 vs killfeed 3039 pre MAE; KDA held-out 3166 vs
   killfeed 3128); KDA is more robust
   to simple noise in some dimensions, while killfeed provides exact weapon
   awards/teamkills/survival at event time.

**Fails / limitations:**
1. **Hidden freeze spend/cash is the fundamental public-only bottleneck.**
   Without cash observations, even a calibrated filter has ~$3k team pre/post
   MAE, ~$0.8–1.0k player post/equip MAE, ~$9–10k 80% interval widths, and
   negative bias ~$200–450 (model expectation under-saves vs actual). Late-half
   rounds are hardest (~$5.5–7k pre MAE). No amount of rule bookkeeping can
   recover unobserved purchases; only behavioral priors/observations narrow it.
2. **Rare buy tags (half/force) are poorly classified** without money/equip
   observations; team tag is majority-full biased. Report macro-F1/per-class
   recall, not just accuracy.
3. **Behavior domain shift**: calibration is pro-team matches; friend-stack
   matches may have different save/force/drop behavior. Manual overrides and
   local calibration overlays are first-class; do not present pro-fit priors as
   ground truth.
4. **Equip-value semantics** remain a learned model; naive item-price sums
   only match ~56.6%; without scoreboard equip observations equip error is
   ~$2.9–3.1k/team (~$0.8k/player). Weapon-class constraints from killfeed are
   non-binding for causal freeze-end prediction.
5. **Deterministic interval envelope** is honest but extremely wide (~$60k for
   cash) and its point estimate is biased (derives from deterministic
   propagation without mean reversion). It is useful as a transparency/upper
   bound illustration, not a live predictor.
6. **Single interval inflation compromise**: public/killfeed near 80% coverage,
   snapshot regimes over-cover (87–93%) and some equipment intervals
   under-cover (74–76% in noisy snapshot modes). Per-regime calibration or
   conformal quantiles are recommended.
7. **Real CS2 scoreboard money visibility/OCR remains unvalidated**; if the
   live UI never exposes enemy money, realistic expected performance is the
   public/killfeed/KDA range (team pre MAE ~$3.1–3.9k, intervals ~$8–10k; buy
   tag ~79–81%). If money is visible even with OCR noise/partial rows, expected
   error drops to ~$1.2–2.2k pre and player post ~$400–700.
8. **Live engine still ingests no vision/killfeed/KDA observations**; its
   snapshot estimate uses public GSI + optional spectated-enemy block + manual
   overrides, replaying from the current half reset. Engine sessions joining
   mid-half before the half start may miss early outcomes (loss-bonus state
   incomplete) — assumptions are appended; real over-payload money timing and
   Windows GSI fields remain unvalidated.

---

## 7. Alternatives / next hypotheses and recommendations

- **Post-match MAP/L1 smoothing** (planned, not evaluated causally here):
  over a saved session with known winners/income and sparse noisy snapshots,
  minimize `Σ_r λ_r |spend_r - prior_spend(context_r)| + Σ_obs |post_r - y_r|`
  subject to exact cash recurrence/caps/half resets using dynamic programming
  over discretized spend/cash (or MILP). It would refine historical rounds
  between snapshots and calibrate priors from local friend-stack sessions; it
  is non-causal and belongs in the post-match/replay path.
- **Discrete HMM/grid filter** with factored per-player cash/equipment tiers:
  feasible for exact Bayesian posteriors on small grids, but joint team
  coordination/continuous caps favor the ensemble filter; worth trying for
  per-player buy-tag posteriors if scoreboard money/equip is observed.
- **Per-regime interval calibration / conformal prediction** (split by
  evidence regime/target) to restore nominal 80% coverage and reduce widths.
- **Vision ingestion wiring**: feed `vision::VisionObservation` batches
  (killfeed/scoreboard rows after identity resolution) into the estimator's
  observation structs and persist per-session; add protocol methods/events for
  observation ingestion when OCR runtime lands. Validate real CS2 scoreboard
  money visibility/OCR timing first — it determines which row of the results
  table is realistic.
- **Validate on Windows CS2**: over-payload money timing (known ledger
  reconciliation residual), `round.win_condition`/bomb timing, spectating/
  scoreboard fields, GSI section reload/coexistence.
- **Local behavior calibration protocol**: feed local recorded sessions
  (post-match ledger + sparse snapshots) into the same fitting script; keep
  `behavior-2025.12.x` versioned and overlayable via `enemyBehavior` in
  `calibration.json`.
- **Manual override UX/schema**: document/surface averageMoney vs team-total
  semantics in DemoLab; manual enemy overrides already apply through engine
  snapshot and estimate provenance/conflict fields.

---

## 8. Reproducible commands

Run from `/home/k0valik/projects/Gegenschlag` (demos read-only from
`/home/k0valik/projects/demo_lab/demos`; eval artifacts gitignored):

```sh
# build core + engine/eval binary
cargo build --locked -p gegenschlag-engine --bin enemy-economy-eval

# ground truth -> observables (adds local match stats; end-of-round bomb flags)
node scripts/enemy-economy/extract_ground_truth.mjs \
  --demos-dir /home/k0valik/projects/demo_lab/demos \
  --out-dir eval/enemy-economy/ground-truth
node scripts/enemy-economy/extract_observables.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/enemy-economy/observables.jsonl

# fit full calibration fixture (aggregate params only; replace committed file)
node scripts/enemy-economy/calibrate_enemy_economy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out fixtures/enemy-economy/behavior-2025.12.json \
  --version behavior-2025.12.1

# leave-one-demo-out fold calibrations
node scripts/enemy-economy/calibrate_enemy_economy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --lodo-dir eval/enemy-economy/calibration/lodo

# full evaluation matrix (20 modes, 512 particles)
./target/debug/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/enemy-economy/predictions_rust_final \
  --modes all --particles 512

# evaluate each prediction file with the existing metrics harness
node scripts/enemy-economy/evaluate.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions eval/enemy-economy/predictions_rust_final/killfeed.jsonl \
  --out eval/enemy-economy/reports_rust_final/killfeed.report.json

# held-out LODO evaluation (e.g. scoreboard_money_noisy)
./target/debug/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/enemy-economy/predictions_rust_lodo_final \
  --lodo-calibration-dir eval/enemy-economy/calibration/lodo \
  --modes scoreboard_money_noisy --particles 512

# particle-count ablation / noise-seed robustness / all-POV extra run
./target/debug/enemy-economy-eval --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/enemy-economy/particle_ablation/p1 --modes public,killfeed --particles 1
node scripts/enemy-economy/extract_observables.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/enemy-economy/observables_all_povs.jsonl --povs all
```

`enemy-economy-eval --list-modes` lists all evidence/noise modes. The existing
Node pilot scripts (`pilot_estimators.mjs`, etc.) remain available as the
first-agent pilot baseline; the Rust binary is the evaluated implementation.

---

## 9. Changed/added files (this slice)

- `crates/gegenschlag-core/src/enemy_economy/{mod,types,behavior,estimator,interval}.rs`
  — pure estimator library, calibration schema, deterministic RNG, interval
  method, manual merge, unit tests.
- `crates/gegenschlag-core/src/{lib.rs,calibration.rs}` — module export;
  optional `enemyBehavior` calibration overlay field on `CalibrationProfile`/
  `EconomyModel`.
- `fixtures/enemy-economy/behavior-2025.12.json` — aggregate fitted behavior
  calibration (no identifiers/raw rows) + `fixtures/enemy-economy/README.md`.
- `crates/gegenschlag-engine/src/enemy_runtime.rs` — tracker/manual/spectated
  adapter + cache fingerprint + tests.
- `crates/gegenschlag-engine/src/snapshot.rs`, `engine.rs`, `main.rs` —
  additive `EconomySnapshot.enemyEconomy`, cached live recompute, replay
  recompute, hello feature.
- `crates/gegenschlag-engine/src/bin/enemy_economy_eval.rs` +
  `crates/gegenschlag-engine/Cargo.toml` — offline evaluation binary with
  deterministic evidence/noise modes.
- `scripts/enemy-economy/calibrate_enemy_economy.mjs`,
  `extract_observables.mjs` (end-of-round bomb flags + local match stats),
  `scripts/enemy-economy/README.md`.
- `fixtures/protocol/slice4.jsonl`, `fixtures/protocol/README.md`,
  `protocol.rs`/`main.rs` fixture validation/tests, `docs/protocol.md`.
- `docs/enemy-economy-estimation.md` (this file),
  `docs/enemy-economy-research-handoff.md` continuation pointer, root
  `README.md` map.
- Real-demo-derived eval artifacts (`eval/enemy-economy/*`, `eval/demo-gsi/*`)
  remain gitignored; no real player names/SteamIDs/raw demo data are committed.

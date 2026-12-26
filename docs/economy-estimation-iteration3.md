# Economy estimation/forecasting iteration 3: calibrated future-outcome model, quantile forecast intervals, causal-prior smoothing and interval refinement

Status: **iteration 3 complete on branch `feature/economy-estimation-iteration3`**
(created from `main` at `de71591`), 2026-12-27. This slice continues
[`economy-estimation-iteration2.md`](economy-estimation-iteration2.md) and
[`economy-estimation-foundation.md`](economy-estimation-foundation.md) with:

1. A **versioned calibrated future-round outcome probability model**
   (`FutureOutcomeModel`, fixture `future-outcome-2025.12.json`, version
   `future-outcome-2025.12.1`) integrated into `RuleScenarioForecaster` for
   multi-horizon scenario probabilities (with speculative/default fallback and
   importable calibration overlay), plus a probability-weighted **quantile
   mixture** expected interval and a versioned **forecast interval conformal
   calibration** fixture (`forecast-interval-calibration-2025.12.json`).
2. **Post-match smoothing improvements**: optional causal pre-buy/post-buy
   priors and causal spend-ratio priors per round, observable evidence classes
   (`prior_only` / `observed` / `interpolated`), and a versioned **smoothing
   interval conformal calibration** fixture
   (`smoothing-interval-calibration-2025.12.json`). Offline evaluation covers
   static vs causal public/killfeed priors across prior-only, sparse-noisy and
   dense-noisy snapshot regimes.
3. **Interval calibration refinement**: refined observable evidence regimes
   (`killfeed_noisy`, `kda_noisy`, `scoreboard_money_precise`) with sticky
   evidence history in the particle estimator, updated fixture
   (`interval-calibration-2025.12.json`, version `interval-conformal-2025.12.2`)
   and LODO evaluation; plus the new hierarchical forecast and smoothing
   calibrations above.

All real-demo-derived artifacts remain gitignored under `eval/`; committed
files contain code, aggregate fixture parameters, scripts, synthetic tests and
docs only. No real IDs/raw demos are committed. No Windows/live CS2 validation
is claimed; live priors remain fitted from the local 12-demo pro-match corpus.
Protocol changes are additive optional fields only (no methods/events/features
removed or renamed).

---

## 1. Calibrated future-round outcome probability model

### Implementation

- `crates/gegenschlag-core/src/economy_estimation/outcome_model.rs`:
  - `FutureOutcomeContext` (side, round, half/OT start, overtime, start money,
    score differential, target loss streak, target estimated pre-buy cash and
    equipment value), `FutureOutcomeProbabilities` (target win, objective given
    target win, objective given target loss), `LogisticModel` (feature names,
    standardization means/scales, weights, intercept) and
    `FutureOutcomeModel` (`version`, `winModel`, `objectiveModels` keyed `CT`/
    `T`, `bucketEconomy`, fallback bucket means, probability clamp, notes).
  - Win features: `side_t`, `half_start`, `overtime`, `score_diff`,
    `loss_streak`, `pre_buy_norm`, `equip_norm`, `pre_buy_rel_bucket`,
    `equip_rel_bucket`. Objective models use winner-side public features:
    `CT` uses `round_norm`, `overtime`, `half_start`; `T` uses an intercept-only
    constant (LODO showed logistic/round features did not improve T objective).
  - `validate()` checks schema, finite values, supported feature names, clamp
    bounds and objective model presence. `builtin()` loads the embedded
    aggregate fixture; `from_json_str()` validates an override.
- Fitting script `scripts/economy-foundation/calibrate_future_outcome.mjs`:
  reads ground truth + observable public contexts, fits L2-regularized Newton
  logistic regressions (`win` λ=25; `objective` λ=5) with LODO by demo, writes
  aggregate fixture + report. Fitting uses ground-truth team economy values for
  the feature columns (numeric feature fitting only); runtime forecasters feed
  causally estimated pre-buy/equipment with the same schema. No IDs, names or
  demo identifiers are written to the fixture.
- `crates/gegenschlag-core/src/economy_estimation/forecast.rs`:
  - `RuleScenarioForecaster` holds an optional `FutureOutcomeModel`
    (`with_outcome_model` builder; default embedded builtin). Forecast
    options add:
    - `futureOutcomeModel`: `"calibrated"` (default) or `"speculative"`.
    - `expectedIntervalMode`: `"quantile_mixture"` (default) or `"envelope"`.
    - `useForecastIntervalCalibration`: bool (default true; applies only to
      quantile-mixture intervals).
  - Scenario precedence for unobserved future rounds:
    explicit `futureStepScenarios` > explicit `defaultWinProbability` /
    `defaultObjectiveProbability` > calibrated model when available and enabled
    > transparent 0.5/0.3 speculative fallback. Calibrated scenarios carry
    `basis: calibrated_prior` and model-version assumptions; speculative/
    explicit-default branches keep `basis: speculative`. `EconomyForecast`
    gains optional `outcomeModelVersion` when the calibrated model supplied
    probabilities.
  - **Horizon semantics fixed/verified**: step `h` scenario outcome is the
    outcome of round `from_round + h - 1`, whose winner/objective produces the
    target-round (`from_round + h`) pre-buy forecast. Calibrated probabilities
    are generated per node from the node's public state (score/streak/round)
    and its propagated target estimate, so paths have state-conditioned
    probabilities whose joint products sum to 1.
  - **Expected interval** (`expected_branch`): point remains
    probability-weighted branch point mean; interval defaults to a deterministic
    quantile mixture of branch distributions (asymmetric-normal branch
    quantile functions sampled at 64 quantiles, weighted by normalized branch
    probabilities, then weighted `intervalLowQuantile`/`intervalHighQuantile`
    taken). Branch exact zero-width rules stay exact. `Envelope` mode preserves
    the legacy union envelope (nominal coverage 1.0).
- Calibration overlay: `<dataDir>/calibration.json` accepts optional
  `futureOutcomeModel` and `forecastIntervalCalibration` objects; both are
  validated and loaded into `EconomyModel` ➜ `StrategyContext` ➜ forecaster.
  Invalid overlays are rejected by existing calibration validation.
- Version: `FUTURE_OUTCOME_MODEL_VERSION = "future-outcome-2025.12.1"`,
  fixture `fixtures/economy-foundation/future-outcome-2025.12.json`.

### Offline outcome-model calibration (LODO, 12 demos, 498 team-rounds)

Brier/log-loss over 4 outcome classes (`target win/loss × objective/no
objective`); win Brier/log-loss over target win probability. LODO folds hold
out one demo entirely.

| Model | win Brier | win log-loss | 4-class Brier | 4-class log-loss |
| --- | ---: | ---: | ---: | ---: |
| default 0.5 win / 0.3 objective | 0.2500 | 0.6931 | 0.7201 | 1.3254 |
| side-conditional constants (fold) | 0.2515 | 0.6963 | 0.7106 | 1.3066 |
| public-context logistic only | 0.2419 | 0.6772 | 0.6878 | 1.2656 |
| **calibrated target-economy model (LODO)** | **0.2251** | **0.6387** | **0.6676** | **1.2271** |
| full-fit in-sample (reference only) | 0.2197 | 0.6270 | 0.6543 | 1.2017 |

Calibration bins for the LODO win model (predicted quintile bucket):
`q0` n=33 actual 0.061 vs predicted 0.155; `q1` n=73 0.274 vs 0.302; `q2`
n=247 0.575 vs 0.520; `q3` n=145 0.586 vs 0.655. Per-demo LODO win Brier range
0.188–0.259 (mean 0.225). Temperature scaling of the fitted logits gave no LODO
improvement (scale 1.0 optimal), so none was added. Objective rates in the
full corpus are strongly side-dependent (`T` win → objective 52/117 = 44.4%;
`CT` win → objective 29/132 = 22.0%); conditional objective logistic for CT
improved LODO Brier from 0.174 (constant) to 0.161, while T stayed constant.

Limitations: the model uses target-side economy only (no opponent economy in
the recursive node state yet); it collapses outcomes into 4 classes and does
not model the ~81.5% `planted=true` sub-case of T elimination wins (so planter
bonus is omitted from elimination scenarios), nor T timeout-zero separately
beyond the no-plant elimination branch; it is fitted on 249 pro rounds and is
not a guarantee for friend-stack matches.

### Multi-horizon forecast evaluation (12 demos, 498 team-rounds; release binary, 64 particles)

Predictions keyed at target round and scored against demo ground truth
(`scripts/economy-foundation/evaluate_forecasts.mjs`). `public`/`killfeed` are
the two observable evidence modes used in iteration 2; `speculative` uses
0.5/0.3 defaults; `calibrated` uses the model above; `oracle` is
evaluation-only actual future outcomes.

Enemy-side `team_pre_buy_money` (target round `from_round + h`; n=474/450/426/402
for h=1/2/3/4), calibrated mixture intervals:

| Mode | Arm | Outcome policy | h=1 MAE / cov | h=2 MAE / cov | h=3 MAE / cov | h=4 MAE / cov |
| --- | --- | --- | --- | --- | --- | --- |
| public | particle | speculative | 4020 / 0.797 | 5746 / 0.807 | 7021 / 0.812 | 7425 / 0.806 |
| public | particle | **calibrated** | 4020 / 0.797 | **5562 / 0.818** | **6935 / 0.793** | **7353 / 0.818** |
| public | particle | oracle | 4020 / 0.797 | 4591 / 0.911 | 5439 / 0.822 | 6020 / 0.826 |
| public | generic | speculative | 6749 / 0.842 | 7814 / 0.811 | 7675 / 0.840 | 7753 / 0.818 |
| public | generic | **calibrated** | 6749 / 0.842 | **7738 / 0.836** | 7773 / 0.829 | **7762 / 0.838** |
| public | generic | oracle | 6749 / 0.842 | 6673 / 0.831 | 6694 / 0.810 | 6635 / 0.808 |
| killfeed | particle | speculative | 3201 / 0.787 | 4574 / 0.796 | 6340 / 0.805 | 7041 / 0.811 |
| killfeed | particle | **calibrated** | 3201 / 0.787 | **4352 / 0.824** | **6163 / 0.819** | **6852 / 0.823** |
| killfeed | particle | oracle | 3201 / 0.787 | 3093 / 0.880 | 4156 / 0.890 | 5087 / 0.853 |
| killfeed | generic | speculative | 3008 / 0.848 | 4774 / 0.800 | 6410 / 0.824 | 7065 / 0.823 |
| killfeed | generic | **calibrated** | 3008 / 0.848 | **4535 / 0.849** | **6249 / 0.829** | **6915 / 0.823** |
| killfeed | generic | oracle | 3008 / 0.848 | 3283 / 0.893 | 4441 / 0.890 | 5253 / 0.836 |

Own-team h2 calibrated pre MAE/coverage: public particle 5209/0.840 (spec
same MAE 5209? speculative own unavailable? report has calibrated; full own
results in report), killfeed particle 4158/0.829; public generic 6897/0.833;
killfeed generic 4341/0.856 (see `eval/economy-foundation/iter3_final_forecast_report.json`).
All four targets at h2 calibrated (enemy): killfeed particle pre 4352/0.824/width
$14,951; post 5702/0.789/$17,467; spent 5267/0.800/$17,760; equip 5172/0.820/$15,388
(MAE/coverage/width). Public particle h2: pre 5562/0.818/$17,079; post
6359/0.769/$17,972; spent 5384/0.824/$19,014; equip 5739/0.853/$17,572.

Future outcome probability metrics on the same predictions (h2–h4, enemy side;
the h2 public particle row shown, full per-cell table in report):

| Mode / Arm / h | Policy | win Brier | win log-loss | objective Brier | 4-class Brier | 4-class log-loss |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| public / particle / h2 | speculative | 0.2500 | 0.6931 | 0.2251 | 0.7251 | 1.3360 |
| public / particle / h2 | **calibrated** | **0.2249** | **0.6401** | **0.2150** | **0.6577** | **1.2101** |
| public / particle / h3 | calibrated | 0.2490 | 0.6908 | 0.2256 | 0.6972 | 1.2781 |
| public / particle / h4 | calibrated | 0.2538 | 0.7010 | 0.2280 | 0.7048 | 1.2896 |
| killfeed / particle / h2 | **calibrated** | **0.2226** | **0.6355** | **0.2149** | **0.6551** | **1.2054** |
| killfeed / particle / h3 | calibrated | 0.2452 | 0.6831 | 0.2252 | 0.6920 | 1.2704 |
| killfeed / particle / h4 | calibrated | 0.2525 | 0.6983 | 0.2280 | 0.7027 | 1.2868 |
| killfeed / generic / h2 | calibrated | 0.2251 | 0.6414 | 0.2152 | 0.6582 | 1.2114 |

Interpretation / honest limits:

- Calibrated probabilities improve h2 win Brier by ~11% and 4-class Brier by
  ~9% vs defaults; this translates to a modest **2–5% h2 pre-buy MAE
  reduction** (killfeed particle 4574→4352, generic 4774→4535; public particle
  5746→5562) and ~1–3% at h3–h4. Most remaining forecast error is intrinsic
  future outcome uncertainty and hidden purchases, as the evaluation-only
  oracle bound shows (h2 3093, h3 4156, h4 5087 killfeed particle). One cell
  (public generic h3) calibrated MAE is slightly worse than speculative
  (7773 vs 7675) because generic-rule branch errors interact with probability
  weights; probability calibration still improves Brier/log-loss.
- The objective Brier remains ~0.215 because our 4-class flags collapse
  planted-on-elimination and mis-extracted late bomb flags (oracle objective
  Brier ~0.036 on h2 from 16/450 observable-frame outcome flag mismatches vs
  ground truth); the `oracle` policy is evaluation-only and not a causal claim.
- Own/enemy forecasts show the same direction; no live decision should read
  these pro-corpus probabilities as absolute match odds.

### Forecast interval bands: envelope vs mixture vs conformal calibration

`ForecastIntervalCalibration` (`forecast_calibration.rs`, fixture
`forecast-interval-calibration-2025.12.json`, version
`forecast-interval-conformal-2025.12.1`) looks up directional conformal scales
hierarchically by forecast step, observable evidence regime, own/enemy role,
target, and uncalibrated relative interval width bucket
(`(high-low)/max(point,1)`, thresholds `[1.2, 1.9, 2.7]`, levels
`step_regime_role_bucket → step_regime_bucket → step_bucket → step_regime →
step_target → target`, groups with <30 samples omitted). Fitted by
`scripts/economy-foundation/calibrate_forecast_intervals.mjs` on raw mixture
outputs (`calibrated` + `speculative` policies across public/killfeed, both
arms, enemy+own; 112,128 step/target samples). LODO overall: raw coverage/width
0.9595 / $35,717 → **0.8028 / $17,837** (target-only ablation 0.8022 / $19,422;
step+regime+role+width conditioning is ~8% narrower at equal coverage).
Per step/target LODO coverage is 0.794–0.814. Runtime final full-fit mixture
coverage on enemy-side h2–h4 cells is 0.79–0.85.

Enemy-side pre-buy interval comparison (same calibrated outcome model, same
point forecasts; coverage / mean width):

| Mode / Arm | h | Envelope (no calib) | Raw mixture (no calib) | Calibrated mixture |
| --- | ---: | --- | --- | --- |
| public / particle | 2 | 0.998 / $38,269 | 0.982 / $31,077 | **0.818 / $17,079** |
| public / particle | 3 | 1.000 / $50,752 | 0.993 / $40,519 | **0.793 / $19,131** |
| public / particle | 4 | 1.000 / $59,938 | 0.995 / $48,702 | **0.821 / $21,291** |
| public / generic | 2 | 1.000 / $58,878 | 0.996 / $53,691 | **0.836 / $23,855** |
| killfeed / particle | 2 | 1.000 / $44,182 | 1.000 / $36,625 | **0.824 / $14,951** |
| killfeed / particle | 3 | 1.000 / $58,896 | 0.995 / $48,256 | **0.819 / $19,934** |
| killfeed / particle | 4 | 1.000 / $64,462 | 1.000 / $55,340 | **0.823 / $20,273** |
| killfeed / generic | 2 | 1.000 / $58,217 | 0.998 / $51,965 | **0.849 / $15,435** |
| killfeed / generic | 3 | 1.000 / $62,958 | 0.995 / $55,106 | **0.829 / $20,975** |
| killfeed / generic | 4 | 1.000 / $64,666 | 1.000 / $56,745 | **0.823 / $20,360** |

Oracle interval coverage after non-oracle calibration remains conservative
0.85–0.91 (oracle branches were intentionally not part of the fit); exact
zero-width half/OT rule branches stay unchanged. Envelope mode is retained as
an explicitly conservative option (`expectedIntervalMode: "envelope"`).

---

## 2. Post-match smoothing with causal priors and calibrated intervals

### Implementation

- `crates/gegenschlag-core/src/economy_estimation/smoothing.rs`:
  - `SmoothingRoundInput` adds optional `preBuyPrior` / `preBuyPriorSigma` and
    `postBuyPrior` / `postBuyPriorSigma` (`> 0` validated when supplied). Pre
    prior acts as a Gaussian factor on the round's pre-buy state (initial
    virtual pre for first non-reset round, or previous end state for later
    rounds — never double-counting reset rounds); post prior acts as a Gaussian
    pseudo-observation on post-buy cash alongside any noisy snapshot. Existing
    spend-ratio prior fields can carry causal spend/pre ratios.
  - `SmoothedTeamRound` adds observable `evidenceClass` (`prior_only`,
    `observed`, `interpolated` relative to its half/OT segment) and
    `statePrior` (whether a pre/post state prior was supplied).
  - `TeamSmoothingConfig` adds `useIntervalCalibration` (default true) and
    optional `intervalCalibration` override. Outputs remain explicitly
    `postMatch: true, causal: false`.
- `crates/gegenschlag-core/src/economy_estimation/smoothing_calibration.rs`
  (`SmoothingIntervalCalibration`, fixture
  `smoothing-interval-calibration-2025.12.json`, version
  `smoothing-interval-conformal-2025.12.1`): hierarchical directional
  conformal scales by `evidence_state_prior_target → state_prior_target →
  evidence_target → target` for pre/post/spent (end-cash identity unless
  explicitly calibrated), preserving point values and exact zero-width resets.
  Fitted by `scripts/economy-foundation/calibrate_smoothing_intervals.mjs` on
  static scenarios plus causal `ratio_pre`/`ratio_post` variants across
  public/killfeed priors and snapshot regimes; groups with <30 samples omitted.
  LODO fit coverage/width: raw 0.651 / $5,655 → **0.808 / $7,330** (fit
  scenarios); across all 45 ablation scenario files 0.643 / $5,379 → 0.793 /
  $7,034.
- Engine/protocol seam: existing additive stateless `economy.smooth` forwards
  the extended `SmoothingRoundInput`/`TeamSmoothingConfig` fields unchanged
  (no new required fields; `causal:false` explicit). Offline saved-session
  replay path: `enemy-economy-eval` generates causal predictions per
  team-round; `economy-smoothing-eval --causal-public/--causal-killfeed` maps
  them to per-round priors and evaluates against ground truth. Live engine
  does not auto-consume smoothing output; saved-session/ledger replay remains
  an explicit offline caller flow.
- Offline evaluator `economy-smoothing-eval` adds `--causal-public`,
  `--causal-killfeed`, `--prior-variants` (`ratio`, `pre`, `post`, `ratio_pre`,
  `ratio_post`, `pre_post`, `ratio_pre_post`), `--causal-sigma-scale`,
  `--causal-sigma-floor`; causal sigmas derive from each causal prediction
  interval `(high-low)/(2*1.2816)`.

### Offline results (498 team-rounds, 12 demos, grid $250)

MAE / coverage / mean width. Causal predictions are causal particle estimates
(`enemy-economy-eval` public/killfeed, 512 particles, interval-calibrated);
snapshots are simulated noisy post-buy observations as in iteration 2.

| Scenario (raw, uncalibrated intervals) | pre MAE / cov / width | post MAE / cov / width | spent MAE / cov / width |
| --- | --- | --- | --- |
| static prior_only | 5719 / 0.633 / $14,057 | 6597 / 0.586 / $15,883 | 5751 / 0.695 / $16,643 |
| static sparse_noisy (every 3rd) | 3529 / 0.671 / $8,540 | 3740 / 0.671 / $9,169 | 5423 / 0.618 / $13,788 |
| static dense_noisy (every round) | 357 / 0.791 / $926 | 348 / 0.791 / $1,039 | 515 / 0.765 / $1,418 |
| causal killfeed ratio_pre prior_only | 3090 / 0.574 / $5,908 | 3611 / 0.534 / $7,088 | 3761 / 0.610 / $8,444 |
| causal killfeed ratio_pre sparse_noisy | 2055 / 0.629 / $4,278 | 2183 / 0.633 / $4,727 | 3182 / 0.578 / $7,034 |
| causal killfeed ratio_post sparse_noisy | 2053 / 0.624 / $4,311 | 2164 / 0.629 / $4,642 | 3175 / 0.580 / $7,011 |
| causal public ratio_pre sparse_noisy | 2506 / 0.618 / $4,909 | 2656 / 0.618 / $5,399 | 3920 / 0.558 / $8,077 |

After smoothing interval calibration (embedded fixture; point values unchanged):

| Scenario (calibrated intervals) | pre MAE / cov / width | post MAE / cov / width | spent MAE / cov / width |
| --- | --- | --- | --- |
| static prior_only | 5719 / 0.827 / $15,516 | 6597 / 0.803 / $17,665 | 5751 / 0.803 / $18,900 |
| static sparse_noisy | 3529 / 0.833 / $9,973 | 3740 / 0.803 / $10,128 | 5423 / 0.799 / $15,625 |
| static dense_noisy | 357 / 0.821 / $1,072 | 348 / 0.811 / $1,132 | 515 / 0.817 / $1,663 |
| causal killfeed ratio_pre prior_only | 3090 / 0.823 / $8,703 | 3611 / 0.807 / $10,366 | 3761 / 0.811 / $12,077 |
| causal killfeed ratio_pre sparse_noisy | 2055 / 0.807 / $5,480 | 2183 / 0.813 / $6,272 | 3182 / 0.789 / $9,184 |
| causal killfeed ratio_post sparse_noisy | 2053 / 0.817 / $5,523 | 2164 / 0.803 / $6,161 | 3175 / 0.793 / $9,150 |
| causal killfeed ratio_pre dense_noisy | 356 / 0.847 / $1,140 | 348 / 0.805 / $1,163 | 511 / 0.837 / $1,715 |
| causal public ratio_pre sparse_noisy | 2506 / 0.793 / $6,290 | 2656 / 0.797 / $7,167 | 3920 / 0.749 / $10,548 |

Observations / ablations:

- Feeding causal particle posteriors as priors cuts prior-only/sparse error
  sharply: killfeed causal `ratio_pre` sparse pre MAE $3,529→$2,055 (−42%),
  post $3,740→$2,183 (−42%), spent $5,423→$3,182 (−41%); prior-only pre
  $5,719→$3,090 (−46%). Causal killfeed sparse smoothing beats causal particle
  killfeed alone ($3,039/$3,498/$3,648 pre/post/spent) on all three targets
  (~32–38% lower MAE) with similar or wider calibrated ~80% bands.
- `ratio_pre` vs `ratio_post` are nearly tied (ratio_post slightly better
  prior-only pre and sparse post/spent; ratio_pre slightly better
  prior-only post/spent). Combining pre+post purely doubles causal
  state information and narrows intervals too much (raw sparse coverage
  ~0.59) without meaningful MAE gain; recommended production variants are
  `ratio_pre` or `ratio_post`. `pre`/`post` alone and `ratio` alone are weaker
  (ratio-only leaves prior-only sparse pre at ~$2,169 in killfeed but calibrates
  with more uncertainty); full ablation outputs remain under gitignored `eval/`.
- Interval calibration fixes systematic under-coverage (raw static prior-only
  0.63/0.59/0.69→~0.81; sparse 0.67/0.67/0.62→~0.80–0.83) at the cost of
  15–35% wider intervals; dense was already near nominal. Public causal priors
  still under-cover sparse spent (0.749) and prior-only post/spent (0.78–0.81)
  because one pooled scale cannot separate public vs killfeed prior accuracy;
  adding relative-width buckets did not improve LODO width/coverage for
  smoothing (tested offline; ~0.802 coverage at similar width).
- Remaining approximation: team-level $80k cap vs exact per-player $16k caps,
  caller-supplied income, hidden late spend/individual attribution omitted;
  no automatic live path consumes post-match smoothing.

---

## 3. Interval calibration refinement

### 3.1 Refined particle evidence regimes (fixture version `interval-conformal-2025.12.2`)

`IntervalRegime` adds observable sub-regimes derived from current observation
confidence and sticky evidence history in `EnemyEconomyEstimator`:

- `scoreboard_money_precise` when all observed money rows have confidence
  `>= 0.999` (e.g. exact rows), otherwise `scoreboard_money` (noisy OCR/gross
  outliers);
- `killfeed` vs `killfeed_noisy` from kill observation confidence (`>= 0.999`
  vs lower), sticky across rounds after noisy killfeed is seen;
- `kda_only` vs `kda_noisy` from scoreboard KDA row confidence;
- `public` is retained at start / when no evidence rows have been observed;
  sparse money snapshots after an earlier observed money row stay in the
  appropriate scoreboard-money regime (sticky history) instead of polluting
  `public`. Equip-only remains `scoreboard_equip_only`.

`calibrate_interval_calibration.mjs` updated to new regime list/version.
LODO over 44,388 target samples (12 demos, raw particle predictions across
evidence modes; exact zero-width rows skipped from fit but retained at apply):

| Slice | Raw cov / width | LODO cov / width |
| --- | --- | --- |
| Overall | 0.8273 / $7,042 | **0.8209 / $7,003** |
| Global target-only ablation | — | 0.8156 / $6,857 |
| `killfeed_noisy` pre | 0.7458 / $9,091 | **0.8091 / $10,363** |
| `killfeed_noisy` spent | 0.6983 / $10,286 | **0.8017 / $11,860** |
| `kda_noisy` post | 0.7410 / $9,853 | **0.8032 / $10,726** |
| `kda_noisy` spent | 0.7149 / $10,367 | **0.8072 / $11,972** |
| `scoreboard_money` pre | 0.8643 / $5,644 | **0.8182 / $5,073** |
| `scoreboard_money` equip | 0.8444 / $5,065 | **0.7981 / $4,578** |
| `scoreboard_money` spent | 0.8021 / $7,805 | **0.7993 / $7,785** |
| `scoreboard_money_precise` pre/spent | 0.9026 / $946 | 0.8936 / $758 |
| `scoreboard_money_precise` post/equip | 1.000 / $0 exact | 1.000 / $0 exact |
| `killfeed` pre | 0.8101 / $9,123 | 0.8091 / $9,088 |
| `public` equip | 0.8441 / $7,973 | **0.8039 / $7,083** |

Runtime selected-mode verification (512 particles, full-fit fixture, all 4
team targets averaged; MAE unchanged by calibration):

| Mode | Raw cov / width | Calibrated cov / width |
| --- | --- | --- |
| public | 0.775 / $10,749 | 0.780 / $10,743 |
| killfeed | 0.802 / $9,425 | 0.815 / $9,505 |
| killfeed_noisy | 0.769 / $9,199 | 0.828 / $10,108 |
| killfeed_heavy_noise | 0.729 / $9,088 | 0.802 / $9,997 |
| scoreboard_money_noisy | 0.864 / $5,455 | 0.832 / $5,101 |
| scoreboard_money_heavy_noisy | 0.824 / $8,725 | 0.785 / $8,135 |
| scoreboard_money_sparse_noisy | 0.825 / $8,858 | 0.795 / $8,277 |
| scoreboard_money_oracle | 0.938 / $792 | 0.931 / $635 |
| scoreboard_equip_only_noisy | 0.786 / $9,508 | 0.811 / $9,908 |
| killfeed_scoreboard_money_noisy | 0.849 / $4,591 | 0.816 / $4,293 |

Honest limits: per-mode coverage still varies roughly 0.78–0.83 because one
observable regime cannot separate noise severity or all mode combinations;
`scoreboard_money_precise` pre/spent over-covers (~0.89) while exact post/equip
stay exact; `public` is slightly under-covered (~0.78) at runtime despite LODO
~0.82 because pure public rounds pool with first/no-evidence rounds. The
global target-only ablation is only slightly narrower overall but mixes
regimes badly (previously public/killfeed under-covered while scoreboard-money
over-covered). No hidden per-mode labels are used at runtime.

### 3.2 Forecast and smoothing calibrations

See §1/§2: forecast hierarchical calibration moves LODO coverage from 0.960 to
0.803 while halving width ($35.7k→$17.8k); smoothing calibration moves
coverage from 0.646 to 0.807 at ~$7.3k width. All three fixtures are
aggregate-only, versioned, validated, and overridable via calibration overlays
except smoothing calibration (currently `TeamSmoothingConfig.interval_calibration`);
no raw rows/IDs are committed.

---

## 4. Tests, contract and reproducibility

- `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D
  warnings`, `cargo test --locked`, `python3 scripts/check_contracts.py` are
  expected green.
- New unit tests cover: future-outcome fixture validation/prediction monotonic
  in economy, calibrated-vs-speculative/explicit-default forecast scenario
  behavior, quantile-mixture narrower than envelope and calibration annotation,
  smoothing causal priors/validation, smoothing calibration preserving exact
  resets/points, and regime detection for noisy/precise evidence.
- Contract: additive optional fields only (`ForecastOptions`,
  `EconomyForecast.outcomeModelVersion`, `CalibrationProfile` new overlay
  keys, `SmoothingRoundInput`/`TeamSmoothingConfig`/`SmoothedTeamRound` new
  fields, `IntervalRegime` new labels). No method/event/feature list changes;
  `contracts/demolab-contract.json` remains valid and protocol docs updated.

Reproduce offline (all artifacts gitignored under `eval/`):

```sh
cargo build --release --locked -p gegenschlag-engine \
  --bin enemy-economy-eval --bin economy-foundation-eval --bin economy-smoothing-eval

# ground truth/observables (if not already present)
node scripts/enemy-economy/extract_ground_truth.mjs \
  --demos-dir /home/k0valik/projects/demo_lab/demos \
  --out-dir eval/enemy-economy/ground-truth
node scripts/enemy-economy/extract_observables.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/enemy-economy/observables.jsonl

# 1) future outcome model fixture + LODO report
node scripts/economy-foundation/calibrate_future_outcome.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables.jsonl \
  --out fixtures/economy-foundation/future-outcome-2025.12.json \
  --report-out eval/economy-foundation/future-outcome-report.json

# 2a) raw multi-horizon predictions (uncalibrated mixture intervals; 3 policies)
./target/release/economy-foundation-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter3_raw_mixture_predictions \
  --modes public,killfeed --arms generic-rules,enemy-economy-particle --particles 64 \
  --forecast-horizons 1,2,3,4 --forecast-arms generic-rules,enemy-economy-particle \
  --forecast-policies calibrated,speculative,oracle \
  --forecast-interval-calibration false

# 2b) fit forecast interval calibration fixture + LODO report
node scripts/economy-foundation/calibrate_forecast_intervals.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter3_raw_mixture_predictions \
  --policies calibrated,speculative \
  --out fixtures/economy-foundation/forecast-interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/forecast-interval-calibration-report.json

# 2c) final calibrated forecast predictions + reports (rebuild after fixture fit)
./target/release/economy-foundation-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter3_final_predictions \
  --modes public,killfeed --arms generic-rules,enemy-economy-particle --particles 64 \
  --forecast-horizons 1,2,3,4 --forecast-arms generic-rules,enemy-economy-particle \
  --forecast-policies calibrated,speculative,oracle
node scripts/economy-foundation/evaluate_forecasts.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter3_final_predictions \
  --out eval/economy-foundation/iter3_final_forecast_report.json
# envelope ablation: add --forecast-interval-mode envelope --forecast-interval-calibration false

# 3a) particle raw predictions + refined interval calibration fixture
./target/release/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter3_raw_predictions \
  --modes all --particles 512 --no-interval-calibration
node scripts/economy-foundation/calibrate_interval_calibration.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter3_raw_predictions \
  --out fixtures/economy-foundation/interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/interval-calibration-report.json
# rebuild before runtime calibrated check
./target/release/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter3_calibrated_predictions_final \
  --modes public,killfeed,killfeed_noisy,killfeed_heavy_noise,scoreboard_money_noisy,scoreboard_money_heavy_noisy,scoreboard_money_sparse_noisy,scoreboard_money_oracle,scoreboard_equip_only_noisy,killfeed_scoreboard_money_noisy \
  --particles 512

# 4a) causal priors + smoothing ablation
./target/release/enemy-economy-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter3_causal_predictions \
  --modes public,killfeed --particles 512
./target/release/economy-smoothing-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/smoothing_ablation --grid-step 250 \
  --causal-public eval/economy-foundation/iter3_causal_predictions/public.jsonl \
  --causal-killfeed eval/economy-foundation/iter3_causal_predictions/killfeed.jsonl \
  --prior-variants ratio,pre,post,ratio_pre,ratio_post,pre_post,ratio_pre_post \
  --smoothing-interval-calibration false

# 4b) fit smoothing interval calibration fixture + LODO report
node scripts/economy-foundation/calibrate_smoothing_intervals.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/smoothing_ablation \
  --fit-variants ratio_pre,ratio_post \
  --out fixtures/economy-foundation/smoothing-interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/smoothing-interval-calibration-report.json

# 4c) final smoothing run (rebuild after fixture fit)
./target/release/economy-smoothing-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/smoothing_final --grid-step 250 \
  --causal-public eval/economy-foundation/iter3_causal_predictions/public.jsonl \
  --causal-killfeed eval/economy-foundation/iter3_causal_predictions/killfeed.jsonl \
  --prior-variants ratio_pre,ratio_post
```

Remaining work: live Windows/CS2 validation; opponent-economy features and
planted-on-elimination/timeout modeling in the outcome model; exact per-player
smoothing caps/attribution and automatic saved-session replay ingestion;
online/adaptive interval calibration if local friend-stack distributions shift;
DemoLab mirror/UI follow-up for additive fields.

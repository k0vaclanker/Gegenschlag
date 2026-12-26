# Economy estimation/forecasting iteration 4: joint both-team outcome model, planted-on-elimination forecasts, player-aware smoothing and calibration refinement

Status: **iteration 4 complete on branch `feature/economy-estimation-iteration4`**
(created from `main` at `65c27b1`), 2026-12-27. This slice continues
[`economy-estimation-iteration3.md`](economy-estimation-iteration3.md) with:

1. A **joint both-team future-round outcome model v2**
   (`future-outcome-2025.12.2`, fixture
   `fixtures/economy-foundation/future-outcome-2025.12.json`):
   - win probability uses target **and opponent** pre-buy/equipment
     (absolute, bucket-relative and differential features);
   - objective probabilities are fitted/evaluated with **round-end objective
     semantics** (post-elimination late bomb detonations no longer count as
     objective rounds);
   - winner-side **planted-given-non-objective** models split elimination
     scenarios into planted/unplanted branches, and opponent estimates are
     propagated recursively through multi-horizon scenario paths;
   - forecast evaluation now reports planted/6-class metrics and aligned
     observable-frame ground truth.
2. **Player-aware post-match smoothing** with exact per-player `$16k` caps,
   per-player income/attribution and per-player observations/priors:
   - a deterministic seeded particle smoother with a shared team-spend factor
     and ancestral smoothing (`player_particle_smoother_v1`) for team
     snapshots/priors;
   - factored independent per-player exact grid DP
     (`player_factored_grid_smoother_v1`) when per-player snapshots are
     supplied (avoids 5-D likelihood collapse while retaining exact player
     caps/income/attribution);
   - physical-cap clamping and an expanded smoothing interval calibration
     fixture (`smoothing-interval-conformal-2025.12.2`) with distinct
     team-only, player-team and per-player target keys.
3. **Forecast interval calibration refit**
   (`forecast-interval-conformal-2025.12.2`) on the new 5-branch/planted
   forecast distribution with updated LODO evaluation.
4. Additive engine/protocol seam: `economy.smooth` accepts the extended
   per-player/causal-prior inputs and returns `method`, `version`,
   `playerMode`, `exactPlayerCaps` and optional per-round `players`; the
   outcome-model overlay validates the new fixture; docs/fixtures updated.

All real demo-derived artifacts remain gitignored under `eval/`; committed
files contain code, aggregate fixture parameters, scripts, synthetic tests and
docs only. No real IDs/raw demos are committed. No Windows/live CS2 validation
is claimed; environment/economy evaluation remains offline on the local
12-demo corpus.

---

## 1. Future-round outcome model v2 and multi-horizon forecasts

### 1.1 Implementation

- `crates/gegenschlag-core/src/economy_estimation/outcome_model.rs`:
  - `WIN_MODEL_FEATURES` expands to 16 features:
    `side_t`, `half_start`, `overtime`, `score_diff`, `loss_streak`,
    `pre_buy_norm`, `equip_norm`, `pre_buy_rel_bucket`, `equip_rel_bucket`,
    `opp_pre_buy_norm`, `opp_equip_norm`, `opp_pre_buy_rel_bucket`,
    `opp_equip_rel_bucket`, `economy_diff_norm`, `equip_diff_norm`,
    `round_norm`.
  - `FutureOutcomeContext` adds optional `opponent_pre_buy_money` /
    `opponent_equip_value`; missing opponent values fall back to bucket means
    for relative/differential features.
  - `FutureOutcomeModel` adds `planted_models` keyed by winner side
    (`PLANTED_MODEL_FEATURES = ["round_norm","overtime","half_start"]`;
    intercept-only supported). `planted_probability(winner_side, context)`
    predicts `P(planted | winner side, non-objective ending)` without the
    win/objective 0.05..0.95 clamp (`1e-4..1-1e-4`).
  - `FutureOutcomeProbabilities` adds
    `planted_given_target_win_no_objective` /
    `planted_given_target_loss_no_objective`, plus six-way outcome methods
    (`win_elimination_planted`, `win_elimination_no_plant`,
    `loss_elimination_planted`, `loss_elimination_no_plant`).
  - Fixture version `future-outcome-2025.12.2`; validation rejects missing or
    unsupported planted models/features.
- `crates/gegenschlag-core/src/economy_estimation/forecast.rs`:
  - `calibrated_scenarios_from_probabilities` emits objective branches plus
    planted/unplanted elimination branches. Negligible planted tails
    (`<=0.02` or `>=0.98`) are folded into the dominant elimination branch
    and probabilities stay normalized; typical T-target nodes produce 5
    branches (`CT` non-objective winners are almost never planted).
  - `forecast_subject` resolves an opponent team estimate from
    `request.estimates` and carries it through `NodeState`; for horizons
    `> 1`, step paths advance both target and opponent team states through the
    same scenario (`forecast_branch` for both sides when the model consumes
    opponent features, with isolated assumption/unknown accumulators).
  - `outcome_context` supplies opponent pre-buy/equipment from opponent
    metrics when available; model version is exposed as `outcomeModelVersion`.
- `scripts/economy-foundation/calibrate_future_outcome.mjs`: fits win,
  objective and planted models with L2-regularized Newton logistic regression
  (win λ=25, objective λ=5, planted λ=5), deduplicates objective/planted
  training to one sample per real round (winner side), uses round-end
  objective labels, and writes aggregate-only weights/standardization/bucket
  means plus LODO ablations. `evaluate_forecasts.mjs` normalizes ground-truth
  objective labels the same way and reports win/objective/planted/4-class/
  6-class Brier/log-loss and calibration bins.

### 1.2 Label/Semantics fixes

In the local corpus, 74 T elimination wins are non-objective; 62 were planted
(`ct_killed` after plant) and 12 were unplanted, while 9 CT elimination wins
had raw late bomb detonation events after `endTick`. Round-end objective is
now determined by `reason == bomb_exploded/bomb_defused` (or bomb event tick
`<= endTick`), matching observable frame flags and reward rules. This removes
the evaluation/oracle mismatch (oracle policy outcome Brier/log-loss = 0 on
all horizons) and makes planted probabilities meaningful: among non-objective
rounds, T winners are planted 62/74 = 83.8% while CT winners are 0/103.

### 1.3 Offline outcome-model calibration (LODO, 12 demos, 498 team-rounds)

LODO folds hold out one demo entirely; win metrics over team-rounds, planted
conditional metrics over non-objective samples.

| Model | win Brier | win log-loss | objective Brier | 4-class Brier | 4-class log-loss | 6-class Brier | 6-class log-loss | planted Brier | planted cond. Brier |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| default 0.5 win / 0.3 obj | 0.2500 | 0.6932 | 0.2057 | 0.7057 | 1.2948 | 0.8320 | 1.7875 | 0.2611 | 0.2500 |
| side-conditional constants | 0.2515 | 0.6963 | 0.2071 | 0.7041 | 1.2922 | 0.7276 | 1.4260 | 0.2512 | 0.0576 |
| public-context logistic | 0.2419 | 0.6772 | 0.2014 | 0.6778 | 1.2443 | 0.7049 | 1.3782 | 0.2417 | 0.0576 |
| v1 target-only economy | 0.2251 | 0.6387 | 0.2010 | 0.6570 | 1.2058 | 0.6881 | 1.3397 | 0.2358 | 0.0576 |
| **v2 joint both-team (LODO)** | **0.2111** | **0.6045** | **0.2005** | **0.6401** | **1.1717** | **0.6743** | **1.3056** | **0.2311** | **0.0576** |
| full-fit in-sample (reference) | 0.2054 | 0.5916 | 0.1948 | 0.6247 | 1.1399 | 0.6598 | 1.2716 | 0.2251 | 0.0568 |

Win model LODO L2 grid (5/10/25/50/100) selected 25 (both-team features);
opponent features cut win Brier ~6.2% and log-loss ~5.3% relative to the v1
target-only model, and both-team reduced 4-class Brier from 0.6570 to 0.6401
and 6-class Brier from 0.6881 to 0.6743. Per-demo LODO win Brier range is
0.170–0.252. Win calibration bins (predicted quintile): q0 n=42 actual 0.071
vs 0.147; q1 n=90 0.322 vs 0.312; q2 n=233 0.498 vs 0.500; q3 n=91 0.681 vs
0.687; q4 n=42 0.929 vs 0.854. The q0/q4 tails remain somewhat
under/over-stated; no temperature scaling was added (v1 showed scale 1.0
optimal under LODO).

Planting predictions are side-conditioned intercept priors (regularization
prevented extra covariates from improving LODO); the conditional Brier drops
from 0.25 (default) to 0.0576 (constant per-side baseline is the same; the
v2 scenario branching is what uses the probability). Objective given winner
Brier is 0.1932 LODO; adding economy/score features did not improve it (tested
L2 2–25 and feature variants; kept the simple round/OT/half logistic).

### 1.4 Multi-horizon forecast evaluation (12 demos, 498 team-rounds, 64 particles)

Point/interval metrics are `MAE / interval coverage / mean width` for
`enemy-economy-particle` (forecast outcomes evaluated at each horizon's
future round; `oracle` is evaluation-only). Full per-mode/arm/role/policy table
is in gitignored `eval/economy-foundation/iter4_final_forecast_report.json`.

Enemy-side interval/point summary for `enemy-economy-particle` and `generic-rules` (`pre` / `post`; MAE / coverage / mean width; full spent/equip and own-side metrics in report):

| Mode | Arm | Policy | h2 pre | h2 post | h3 pre | h3 post | h4 pre | h4 post |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| public | enemy-economy-particle | calibrated | 5428 / 0.818 / $16699 | 6248 / 0.771 / $17875 | 6722 / 0.796 / $19011 | 6907 / 0.796 / $20633 | 7137 / 0.833 / $21374 | 7349 / 0.803 / $23150 |
| public | enemy-economy-particle | speculative | 5746 / 0.804 / $16745 | 6502 / 0.760 / $17440 | 7021 / 0.798 / $18660 | 7214 / 0.782 / $20005 | 7425 / 0.813 / $20704 | 7582 / 0.786 / $22500 |
| public | enemy-economy-particle | oracle | 4591 / 0.904 / $18026 | 5616 / 0.820 / $17427 | 5439 / 0.838 / $17596 | 6224 / 0.831 / $20381 | 6020 / 0.846 / $20972 | 6597 / 0.838 / $22976 |
| public | generic-rules | calibrated | 7446 / 0.833 / $23776 | 7163 / 0.842 / $27069 | 7570 / 0.826 / $24162 | 7362 / 0.819 / $26300 | 7558 / 0.813 / $23168 | 7546 / 0.811 / $25716 |
| public | generic-rules | speculative | 7814 / 0.813 / $23825 | 7302 / 0.840 / $26742 | 7675 / 0.850 / $24042 | 7554 / 0.819 / $25956 | 7753 / 0.823 / $23101 | 7721 / 0.808 / $25391 |
| killfeed | enemy-economy-particle | calibrated | 4240 / 0.829 / $14973 | 5591 / 0.793 / $17649 | 6025 / 0.815 / $19689 | 6531 / 0.807 / $20916 | 6654 / 0.823 / $21002 | 7095 / 0.811 / $23642 |
| killfeed | enemy-economy-particle | speculative | 4574 / 0.796 / $14780 | 5911 / 0.758 / $17277 | 6340 / 0.803 / $19227 | 6847 / 0.784 / $20373 | 7041 / 0.818 / $19931 | 7384 / 0.798 / $23082 |
| killfeed | enemy-economy-particle | oracle | 3093 / 0.876 / $15010 | 4256 / 0.869 / $17310 | 4156 / 0.899 / $19245 | 5264 / 0.885 / $20582 | 5087 / 0.861 / $21050 | 5958 / 0.866 / $23254 |
| killfeed | generic-rules | calibrated | 4393 / 0.853 / $15390 | 5738 / 0.838 / $23031 | 6099 / 0.833 / $20812 | 6547 / 0.822 / $23162 | 6708 / 0.828 / $20917 | 7132 / 0.806 / $24119 |
| killfeed | generic-rules | speculative | 4774 / 0.802 / $15184 | 6013 / 0.829 / $22586 | 6410 / 0.824 / $20250 | 6859 / 0.805 / $22717 | 7065 / 0.821 / $20087 | 7398 / 0.798 / $23606 |


Outcome probability metrics on the same predictions (enemy side,
`enemy-economy-particle`; 4-class and 6-class Brier/log-loss):

`enemy-economy-particle`, enemy side (speculative uses 0.5/0.3 defaults; oracle outcome metrics are 0 after label alignment):

| Mode / policy / h | win Brier | win LL | objective Brier | 4-class Brier | 6-class Brier | 6-class LL | planted Brier | planted cond. Brier |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| public / calibrated / h2 | 0.2130 | 0.6131 | 0.1980 | 0.6329 | 0.6619 | 1.2864 | 0.2277 | 0.0533 |
| public / calibrated / h3 | 0.2422 | 0.6770 | 0.2086 | 0.6830 | 0.7021 | 1.3588 | 0.2414 | 0.0476 |
| public / calibrated / h4 | 0.2437 | 0.6802 | 0.2093 | 0.6877 | 0.7060 | 1.3662 | 0.2422 | 0.0500 |
| public / speculative / h2 | 0.2500 | 0.6931 | 0.2109 | 0.7109 | 0.8696 | 5.7652 | 0.3016 | 0.3248 |
| public / speculative / h3 | 0.2500 | 0.6931 | 0.2177 | 0.7177 | 0.8787 | 5.8461 | 0.3097 | 0.3379 |
| public / speculative / h4 | 0.2500 | 0.6931 | 0.2194 | 0.7194 | 0.8761 | 5.7283 | 0.3089 | 0.3309 |
| killfeed / calibrated / h2 | 0.2104 | 0.6075 | 0.1990 | 0.6306 | 0.6605 | 1.2808 | 0.2288 | 0.0533 |
| killfeed / calibrated / h3 | 0.2397 | 0.6719 | 0.2086 | 0.6792 | 0.6987 | 1.3537 | 0.2394 | 0.0476 |
| killfeed / calibrated / h4 | 0.2456 | 0.6841 | 0.2096 | 0.6891 | 0.7074 | 1.3701 | 0.2426 | 0.0500 |
| killfeed / speculative / h2 | 0.2500 | 0.6931 | 0.2109 | 0.7109 | 0.8696 | 5.7652 | 0.3016 | 0.3248 |
| killfeed / speculative / h3 | 0.2500 | 0.6931 | 0.2177 | 0.7177 | 0.8787 | 5.8461 | 0.3097 | 0.3379 |
| killfeed / speculative / h4 | 0.2500 | 0.6931 | 0.2194 | 0.7194 | 0.8761 | 5.7283 | 0.3089 | 0.3309 |
| both / oracle / h2–h4 | 0 | 0 | 0 | 0 | 0 | 0 | 0 | 0 |


Interpretation / honest limits:

- Calibrated v2 improves h2 win Brier over speculative defaults from 0.2500
  to ~0.213 (public) / ~0.210 (killfeed) and lowers h2 pre-buy MAE ~2–7%
  depending on mode/arm (public particle 5562→5428, killfeed particle
  4352→4240); h3/h4 gains are smaller but consistently positive on calibrated
  point MAE vs speculative in public/killfeed particle cells.
- Six-class log-loss shows the planted-on-elimination fix clearly: speculative
  elimination branches always encode `planted=false`, producing 6-class
  log-loss ~5.7–5.8; calibrated planted splits reduce it to ~1.28–1.37.
  Four-class objective/win probabilities remain the main intrinsic error
  source; the oracle gap (e.g. killfeed particle h2 pre 4240 vs oracle 3093)
  is mostly future outcome/opponent uncertainty and hidden purchases.
- Opponent propagation through recursive paths uses forecasted opponent states
  (current estimates when absent), not observed future opponent economy; no
  joint distribution/coupling beyond deterministic path state. All point/MAE
  numbers are evaluated on the same 12-demo corpus used for fitting/calibration
  (LODO is reported for outcome probabilities and interval calibration, not
  for every forecast MAE cell); treat them as corpus diagnostics, not match
  odds for arbitrary friend-stack play.

---

## 2. Player-aware post-match smoothing

### 2.1 Inputs/implementation

- `crates/gegenschlag-core/src/economy_estimation/smoothing.rs`:
  - `SmoothingRoundInput` adds optional `players:
    Vec<PlayerSmoothingRoundInput>`; each player entry carries
    `playerId?`, `name?`, `income`, `incomeSigma?`, `preReset?`,
    `observedPostBuy?`, `observationSigma?`, `spendRatioMean`,
    `spendRatioSigma`, `spendSigmaFloor?`, `preBuyPrior?`,
    `preBuyPriorSigma?`, `postBuyPrior?`, `postBuyPriorSigma?`.
  - `TeamSmoothingConfig` adds `playerParticles` (default 256, validated
    16..=4096), `playerTrajectories` (default 256, 16..=4096),
    `playerCashCap` (default $16,000) and `playerSeed` (deterministic default).
  - When every round has non-empty `players` (1..=5 consistent player
    order/ids), `smooth_team_rounds` dispatches to
    `smooth_player_rounds`; otherwise the existing team grid DP is unchanged.
  - **Joint path** (`player_particle_smoother_v1`, used for prior-only and
    team-snapshot rounds): deterministic seeded SIR particle filter over
    joint player end-cash states. Each round samples a **shared team spend
    total** from the team-level spend-ratio prior and allocates it
    proportionally to per-player spend priors with bounded redistribution,
    so calibrated team-level spend totals are preserved while individual
    players differ; exact per-player `$16k` caps and per-player income are
    applied on the transition. Per-player and team post-buy snapshots/priors
    are Gaussian likelihoods; resampling triggers only when ESS < N/2 and
    parent indices are stored for ancestral smoothing (no biased backward
    transition approximation). Team bands come from the joint selected
    trajectories (preserving sum/cap correlation).
  - **Factored path** (`player_factored_grid_smoother_v1`, used when any
    per-player post-buy snapshot is supplied): runs exact deterministic 1-D
    grid forward-backward DP independently per player (exact per-player cap,
    income, resets, observations and priors), then aggregates per-player
    posteriors into team bands with a Gaussian-variance/independence
    combination. This avoids 5-D particle likelihood collapse when five
    per-player observations arrive together; team bands are explicitly an
    approximation (documented in assumptions), while per-player bands are
    exact-grid per-player posteriors.
  - Outputs add optional per-round `players` (`preBuyMoney`, `postBuyMoney`,
    `spent`, `endCash`, `income`, `hasObservation`) and `exactPlayerCaps`;
    method/version are per-path (`player_particle_smoother_v1` /
    `player_factored_grid_smoother_v1`). All outputs stay explicitly
    `postMatch: true, causal: false`.
  - `preBuyPrior`/`postBuyPrior` causal priors remain supported; in the
    factored path team priors are split across players as an explicit
    equal-split independence approximation. Player/team bands are clamped to
    physical caps (`$16k` per player, team `maxCash`) after calibration;
    exact resets remain exact.
  - Validation covers strict round order, consistent player count/order,
    finite incomes/sigmas, reset/cap bounds, positive observation/prior
    sigmas, and config particle ranges.
- `crates/gegenschlag-core/src/economy_estimation/smoothing_calibration.rs`:
  version `smoothing-interval-conformal-2025.12.2`; distinct target keys for
  team-only smoothing (`pre`, `post`, `spent`, `end_cash`), player-mode team
  aggregates (`player_team_pre`, `player_team_post`, `player_team_spent`,
  `player_team_end_cash`) and per-player bands (`player_pre`, `player_post`,
  `player_spent`, `player_end_cash`).
- `crates/gegenschlag-engine/src/bin/economy_smoothing_eval.rs` builds
  per-player inputs from observable round outcomes, killfeed (kill awards,
  deaths, timeout-zero state), planter/defuser attribution (added to
  `scripts/enemy-economy/extract_observables.mjs`, regenerated locally under
  gitignored `eval/`) and per-player snapshots; supports `--player-attribution
  observed|anonymous`, `--player-observation-modes team,player`,
  `--player-particles`, `--player-trajectories`, team/player scenario toggles
  and causal prior variants. `scripts/economy-foundation/evaluate_smoothing.mjs`
  reports team and pooled per-player MAE/bias/RMSE/coverage/width, cap
  violations and per-demo range.

### 2.2 Raw/calibrated results (12 demos, 498 team-rounds, 5 players each)

Selected scenarios below (full 32-scenario report:
`eval/economy-foundation/smoothing_iter4_final_report.json`); metrics are
`MAE / coverage / mean width` after smoothing interval calibration unless
noted. `teamobs` = noisy team post-buy snapshot (sigma $450, 4% gross
±$1500); `playerobs` = noisy per-player snapshots (sigma $250, 4% gross
±$600 per player); sparse = every 3rd round; dense = every round; causal
priors are iteration-3 causal public/killfeed particle predictions.

| Scenario | Team pre | Team post | Team spent | Player pre | Player post | Player spent | Player end |
| --- | --- | --- | --- | --- | --- | --- | --- |
| team `prior_only` | 5719 / 0.827 / $15,516 | 6597 / 0.803 / $17,665 | 5751 / 0.803 / $18,900 | — | — | — | — |
| team `sparse_noisy` | 3514 / 0.843 / $9,500 | 3717 / 0.811 / $10,046 | 5424 / 0.805 / $15,926 | — | — | — | — |
| team `dense_noisy` | 389 / 0.811 / $1,038 | 389 / 0.817 / $1,126 | 581 / 0.809 / $1,760 | — | — | — | — |
| team prior causal killfeed `ratio_pre` | 3092 / 0.825 / $8,466 | 3611 / 0.807 / $10,013 | 3773 / 0.803 / $12,270 | — | — | — | — |
| team sparse causal killfeed `ratio_pre` | 2032 / 0.807 / $5,204 | 2153 / 0.825 / $6,226 | 3187 / 0.793 / $9,368 | — | — | — | — |
| team dense causal killfeed `ratio_post` | 383 / 0.847 / $1,121 | 385 / 0.807 / $1,094 | 575 / 0.825 / $1,853 | — | — | — | — |
| player joint prior-only | 5730 / 0.827 / $15,916 | 6608 / 0.803 / $18,111 | 5837 / 0.803 / $19,390 | 1295 / 0.885 / $3,440 | 1490 / 0.872 / $3,940 | 1418 / 0.801 / $4,346 | 1493 / 0.872 / $3,940 |
| player sparse teamobs | 3598 / 0.859 / $14,230 | 3820 / 0.870 / $13,449 | 5588 / 0.896 / $25,384 | 985 / 0.853 / $3,453 | 1092 / 0.837 / $3,346 | 1339 / 0.823 / $4,651 | 1091 / 0.839 / $3,732 |
| player dense teamobs | 392 / 0.795 / $1,483 | 382 / 0.771 / $1,449 | 575 / 0.817 / $2,448 | 605 / 0.735 / $1,904 | 696 / 0.719 / $2,050 | 748 / 0.726 / $2,623 | 693 / 0.721 / $2,214 |
| player sparse playerobs | 3574 / 0.731 / $7,895 | 3820 / 0.735 / $9,319 | 5428 / 0.653 / $13,915 | 834 / 0.805 / $2,441 | 897 / 0.762 / $2,419 | 1269 / 0.767 / $3,808 | 900 / 0.762 / $2,483 |
| player dense playerobs | 602 / 0.853 / $2,038 | 641 / 0.783 / $2,013 | 916 / 0.803 / $3,389 | **185** / 0.784 / $618 | **199** / 0.771 / $679 | 278 / 0.792 / $1,024 | 209 / 0.770 / $695 |
| player prior causal killfeed `ratio_pre` | 3074 / 0.827 / $8,720 | 3588 / 0.811 / $10,381 | 3774 / 0.815 / $12,155 | 841 / 0.836 / $2,244 | 987 / 0.815 / $2,628 | 1097 / 0.791 / $3,126 | 980 / 0.814 / $2,601 |
| player sparse teamobs causal killfeed `ratio_pre` | 2027 / 0.797 / $5,550 | 2164 / 0.799 / $6,420 | 3232 / 0.781 / $9,877 | 741 / 0.814 / $2,202 | 844 / 0.784 / $2,410 | 990 / 0.794 / $3,107 | 838 / 0.784 / $2,451 |
| player dense teamobs causal killfeed `ratio_post` | 366 / 0.851 / $1,230 | 360 / 0.805 / $1,247 | 543 / 0.823 / $1,968 | 557 / 0.790 / $1,659 | 646 / 0.770 / $1,870 | 694 / 0.781 / $2,303 | 642 / 0.768 / $1,906 |


Raw (uncalibrated) interval comparison on the same point estimates (MAE /
coverage / width): team prior-only 5719 / 0.632 / $14,057, sparse 3514 /
0.679 / $8,531, dense 389 / 0.807 / $936; player joint prior-only team pre
5730 / 0.625 / $13,929, player pre 1295 / 0.906 / $3,828; player sparse
teamobs team pre 3598 / 0.602 / $7,395, player pre 985 / 0.793 / $2,564;
player dense teamobs team pre 392 / 0.617 / $724, player pre 605 / 0.660 /
$1,318; factored playerobs dense team pre 602 / 0.532 / $1,002, player pre
185 / 0.685 / $425. Exact raw widths are in gitignored `smoothing_iter4_raw`
prediction files; point MAE is unchanged by calibration.

Ablations/observations:

- **Player-level gains from per-player snapshots**: dense player pre/post MAE
  drops from 605/696 (team snapshot only) to **185/199** with per-player
  snapshots (−69%/−71%), and sparse player pre/post from 985/1092 to
  834/897 (−15%/−18%). The tradeoff is team-total accuracy: independent
  per-player snapshot noise and factored aggregation make dense team pre MAE
  worse (392→603) than a single team total snapshot; sparse team pre is
  similar (3598→3574). Recommended: supply team totals together with
  per-player rows when both are observable, or choose the best available
  granularity for the decision.
- **Causal priors**: feeding causal public/killfeed predictions as team
  priors (via shared/factored priors) cuts prior-only error by ~46%
  (killfeed ratio_pre player-mode team pre 5730→3074; post 6608→3588; spent
  5837→3774) and sparse error by ~44% (teamobs sparse team pre 3598→2027,
  post 3820→2164, spent 5588→3232). Causal `ratio_pre` vs `ratio_post` are
  nearly tied; combining both remains redundant and leaves sparse coverage
  lower without meaningful MAE gain (same iteration-3 finding). Dense causal
  priors slightly improve dense team MAE (392→366 pre).
- **Attribution ablation** (`--player-attribution anonymous`, observed full
  run vs equal split of team income): dense playerobs player pre MAE
  185→285 (+54%), post 199→204; dense teamobs player pre 605→671 (+11%);
  sparse playerobs pre 834→883 (+6%), sparse teamobs player pre 985→1020
  (+4%). Exact planter/defuser/kill attribution mainly helps dense
  per-player estimation; prior-only player MAE 1295→1322 (+2%).
- **Exact caps**: player point and interval bands never exceed `$16,000`
  (`capViol=0` after physical clamping); team caps/priors and per-player
  resets exact.
- **Smoothing interval calibration LODO** (code path: 233,064 target samples
  over 32 scenarios, hold out one demo): raw coverage/width 0.6691 / $2,888
  → **LODO 0.7973 / $3,880**; by evidence interpolated 0.643→0.793,
  observed 0.655→0.783, prior-only 0.713→0.823; by target all LODO coverages
  0.788–0.821 (team/player pre/post/spent/end/cash keys). Runtime per-scenario
  coverage still varies: e.g. team-only dense/sparse 0.81–0.84, player
  teamobs sparse ~0.86–0.90, factored playerobs sparse team aggregates
  0.65–0.74 (under-covered because one scale cannot separate observation
  mode/player-team uncertainty), while player bands are 0.73–0.89. This is
  honest residual miscoverage from a single hierarchical scale per target.

### 2.3 Saved-session / ledger replay integration

This iteration keeps live sessions untouched and documents the explicit
offline seam: saved-session/ledger round snapshots (including per-player
income/attribution/observations and causal predictions generated from the
same saved history) are serialized into `economy.smooth` inputs or the
`economy-smoothing-eval` JSONL format; the engine method is pure/stateless and
returns `postMatch:true, causal:false` with optional `players`. There is no
automatic live smoothing consumption or hidden session mutation; DemoLab can
export/persist completed-session snapshots and call `economy.smooth` (or the
offline evaluator scripts) to reproduce smoothing. This is an additive seam,
not a live-causal claim.

---

## 3. Interval calibration refinement

- **Smoothing calibration** (above) is refined to distinguish team-only,
  player-mode team aggregate, and per-player target keys, with LODO coverage
  0.797 overall and 0.788–0.821 across targets; caps clamped after widening.
  The fixture remains aggregate-only and overridable via
  `TeamSmoothingConfig.interval_calibration` or disabled via
  `useIntervalCalibration:false`.
- **Forecast interval calibration** (`forecast-interval-calibration-2025.12.json`,
  version `forecast-interval-conformal-2025.12.2`) is refit on 112,128 target
  samples of raw mixture intervals from the new outcome model/5-branch
  distribution across public/killfeed, both arms, own/enemy,
  calibrated+speculative (210/107/56/32/16/4 fitted groups at the six
  hierarchy levels). LODO: raw coverage/width 0.9586 / $35,695 →
  **0.8028 / $17,769** (target-only ablation 0.8023 / $19,393; full-fit
  in-sample 0.8106 / $17,701). Runtime enemy-side calibrated pre/post
  coverage at h2–h4 is 0.77–0.85 across modes/arms (full table in section
  1.4); hierarchical step/regime/role/width-bucket/target lookup preserves
  exact zero-width rule branches and clamps to `$80k` team caps.
- **Particle estimator interval fixture** remains version
  `interval-conformal-2025.12.2` from iteration 3 (no new regime labels were
  added in iteration 4; noise-severity thresholds beyond confidence, and
  sparse-money stale regime labels, were considered but not locked without
  holding out suitable mode evidence). The smoothing/player and forecast
  recalibrations above are the new evidence-backed calibration changes.

---

## 4. Engine, protocol, contract and DemoLab follow-ups

- `economy.smooth` (engine.rs) forwards extended inputs unchanged through
  serde and returns `postMatch`, `causal`, `method`, `version`, `playerMode`,
  `exactPlayerCaps`, `rounds` (with optional per-round `players`). No new
  methods/events/features were required; `contracts/demolab-contract.json`
  remains valid (additive optional fields only), and `docs/protocol.md`
  documents the new fixture versions/fields.
- Calibration overlays: `<dataDir>/calibration.json` `futureOutcomeModel`
  validates version 2 fixtures including `plantedModels`; existing
  `forecastIntervalCalibration` override accepts the refit fixture; smoothing
  calibration is overridable via `TeamSmoothingConfig.intervalCalibration`.
- DemoLab follow-ups (not edited here): mirror the additive player smoothing
  fields/player breakdown in the Economy/Match UI (show team+player bands and
  observation mode/attribution), surface forecast planted probabilities /
  planted-vs-unplanted elimination branches and new model version, offer
  saved-session replay export -> `economy.smooth`, and note that per-player
  snapshots vs team totals have a team-vs-individual accuracy tradeoff.

---

## 5. Tests, contract and reproducibility

Expected green: `cargo fmt --all -- --check`,
`cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`,
`python3 scripts/check_contracts.py`. New/updated tests cover:
- future outcome v2 fixture parse/validate, both-team monotonicity and
  planted side priors; calibrated scenario planted/unplanted branch count and
  probability normalization;
- smoothing player validation/caps/determinism, joint vs factored dispatch,
  per-player observations/priors influence, exact resets and calibration
  clamping;
- existing team smoothing/forecast/engine/protocol tests remain green.

Offline reproduction (all artifacts under gitignored `eval/`):

```sh
cargo build --release --locked -p gegenschlag-engine \
  --bin enemy-economy-eval --bin economy-foundation-eval \
  --bin economy-smoothing-eval --bin gegenschlag-engine

# regenerate observables with planter/defuser attribution (local-only)
node scripts/enemy-economy/extract_observables.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/enemy-economy/observables.jsonl

# 1) outcome model v2 + LODO report
node scripts/economy-foundation/calibrate_future_outcome.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables.jsonl \
  --out fixtures/economy-foundation/future-outcome-2025.12.json \
  --report-out eval/economy-foundation/future-outcome-report.json

# 1b) final multi-horizon forecasts + evaluation
./target/release/economy-foundation-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter4_final_predictions \
  --modes public,killfeed --arms generic-rules,enemy-economy-particle --particles 64 \
  --forecast-horizons 1,2,3,4 \
  --forecast-arms generic-rules,enemy-economy-particle \
  --forecast-policies calibrated,speculative,oracle
node scripts/economy-foundation/evaluate_forecasts.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter4_final_predictions \
  --out eval/economy-foundation/iter4_final_forecast_report.json

# 1c) forecast interval calibration refit (raw run with --forecast-interval-calibration false,
#     --forecast-policies calibrated,speculative) then rebuild and final run
node scripts/economy-foundation/calibrate_forecast_intervals.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter4_raw_mixture_predictions \
  --policies calibrated,speculative \
  --out fixtures/economy-foundation/forecast-interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/forecast-interval-calibration-report.json

# 2) causal team predictions for smoothing priors
./target/release/economy-foundation-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/iter3_baseline_predictions \
  --modes public,killfeed --arms enemy-economy-particle --particles 64

# 3) raw smoothing ablation -> smoothing interval calibration -> final run
./target/release/economy-smoothing-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/smoothing_iter4_raw --grid-step 250 \
  --smoothing-interval-calibration false \
  --causal-public eval/economy-foundation/iter3_baseline_predictions/public/enemy-economy-particle.jsonl \
  --causal-killfeed eval/economy-foundation/iter3_baseline_predictions/killfeed/enemy-economy-particle.jsonl \
  --prior-variants ratio_pre,ratio_post --player-observation-modes team,player \
  --player-particles 512 --player-trajectories 256
node scripts/economy-foundation/calibrate_smoothing_intervals.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/smoothing_iter4_raw \
  --fit-variants ratio_pre,ratio_post \
  --out fixtures/economy-foundation/smoothing-interval-calibration-2025.12.json \
  --report-out eval/economy-foundation/smoothing-interval-calibration-report.json
# rebuild after fixture fit, then final calibrated run (same flags minus
# --smoothing-interval-calibration false) and evaluate:
node scripts/economy-foundation/evaluate_smoothing.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/smoothing_iter4_final \
  --out eval/economy-foundation/smoothing_iter4_final_report.json
```

Remaining work/blockers: live Windows/CS2 runtime validation; direct saved
session/ledger ingestion path (currently caller-driven offline/API handoff);
per-player vs team observation-mode-specific smoothing calibration and
handling partial rosters/unknown players beyond 1..=5 assumed team; broader
outcome training corpus/friend-stack calibration and opponent joint
distribution coupling; training/adaptive behavior priors per player.

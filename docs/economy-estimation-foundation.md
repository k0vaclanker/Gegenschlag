# Generic economy estimation/foundation, forecasting and adaptive overlays

> Continuation (iteration 2, branch `feature/economy-estimation-iteration2`):
> multi-round forecast horizons `1..=4` (with `horizonSteps` /
> `futureStepScenarios`), noisy-vision interval fix + versioned per-regime
> conformal interval calibration, and post-match team smoothing
> (`smoothing.rs` + stateless `economy.smooth`) are documented in
> [`economy-estimation-iteration2.md`](economy-estimation-iteration2.md).
> Statements below such as "horizon > 1 is reserved" record slice 5 and are
> superseded by iteration 2. Iteration 3 adds calibrated future-outcome
> probabilities, quantile/conformal forecast intervals, causal-prior smoothing
> and refined evidence-regime interval calibration; see
> [`economy-estimation-iteration3.md`](economy-estimation-iteration3.md).

Status: **new iteration on branch `feature/economy-estimation-foundation`**
(base `main` at `779003b`), 2026-12-26. This slice generalizes the earlier
enemy-team-only estimator into reusable, versioned, pluggable economy
estimation/forecasting basics for **both teams and individual players**, and
adds a deterministic contextual bandit + bounded online behavior overlay fed
from historical demo analysis and trusted runtime observations.

All real demo-derived artifacts stay under gitignored `eval/`; committed files
contain code, aggregate calibration/fixture parameters, scripts, docs and
synthetic tests/fixtures only. Legacy `EconomySnapshot.enemyEconomy` (the
original enemy-team DTO/API) is preserved unchanged; the foundation is strictly
additive and is exposed through new snapshot fields, protocol methods/events
and a strategy registry.

---

## 1. Modules and architecture

### Core (`crates/gegenschlag-core/src/economy_estimation/`)

| Module | Responsibility |
| --- | --- |
| `subjects.rs` | Relative/concrete subject model: `LocalPlayer`, `OwnTeam`, `EnemyTeam`, `Team { side }`, `Player { side, player_id, name, slot }`; `EconomyPerspective` resolves relative roles to concrete `ResolvedSubject`s without assuming the enemy is always the target. |
| `estimates.rs` | Generic `EconomyEstimate` (numeric metrics, categorical tags, optional player breakdown, evidence, unknowns, assumptions, `ModelVersions`, method), `NumericEstimate` (point/low/high/median/stddev/nominal coverage/quantiles), `CategoricalEstimate`, `EvidenceSummary`, `EstimationUnknown`, `WeightedSamples`, and **`EstimateBasis`** (`deterministic_rules`, `direct_observation`, `calibrated_prior`, `speculative`, `unknown`). Conversion helpers bridge legacy `EnemyTeamEstimate`/`MoneyEstimate`/`TagEstimate`/`EvidenceUsed`. |
| `observations.rs` | Bounded, pure observation ingestion: `EconomyObservationBatch` (validated, provenance source/channel/confidence), typed observations (`Public`, `Roster`, `PlayerState`, `ScoreboardRow`, `Kill`, `Bomb`, `RoundOutcome`, `NameMention`), normalized `RoundObservationSnapshot`, `ObservationLedger` with limit/batch/kill/row dedup, conservative `IdentityResolver` integration, conflict surfacing (`GSI > manual > vision > inferred`), rejection audit trail, legacy `FreezeObservation`/`RoundOutcomeObservation` adapters, `vision::ObservationBatch` adapter, and `evidence::KillEvidence` adapter. |
| `strategies.rs` | `EconomyEstimator`/`EconomyForecaster` traits, factory traits, `StrategyRegistry` (default estimator `generic-rules`, default forecaster `scenario-rules`), `EstimateRequest`/`EstimateOptions`, `StrategyContext`, `RuleBaselineEstimator` (default generic deterministic mean-field rules + calibrated behavior baseline) and `LegacyEconomyEstimator` adapting the existing enemy particle/interval/static estimators to the generic API for **any side/subject**. |
| `forecast.rs` | Causal scenario forecast API: `ForecastRequest`/`ForecastOptions`/`ForecastScenario`, `ForecastBranch`, `EconomyForecast`, `ForecastResponse`, `RuleScenarioForecaster`. Observed current-round outcome produces a single observed branch; otherwise explicit scenarios or transparent default win/loss/objective branches are used. `expected` is produced only when all scenario probabilities are provided (probability-weighted point mixture with a branch-envelope interval). |
| `adaptive.rs` | Versioned deterministic contextual bandit `AdaptivePolicy` (discounted hierarchical UCB + softmax sampled with seeded `Rng`), `AdaptiveContext`, `AdaptiveFeedback`/reward, and `OnlineBehaviorOverlay` (bounded shrinkage from trusted observed purchases/equipment by side/bucket/role/global). |

No IO, network, capture, game access or model files are used by the core.
Everything is deterministic for fixed inputs/seeds; replay yields identical
DTOs.

### Trait/registry extension seams

- Samples are serializable; strategies are constructed from `StrategyContext`
  (`RuleTable`, `EnemyBehaviorCalibration`, versions, optional overlay).
- Register a new estimator/forecaster by implementing `EstimatorFactory`/
  `ForecasterFactory` and calling `StrategyRegistry::register_estimator`/
  `register_forecaster`. `hello.features`/`economy.strategy` expose the active
  registry.
- `EstimateRequest` carries `round`, `perspective`, `subjects`, causal
  `history` frames, current `observations`, `manual` overrides and `options`;
  strategies are stateless/replayable from the request, so session replay and
  offline causal evaluation use the same code path.
- Default strategy ids:
  - `generic-rules` — `economy-rules-baseline-2025.12.1` deterministic
    mean-field rules + calibrated behavior model for all subjects.
  - `enemy-economy-particle`, `enemy-economy-intervals`, `static-prior` —
    legacy enemy-economy methods adapted to generic subjects.
  - `scenario-rules` — `economy-scenario-forecast-2025.12.1` deterministic
    scenario forecaster.

### Defaults vs learned vs guesswork (explicit bases)

- **Deterministic rules (`deterministic_rules`)**: half/OT resets, loss-bonus
  ladder, win/objective rewards, planter/defuser/T-defused/CT team bonuses,
  timeout-zero, $16k per-player cap — `cs2-2025.12` (`RuleTable`).
- **Direct observations (`direct_observation`)**: GSI local/spectated/
  allplayers player state, manual overrides, vision/OCR scoreboard rows and
  kill observations; interval bounds are zero-width for exact observed values,
  confidence capped Medium for vision.
- **Calibrated priors (`calibrated_prior`)**: behavior fixture
  `behavior-2025.12.1` (policy/tag CART trees, spend/equip linear models with
  hierarchical residual quantile tables including median residual correction,
  outcome-conditioned death patterns, kill-award/late-spend distributions,
  static bucket priors). Used for hidden spend/equipment/deaths/kill awards and
  next-round purchases.
- **Speculative (`speculative`)**: default scenario probabilities/outcomes when
  the current round outcome is not observed and no explicit scenarios are
  supplied; clearly tagged in forecast branches and `expected`. No validated
  live win-probability model is claimed.

---

## 2. Observation ingestion, identity and manual precedence

- `ObservationLedger::ingest_batch` validates bounds/confidence, dedups batch
  ids and kills (canonical attacker/victim/weapon), dedups/merges scoreboard
  and player rows (Gsi/Vision/Manual), merges public/outcome fields, resolves
  names through `identity::IdentityResolver` conservatively (exact/alias/
  confusable only when unambiguous), reconstructs GSI identities from
  SteamIDs, and keeps low-confidence/malformed rejections in an audit trail.
- `ingest_vision_batch`/`adapt_vision_batch` convert passive
  `vision::ObservationBatch` killfeed kills, scoreboard rows, bomb events and
  name mentions to normalized batches; `ingest_kill_evidence` adapts
  `evidence::KillEvidence`.
- Legacy adapters in `observations.rs` convert between normalized snapshots
  and legacy `FreezeObservation`/`RoundOutcomeObservation` (including manual
  player/roster rows), so old and new strategies share the same inputs.
- Manual overrides are stored separately and applied after inference:
  GSI direct > manual > vision > inferred/rules; conflicts are surfaced as
  assumptions/conflict records, never silently dropped. Manual team
  `averageMoney`/`equipmentValue` are per-player averages × 5; manual player
  rows can override inferred fields, while conflicting GSI values win.
- Optional `preBuyMoney`/`spent` fields on normalized player/scoreboard
  observations (when an observer/offline/vision source exposes them) feed the
  online behavior overlay; they are ignored when absent.

---

## 3. Forecasting behavior

`RuleScenarioForecaster` supports both team and player subjects and both sides
of the match.

- **Observed outcome** (`current_observations.outcome.winner` or public
  `round_winner`): one `observed_outcome` branch probability 1.0. Exact rules
  compute round-end cash/income conditioned on observed winner/bomb flags;
  observed kills give exact deaths, kill awards, timeout-zero and survival;
  missing killfeed falls back to calibrated outcome-conditioned death patterns
  and expected kill awards with wider intervals and explicit unknowns.
- **Unknown outcome**: by default generates transparent
  win/loss × objective/elimination/no-plant branches with configurable
  `defaultWinProbability` (default 0.5) and
  `defaultObjectiveProbability` (default 0.3), basis `speculative`; callers can
  supply explicit `options.scenarios` with labels, winners, bomb flags and
  probabilities.
- **Metrics per branch**: `nextRoundPreBuyMoney` (and legacy alias
  `nextPreBuyMoney`), `nextRoundPostBuyMoney`, `nextRoundSpent`,
  `nextRoundEquipValue`, `roundEndCash`; tags `teamBuyTag`/`playerBuyTag`.
  Half-start next rounds reset pre-buy cash exactly (`$800×5` regulation /
  `$12,500×5` OT) and use calibrated static bucket priors for purchases;
  otherwise the next-round purchase model is conditioned on pre-buy,
  survival/carry gear, side, bucket, score/streak context, latent team tag and
  optional online overlay, with deterministic interval propagation from
  current estimate intervals, residual bounds and latency/death uncertainty.
- **Expected mixture** is emitted only when all branch probabilities are known;
  it weights branch points and uses a conservative interval envelope spanning
  branch intervals (explicitly not a probability-perfect mixture quantile).
- **Horizon**: `options.horizon` is validated; this slice supports horizon 1
  (next-round scenario forecasts). Multi-round recursion is deliberately
  deferred rather than faking a calibrated multi-step model.
- **Assumptions/unknowns**: scenario speculation, killfeed absence, planter/
  defuser identity distribution, partial roster/team-level slot splitting and
  online overlay use are all surfaced in branch/forecast fields.

---

## 4. Adaptive strategy selection and online behavior overlay

### Contextual bandit (`AdaptivePolicy`)

- Deterministic discounted UCB-style contextual bandit with seeded softmax
  sampling (`config.discount=0.97`, `exploration=0.15`,
  `temperature=0.08`, `errorScale=16000` dollars, `coverageMissPenalty=0.05`,
  `priorCount=1`, `minContextSamples=4`) and reward
  `reward = clamp(1 - |error|/errorScale, 0, 1) * (1 - missPenalty)`.
- Contexts are hierarchical: full
  `side|bucket|score|streak|role|evidence` → coarse
  `side|bucket|role|evidence` → `side|role|evidence` → global `*`. Evidence
  labels are derived from available observations (`public`, `direct_players`,
  `roster`, `killfeed`, `scoreboard_money`, `scoreboard_kda`, `manual`).
- `AdaptivePolicy::builtin()` loads the committed aggregate calibration
  fixture `fixtures/economy-foundation/adaptive-2025.12.json` (fitted offline
  by `scripts/economy-foundation/calibrate_adaptive_policy.mjs` from both
  evidence regimes public+killfeed, both teams/roles; no player ids/demo names).
  It can be overridden by optional `adaptivePolicy` in
  `<dataDir>/calibration.json` (validated).
- Online feedback: in the engine, `economy.observe` batches containing trusted
  direct scoreboard/player observations (GSI or confidence ≥ 0.6 vision; never
  manual/inferred) are scored against pending per-player or full-team
  predictions; matches update context/global arm stats with discounting,
  persist `adaptive_policy.json` per session and force foundation cache
  recompute. Duplicate observations are suppressed by a seen-key set.

### Online behavior overlay (`OnlineBehaviorOverlay`)

- Tracks trusted observed purchases by side/bucket/role/global: spend ratio
  (`spent/pre_buy`), equipment/pre ratio, tag counts, with dedup keyed by
  `(side, round, player_key)`.
- `adjust_spend` blends observed spend ratio with the global calibration prior
  using `weight = n / (n + prior_strength)` (default `prior_strength=2.5`, so a
  few current-game observations have substantial weight), then mixes model
  predictions with the observed-ratio target; `adjust_equip` applies a bounded
  ratio multiplier; `blend_tag_distribution` blends observed tag frequencies.
- In the engine, overlay samples are derived only when normalized
  observations expose explicit `preBuyMoney`/`spent` plus post-buy money and
  equipment (GSI/vision); live default GSI does not expose spend/pre-buy for
  enemy players, so the overlay stays inactive unless such observations are
  supplied (e.g. future scoreboard/vision/observer or offline/observer feed).
  This is an intentional honesty seam, not a hidden data source.

---

## 5. Historical corpus analysis (both teams, round timeline and drivers)

Artifacts: `scripts/economy-foundation/analyze_corpus.mjs` → gitignored
`eval/economy-foundation/corpus-analysis.json`. Corpus: 12 demos, 249 rounds,
498 team-rounds, 2,490 player-rounds (same demo ground truth as prior slice,
real ids/names never committed).

### Findings: both sides behave differently

| Metric (team-round) | CT | T |
| --- | ---: | ---: |
| Structural buy tags full / half / force / eco | 70.3% / 11.6% / 5.6% / 12.4% | 64.3% / 9.6% / 9.6% / 16.5% |
| Avg pre-buy / post-buy / spent / equip | $25,808 / $11,948 / $13,860 / $23,183 | $20,166 / $6,442 / $13,725 / $18,680 |
| Spend ratio mean / p10 / p50 / p90 | 0.60 / 0.20 / 0.60 / 1.00 | 0.70 / 0.20 / 0.80 / 1.00 |
| Save ratio (post/pre) mean / p50 | 0.40 / 0.40 | 0.30 / 0.20 |
| Win rate by actual tag (eco/force/half/full) | 32% / 29% / 41% / 61% | 34% / 29% / 42% / 54% |
| Avg survivors / primaries / armor / defusers / nades | 2.1 / 4.0 / 4.6 / 1.9 / 14.7 | 1.3 / 3.6 / 4.3 / 0 / 13.3 |

- **CT save/force pattern:** CT sit on much larger cash stacks on average and
  convert less of pre-buy into spend (60% vs T 70%; higher post-buy). CT buy
  tags show 70% full vs T 64%, with T more likely eco/force (26% vs 18%).
  CT carries defuse kits and higher equipment value.
- **T economy is tighter and more volatile:** T average pre/post are ~22%/46%
  lower than CT; T spends more of available cash (median 80%), has fewer
  survivors and no defuse-kit spend. T full-buy/force decisions respond more
  sharply to loss streaks and low cash.
- **Pistol/half/OT:** pistol rounds are 100% structural eco, exact $800×5
  pre-buy, spend ratio ~0.80–0.90, equip ~$4.2–4.6k; both teams reset
  identically. Late-half and OT rounds have much higher variance (OT half-start
  $12,500×5 = $62,500 pre-buy exact; 3-round OT blocks).
- **Loss-streak / score context:** on both sides, first loss after a half win
  or subsequent losses often produce full-buy responses (e.g., CT loss
  streak 1: full 62.5%, half 20.8%, average spent $18.1k; T streak 3+: full
  68–74%, force 17–32%). T loss streak 2 is a genuine save/eco pocket (eco
  27.3%, full 42.4%, avg pre $16.8k). Score state matters: tied/leading/trailing
  buckets show markedly different cash and force rates (see artifact).
- **Player decisions vs cash:** spend ratio declines with cash for high-cash
  players (pre >$12k: mean ~0.30–0.40; >$8k: ~0.4; pre $3.5–5.5k: ~0.7–0.8;
  <$2k: 0.5–1.0 with 27–42% eco tags). This **non-monotonic save behavior** is
  the primary driver of deterministic/linear spend-model bias at high cash
  (especially CT), and explains why calibrated particle/posterior or adaptive
  arm selection outperforms a pure mean-field model in late rounds.
- **Survivability and gear carry:** alive players retain their primary
  73–87% of the time by role/bucket and almost always keep armor (99–100%);
  surviving CT saves drive next-round pre-buy distributions. Dead players with
  primaries averaged 2.1 (CT) / 2.4 (T) per round, with ~0.7/1.1 teammate
  primary acquisitions per round — approximate handoff/drop proxy only (not
  exact item tracking; new purchases also count as gains).
- **Income recurrence:** exact rules reproduced 2,225/2,230 player-round
  transitions (99.8%; 5 known late-bomb-timing outliers, all -$50);
  late-spend occurs in 94/2,490 player-rounds (3.8%), mean $456, p90 $800,
  max $2,900 — a bounded noise term, not a dominant factor.
- **What this implies for estimation/forecasting:** model side/bucket/role,
  score/streak, current carry/survival and observed buy signals; do not
  extrapolate linear spend monotonically at high cash; use interval/calibrated
  priors; prefer direct scoreboard money/equipment when available; let arm
  choice adapt by context/evidence.

---

## 6. Adaptive policy calibration and causal simulation

`scripts/economy-foundation/calibrate_adaptive_policy.mjs` fits the committed
fixture from offline predictions/ground truth and simulates causal selection
per demo with leave-one-demo-out (LODO) priors, online updates, and a
neutral-start online learner. Report artifact:
`eval/economy-foundation/adaptive-simulation.json`.

Prediction evaluation (4 candidate arms, 498 team-rounds × 2 roles × 2 evidence
regimes = 7,968 arm-samples):

| Arm | pre MAE | post MAE | equip MAE | next MAE | tag acc |
| --- | ---: | ---: | ---: | ---: | ---: |
| generic-rules | 4644 | 4544 | 3915 | 4392 | 0.719 |
| enemy-economy-particle | 3087 | 3501 | 2648 | 3232 | 0.810 |
| enemy-economy-intervals | 3647 | 4074 | 3490 | 4771 | 0.741 |
| static-prior | 6013 | 6611 | 4513 | 6738 | 0.771 |

Causal simulation (same predictions, deterministic seeded selection):

| Simulation | pre MAE | post MAE | equip MAE | next MAE | tag acc |
| --- | ---: | ---: | ---: | ---: | ---: |
| fixed LODO priors | 3438 | 3691 | 3115 | 3621 | 0.760 |
| online adaptive (LODO start, feedback each step) | 3431 | 3692 | 3121 | 3619 | 0.762 |
| online from neutral (no priors, feedback each step) | 3741 | 4083 | 3385 | 4130 | 0.771 |

Interpretation / limitations:

- A single fixed arm is strongest on average in this corpus
  (`enemy-economy-particle`), but contextual selection beats `static-prior`,
  `rule-intervals` and `generic-rules` and improves slightly with online
  reward updates under the assumed full-feedback simulation. From-neutral
  learning narrows the gap as data accumulates but cannot match LODO priors in
  the first rounds. The gap to the best single arm confirms bandit
  exploration/context sparsity remains a tuning opportunity; treat the fixture
  as a bounded transparent prior, not a guarantee.
- Feedback realism: the simulation gives reward each round (upper bound for
  feedback-rich vision/scoreboard regimes). Live default GSI only exposes
  local player state and no enemy money, so engine online feedback is sparse
  unless observation batches supply trusted rows; the policy still benefits
  from calibrated priors and overlay when observations exist.
- The online overlay is tested with synthetic/observer `preBuyMoney`/`spent`
  observations; real live behavior adaptation needs scoreboard/vision or
  observer fields.

---

## 7. Offline evaluation of generic foundation and forecasts

New binary `economy-foundation-eval` rebuilds normalized observations from
`eval/enemy-economy/observables.jsonl` and evaluates **both teams** under
`public` and `killfeed` evidence regimes for all four candidate arms plus
next-round forecasts. Artifacts are gitignored under
`eval/economy-foundation/predictions/` and `reports/`.

Key results (498 team-rounds each; generated with 64 particles in debug for
speed; legacy eval slice used 512 particles for the legacy modes, so numbers
are directionally comparable, not bit-identical):

- **Public live-only regime (enemy side):** legacy particle pre/post/equip
  MAE $3821/$4295/$3075, next MAE $4020, coverage 78.9% pre; legacy intervals
  pre/post/equip $3647/$4074/$3490, coverage 100%; generic-rules
  $6424/$6999/$5498, next $6749 (deterministic mean-field struggles on
  high-cash CT saves; residual median correction added but linear spend model
  still over-spends at high cash); static prior $6013/$6611/$4513. Own-team
  generic-rules includes exact direct local observation and gets player post
  MAE 0 / exact local state, with team errors still dominated by unobserved
  teammates.
- **Killfeed regime (enemy side):** generic-rules improves to
  pre/post/equip/next MAE $2864/$3133/$3084/$3009 (beating legacy particle
  $3040/$3493/$2833/$3201 on pre/next/tag macro-F1 and close on equip),
  coverage 100% (wide conservative intervals); legacy particle retains lower
  equip MAE and per-player post $1023. Own-team killfeed generic-rules:
  pre/post/equip/next $2864/$2589/$2593/$2473, player post $807.
- **Forecasts (next-round pre-buy):** after fixing partial-roster scaling,
  observed-outcome scenario forecasts in public mode achieve ~$4019 (legacy
  particle enemy), ~$3176 (own), ~$5337–6749 (generic/own/enemy public) and
  ~$2473–3201 (killfeed), with explicit branch/assumption/unknown fields and
  half-start exact resets. This is a real causal next-round forecast layer,
  not just in-round state estimation.
- **Determinism/replay:** engine tests verify identical repeated estimates and
  forecasts for fixed state; integration tests verify `economy.estimate`,
  `economy.forecast`, `economy.observe` (normalized + vision batches), dedup,
  feedback updates, persistence of `observations.ndjson`/`adaptive_policy.json`
  and deterministic `session.replay` of foundation fields.

Reproduce:

```sh
# generic foundation predictions for both teams/roles, public + killfeed
./target/debug/economy-foundation-eval \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/economy-foundation/predictions \
  --modes public,killfeed --particles 64

# metrics with existing harness (per mode/arm/enemy or _own)
node scripts/enemy-economy/evaluate.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions eval/economy-foundation/predictions/public/enemy-economy-particle.jsonl \
  --out eval/economy-foundation/reports/public_enemy-economy-particle.report.json

# historical analysis (both teams) and adaptive policy calibration/simulation
node scripts/economy-foundation/analyze_corpus.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/economy-foundation/corpus-analysis.json
node scripts/economy-foundation/calibrate_adaptive_policy.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables.jsonl \
  --predictions-dir eval/economy-foundation/predictions \
  --modes public,killfeed \
  --out fixtures/economy-foundation/adaptive-2025.12.json \
  --report-out eval/economy-foundation/adaptive-simulation.json
```

---

## 8. Engine and protocol integration (additive)

- **Snapshot:** `EconomySnapshot` adds optional/skip-empty:
  `economyEstimates` (`Vec<EconomyEstimate>`, own+enemy teams),
  `economyForecasts` (`Vec<EconomyForecast>`),
  `economyObservations` (`ObservationSummary`),
  `economyAdaptive` (`AdaptivePolicySummary`), `behaviorOverlay`
  (`OnlineBehaviorOverlaySummary`). Existing `enemyEconomy` and all legacy
  fields are unchanged. Foundation cache is keyed by tracker/overrides/model +
  ledger revision + policy updates.
- **Session state:** `SessionRuntime` holds `ObservationLedger`,
  `AdaptivePolicy`, foundation cache and feedback dedup set. New sessions
  initialize the policy from the calibration overlay or embedded fixture.
- **Protocol methods (new):**
  - `economy.estimate` — `{sessionId?, subjects?, strategy?, options?}` returns
    generic estimates/evidence/assumptions/unknowns/versions. Subjects accept
    string shortcuts (`ownTeam`/`enemyTeam`/`localPlayer`) or tagged objects.
  - `economy.forecast` — `{sessionId?, subjects?, strategy?, estimateOptions?,
    options?}` returns causal scenario/expected forecasts.
  - `economy.observe` — `{sessionId?, batches?, visionBatches?}` validates,
    scores online bandit feedback, ingests/dedups observations, persists
    `observations.ndjson`, returns reports/summary and updated snapshot; emits
    `economy.observation` + `economy.snapshot`.
  - `economy.strategy` — registry descriptors, default ids, adaptive policy
    summary, overlay/observation summaries, selected arms.
- **Persistence/replay:** `observations.ndjson` and `adaptive_policy.json` live
  under the session dir; `session.replay` reloads them, rebuilds the ledger and
  foundation deterministically, and surfaces the same additive snapshot fields.
- **Features:** `hello.features` adds `economy-foundation`,
  `economy-forecast`, `economy-observations`, `economy-adaptive`.
- **Protocol fixture:** lazy-loaded/extended contract sample in
  `fixtures/protocol/slice5.jsonl` (validated in `--selftest` and tests).
- **Calibration overlay:** optional `adaptivePolicy` object in
  `<dataDir>/calibration.json` overlays `AdaptivePolicy`, validated and ruleset
  guarded like other overlays; defaults to embedded fixture.
- **DemoLab follow-up (not edited here):** mirror the new snapshot fields and
  protocol methods/events in DemoLab's fake engine/contract tests and Economy
  UI/pop-out when ready (own/enemy generic estimates, forecasts/scenarios,
  observations ingestion/vision replay, adaptive strategy/overlay summaries).
  Keep `enemyEconomy` consumers working unchanged.

---

## 9. Limitations, blockers and next steps

1. **Live Windows validation still deferred:** real CS2 GSI fields/timing
   (over money, win condition, bomb/spectate), scoreboard money visibility,
   and vision confidence remain unvalidated; all conclusions about live
   accuracy are conditional on those inputs.
2. **Generic deterministic baseline is a transparent fallback, not the best
   arm:** public evidence high-cash CT save behavior is nonlinear; the
   bandit/legacy particle arms are currently stronger in public contexts.
   Improving the deterministic model (piecewise/high-cash save prior or
   quantile-based expected spend) or making particle the default after
   calibration are future tuning choices.
3. **Contextual bandit gap:** LODO simulation still trails the best fixed arm
   by ~11% on pre MAE due to context sparsity/exploration and reward
   normalization; increasing context granularity, adding hysteresis/prior
   pseudo-count calibration, and evaluating against real feedback availability
   are next. Feedback in live default GSI is sparse for enemy state.
4. **Online behavior overlay** is only active when explicit pre-buy/spend
   observations are supplied; real live scoreboard/vision fields must be
   validated before relying on it. It currently adapts side/bucket/role
   ratios and equipment/tag distributions, not full per-context intent trees.
5. **Forecast horizon >1** is intentionally rejected until a calibrated
   multi-round recursion/continuation policy is validated; scenario
   probabilities for unobserved outcomes are explicit speculative defaults
   unless the caller supplies calibrated/observed scenarios.
6. **Roster/team-level splitting** for partial rosters and no-roster teams uses
   explicit equal-slot/team-average assumptions; player/equip estimates for
   anonymous teammates remain team-level and are marked unknown.
7. **Drop events** are not directly observable in the committed ground-truth
   snapshot format; historical handoff analysis is a proxy only. Exact
   planter/defuser identity remains latent unless supplied.
8. **DemoLab protocol mirror/UI** follow-up is pending (see §8).

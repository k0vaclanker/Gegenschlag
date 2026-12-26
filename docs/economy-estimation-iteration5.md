# Economy estimation/forecasting iteration 5: saved-session post-match smoothing integration, session evaluation and residual calibration findings

Status: **iteration 5 complete on branch `feature/economy-estimation-iteration5`**
(created from `origin/main` at `02a9b51`), 2026-12-27. This slice continues
[`economy-estimation-iteration4.md`](economy-estimation-iteration4.md) with:

1. **Saved-session/post-match smoothing seam** in the engine/protocol:
   new additive `session.smooth` method (and `session.replay`
   `postMatchSmoothing` summary) that derives deterministic smoothing inputs
   from persisted raw GSI payloads, derived completed rounds, normalized
   observation ledger batches, manual overrides and optional caller
   priors/observations, then runs the existing pure post-match smoother
   (`postMatch:true, causal:false`). Multi-half/OT side swaps are handled by
   reset-bounded segments (<=5 roster slots per segment; explicit anonymous
   `unknownSlot` padding); causal prefix priors, player-aware modes, unknown
   slots, evidence provenance and unknowns are exposed additively.
2. **Real engine-path evaluation** on the local 12-demo corpus: simulated
   persisted sessions (2 POVs, 498 target team-rounds per scenario) through
   `session.smooth`, covering prior-only static/causal-prefix, sparse/dense
   noisy scoreboard player-row ledger observations and sparse/dense noisy team
   snapshots, plus all-POV sensitivity and a real local demo `demo_to_gsi`
   stream replay. Also exercises per-player vs team-total tradeoff and
   documents residual coverage/calibration behaviour honestly.
3. **Committed protocol/session fixtures, contracts and tests**:
   `fixtures/protocol/slice6.jsonl`, synthetic saved session fixture
   `fixtures/sessions/slice6-session/`, new runtime/protocol/integration tests,
   contract snapshot/fixture/docs updates and reproducible scripts.

All real demo-derived sessions/predictions stay under gitignored `eval/`; the
committed session fixture is synthetic (no real IDs/names/raw demos). No
Windows/live CS2 validation or release/tag is claimed.

---

## 1. Saved-session smoothing implementation

### 1.1 Engine/protocol (`session.smooth`)

- New focused engine module
  `crates/gegenschlag-engine/src/smoothing_runtime.rs` borrows persisted
  session parts (`LiveTracker`, raw `payloads.ndjson` entries,
  `ManualOverrides`, observation batches/ledger, active `EconomyModel`) and:
  1. Resolves target `side` (`CT`/`T`) or `subject` (same subject schema as
     `economy.estimate`, resolved from persisted perspective); optional
     `rounds` list or `{from?,to?}` filters returned rounds while smoothing
     uses the full completed sequence within each reset segment.
  2. Splits completed recorded rounds at half/OT resets
     (`1,13,25,28,31,...`; CS2 side swaps and economy resets decouple
     segments). Each segment builds its own <=5 roster from raw GSI live
     player blocks, ledger roster/scoreboard/player rows, manual identities
     and caller player identities, runs the pure smoother independently, and
     merges results. `segments[]` reports segment bounds/roster/method;
     top-level `knownPlayers`/`unknownSlots` are segment maxima and
     `distinctKnownPlayers`/`roster` cover the union.
  3. Derives round facts (`RoundSchema`) from derived completed rounds merged
     with ledger `roundOutcome`/bomb/kill observations (preferred explicit
     reason/planter/defuser/planted/defused; recorded inferred reason/bomb
     fallback). Rules compute team/per-player income including win/loss
     bonus, objective/elimination reward, plant/defuse/T-defused/CT team-kill
     bonus and observed kill awards. Missing killfeed/T-death facts remain
     explicit unknowns with modeled `incomeSigma` rather than certainty.
  4. Derives post-buy observations from (in precedence order) caller
     `observations`, raw persisted GSI live player blocks, ledger scoreboard/
     player rows (post-buy moments; `round_end`/`over` money ignored), static
     session-level manual player/team money as a weak fallback, and optional
     caller team/player overrides. Default modeled sigmas are team `$450`,
     player `$250`, manual `$1000` (configurable; modeled measurement noise,
     not claims of observation accuracy). `useRawSnapshots`,
     `useLedgerObservations`, `includeManualObservations` toggle evidence
     classes independently.
  5. Uses calibrated static behavior bucket priors (`roundBucket` per side)
     for spend ratio mean/sigma; `playerMode` `auto|team|player` (`auto` uses
     player-aware smoother when a segment roster and per-player observations
     exist); known roster slots are padded to 5 with anonymous
     `unknownSlot:true` slots carrying residual team income and prior, while
     reported `unknownSlots` stays explicit. `playerAttribution`
     `observed|anonymous` controls income equalization.
  6. `causalPrior` `prefix` (default) computes causal pre-buy/post-buy/spent
     predictions from prefix-replayed tracker + ledger batches with round `< r`
     (strategy `generic-rules`, deterministic seedless options) and feeds them
     as Gaussian state priors plus spend-ratio prior; `none` disables
     automatic causal priors. Caller `priors[]` (round-scoped, explicit sigma
     required for supplied points) and `observations[]` override as
     `caller`/`prefix_rules+caller`. A mid-half sequence start without
     reset/prior falls back to a static bucket start prior with an explicit
     assumption.
  7. Runs `smooth_team_rounds` with `TeamSmoothingConfig` (grid/interval
     quantiles/interval calibration/player particle/trajectory/cap/seed) and
     returns deterministic `postMatch:true, causal:false, deterministic:true`
     response with `method`/`version`/`playerMode`/`exactPlayerCaps`, per-round
     `rounds` (`SmoothedTeamRound`), `inputs[]` (per-round income/basis,
     observations/provenance, priors, spend ratio), `roster`, `segments`,
     `selection`, `availableRounds`, `versions`, `evidence`, `assumptions`,
     `unknowns`. If segment methods differ, top-level method/version are
     explicit `mixed_segment_methods`/`mixed_segment_versions`.
- `session.replay` adds optional deterministic `postMatchSmoothing` compact
  summary (`available`, method/version/side/playerMode/exactPlayerCaps,
  roundCount, latestRound, versions, unknownCount; unavailable with reason
  when no completed rounds). `session.smooth` is read-only and can smooth
  historical sessions without an active live session.
- `SmoothedPlayerRound` adds additive `unknownSlot` (`false` for known
  players, `true` for anonymous padded slots). Core smoothing algorithms are
  unchanged; all existing `economy.smooth` stateless behavior remains
  compatible.

### 1.2 Exact / caller-supplied / unknown summary

| Fact | Source / handling |
| --- | --- |
| Half/OT reset pre-buy cash | Exact rules (`$800`/`$12,500` per player) |
| Round winner, bomb state, planted/defused, loss-bonus paid | Derived completed rounds + optional explicit ledger outcome (exact when observed/ledger supplied; inferred otherwise) |
| Income rules (win/loss/plant/defuse/T-defused/CT bonus/kill awards) | Exact versioned rules given observed outcome/kills/attribution; unobserved kill awards/T deaths are explicit unknowns with `incomeSigma` |
| Post-buy snapshots | Raw GSI direct live blocks, ledger scoreboard/player rows, optional manual weak fallback or caller observations; `observationSigma` is a modeled noise assumption (not measured accuracy) |
| Manual records | Manual player/team money is session-level (not round-scoped); used as weak fallback observation when direct observations absent, precedence per docs; cannot be exact per historical round |
| Causally fed priors | `prefix` uses generic-rules prefix replay up to prior rounds (public/prefix evidence below current round), not full particle causal inference; caller priors can override/extend |
| Roster / side swaps | Segment-local <=5 roster; unknowns padded explicitly as anonymous slots; missing players are not fabricated with IDs |
| Player/team caps | Exact per-player `$16k` and team `$80k` clamps applied; zero-width resets preserved by calibration |
| Unknown/unsupported | Live Windows/CS2 validation, hidden enemy purchases, unobserved kills/attribution, multi-segment shared-variance calibration and non-round-scoped manual semantics remain explicit limitations |

### 1.3 Determinism and fixtures

- Same saved session/model/params returns identical response JSON; repeated
  `session.smooth` and `session.replay` checks are covered by unit/runtime and
  integration tests.
- Committed synthetic fixtures:
  - `fixtures/sessions/slice6-session/` (`meta.json`, `payloads.ndjson`,
    `observations.ndjson`, `overrides.json`): 4 rounds (CT alice local raw
    snapshots, sparse ledger noisy scoreboard rows rounds 2/3, round-4 kill,
    synthetic player IDs/names only).
  - `fixtures/protocol/slice6.jsonl`: `session.smooth` request/response
    (round selection, player mode, segments/inputs/unknowns) plus
    `session.replay.postMatchSmoothing` shape.

---

## 2. Saved-session evaluation on local demos

### 2.1 Setup

Script `scripts/economy-foundation/evaluate_session_smoothing.mjs` builds
simulated persisted sessions from the local 12-demo observable corpus
(`eval/enemy-economy/observables.jsonl`; 2 POVs/demo = 24 sessions groups,
498 target team-rounds per scenario) and invokes the real release
`gegenschlag-engine` over NDJSON stdio:

- Persisted payloads: synthetic persisted GSI payloads from observable public
  round context/local player post-buy snapshots (live + over per round, with
  `map.round_wins` progression).
- Ledger observations: observable outcome + killfeed batches for every round
  (income/attribution like iteration-4 perfect simulated killfeed), plus
  synthetic noisy scoreboard money/equipment rows (all 10 players; player
  sigma `$250` + 4% gross ±`$600` outlier; deterministic seeds) for sparse
  (rounds divisible by 3) or dense (every round) scenarios.
- Team-snapshot scenarios disable raw/ledger post-buy rows and pass caller
  team observations built from the target side's observable sum (sigma `$450`
  + 4% ±`$1500` outlier), analogous to iteration-4 teamobs.
- Every scenario requests both sides (`CT`/`T`) with side-specific filtering
  to the corpus target `enemySide` per record; outputs are scored with
  `scripts/economy-foundation/evaluate_smoothing.mjs` against demo ground
  truth (`team` pre/post/spent/end and pooled per-player pre/post/spent/end).
- All scenarios use default `playerParticles=256, playerTrajectories=256`,
  calibrated smoothing interval fixture enabled, and `session.smooth` defaults
  (auto player mode, observed attribution, prefix causal prior unless noted).

Scenarios:

| Scenario | Observations | Prior |
| --- | --- | --- |
| `prior_only_static` | none | static behavior bucket |
| `prior_only_prefix` | none | causal prefix (generic-rules) |
| `sparse_ledger_none` / `sparse_ledger_prefix` | sparse noisy row ledger (every 3rd round) | static / causal prefix |
| `dense_ledger_none` / `dense_ledger_prefix` | dense noisy row ledger (every round) | static / causal prefix |
| `sparse_team_prefix` / `dense_team_prefix` | sparse/dense noisy team snapshot (caller) | causal prefix |

### 2.2 Team metrics (498 target team-rounds each; MAE / coverage / mean width; bias in report)

| Scenario | Team pre | Team post | Team spent | Team end |
| --- | --- | --- | --- | --- |
| `prior_only_static` | 5718 / 0.827 / $15,512 | 6596 / 0.801 / $17,662 | 5752 / 0.801 / $18,898 | 6617 / 0.801 / $17,670 |
| `prior_only_prefix` | 3676 / 0.990 / $17,897 | 4376 / 0.990 / $20,619 | 4167 / 0.966 / $23,229 | 4382 / 0.990 / $20,721 |
| `sparse_ledger_none` | 3570 / 0.729 / $7,898 | 3820 / 0.743 / $9,337 | 5432 / 0.655 / $13,910 | 3852 / 0.731 / $9,359 |
| `sparse_ledger_prefix` | 2714 / 0.576 / $6,163 | 2888 / 0.566 / $7,204 | 4149 / 0.538 / $10,412 | 2921 / 0.568 / $7,194 |
| `dense_ledger_none` | 583 / 0.849 / $2,029 | 621 / 0.763 / $2,003 | 898 / 0.811 / $3,404 | 666 / 0.785 / $2,022 |
| `dense_ledger_prefix` | 578 / 0.691 / $1,519 | 603 / 0.590 / $1,531 | 861 / 0.713 / $2,528 | 652 / 0.639 / $1,593 |
| `sparse_team_prefix` | 2394 / 0.942 / $10,026 | 2557 / 0.928 / $11,588 | 3816 / 0.974 / $18,011 | 2577 / 0.928 / $11,854 |
| `dense_team_prefix` | 379 / 0.833 / $1,169 | 367 / 0.817 / $1,135 | 572 / 0.855 / $1,948 | 432 / 0.797 / $1,262 |

Per-player metrics for player-mode ledger scenarios (pooled 2,480 player-rounds
per target; MAE / coverage / mean width; exact cap violations 0 everywhere):

| Scenario | Player pre | Player post | Player spent | Player end |
| --- | --- | --- | --- | --- |
| `sparse_ledger_none` | 839 / 0.808 / $2,450 | 898 / 0.767 / $2,413 | 1269 / 0.761 / $3,804 | 902 / 0.762 / $2,478 |
| `sparse_ledger_prefix` | 709 / 0.854 / $2,628 | 762 / 0.809 / $2,706 | 1066 / 0.910 / $4,249 | 765 / 0.807 / $2,689 |
| `dense_ledger_none` | 180 / 0.791 / $617 | 196 / 0.777 / $676 | 280 / 0.788 / $1,029 | 205 / 0.773 / $693 |
| `dense_ledger_prefix` | 180 / 0.776 / $654 | 194 / 0.750 / $728 | 273 / 0.855 / $1,140 | 203 / 0.749 / $731 |

Per-demo spread (team pre MAE range across 12 demos): prior static
4467–7010; sparse ledger prefix 2387–3093; dense ledger prefix 467–661;
dense team prefix 283–485; sparse team prefix 2112–2849. No team/player cap
violations occurred (`capViol=0` in every scenario).

### 2.3 Causal vs post-match and tradeoffs

- **Causal prior feeding:** `prior_only_prefix` vs static prior-only lowers
  post-match team pre MAE by ~36% (5718→3676), post MAE 6596→4376 and spent
  5752→4167, but with wide intervals (coverage ~0.97–0.99). Adding causal
  prefix priors to sparse row-ledger observations cuts team MAE 3570→2714
  pre, 3820→2888 post, 5432→4149 spent (~24–28%); dense row-ledger improves
  only ~1–4% (583→578 pre, 621→603 post, 898→861 spent) because current-round
  snapshots dominate. Prefix priors are generic-rules prefixes (not the
  iteration-4 particle causal predictions); sparse team snapshot MAE 2394
  is correspondingly higher than iteration-4's particle-prior teamobs result
  (2027) while matching the same direction.
- **Post-match vs causal-only:** dense/sparse observation scenarios sharply
  improve MAE over prior-only causal/static baselines (e.g. pre MAE
  3676→578 dense ledger, →2714 sparse ledger, →379 dense team), confirming
  post-match smoothing adds substantial information from future/current
  snapshots. Static prior-only engine results (5718/6596/5752) closely match
  iteration-4 offline team prior-only (5719/6597/5751), validating that the
  saved-session path reproduces the pure smoother and calibration.
- **Per-player vs team-total tradeoff:** dense team snapshot gives best team
  totals (pre/post/spent MAE 379/367/572, coverage 0.83/0.82/0.86) but no
  per-player breakdown; dense per-player row ledger gives player bands
  (180/194/273 MAE, coverage 0.75–0.86) at the cost of worse team aggregate
  (578/603/861). Sparse mirrors this (team snapshot 2394/2557 vs player rows
  2714/2888; player bands 709/762). Product presentation should show both
  granularity choices and their tradeoff instead of implying one dominates.
- **Coverage / calibration residual slices:** player-mode factored smoothing
  team aggregates remain under-covered on sparse/dense noisy rows
  (0.54–0.73) even after `smoothing-interval-conformal-2025.12.2`, while
  player bands (0.75–0.91) and team-grid team-snapshot scenarios
  (0.80–0.97) are closer to nominal. Applying `state_prior` prefix priors
  lowers team-aggregate coverage further (sparse 0.729→0.576, dense
  0.849→0.691) even as MAE improves. Root cause is the documented factored
  approximation: per-player independent DPs ignore shared team spend/income
  correlation and the existing calibration fixture was fitted on
  particle-prior scenarios, not generic-rules prefix priors. We did not
  silently refit the fixture; shared-variance factored DP and/or refitting
  calibration with new session-prior distributions remain follow-up work.
  Team-mode/team-snapshot intervals are wide (e.g. sparse team coverage
  0.94–0.97) because uncertainty is dominated by unobserved purchases.
- **All-POV sensitivity:** regenerating observables with `--povs all`
  (2,490 target records across 10 POVs per demo) and evaluating
  `sparse_ledger_prefix` gives team pre MAE 2728 / coverage 0.561 vs pooled
  2-POV 2714 / 0.576, player pre MAE 710 / coverage 0.846 vs 709 / 0.854
  (~0.1–0.5% MAE difference). Target-side scenarios have no POV leakage by
  construction (raw local snapshots are disabled and ledger observations are
  shared); real-stream validation below shows local POV raw blocks do affect
  local-side segments (known players/unknown slots) when enabled.
- **Engine session alignment/late events:** completed rounds are keyed by
  round; late/extra payloads after `over` do not create duplicate recorded
  rounds; ledger outcome/kills are merged per round; explicit ledger outcome
  reason refines raw GSI's winner/bomb-only inference (notably timeout-zero
  and elimination/objective reward). Raw post-buy snapshots use the first
  live observation per round/player. Remaining alignment limits: GSI/ledger
  round scoping depends on payload/batch round numbers (late events tagged
  with the next round follow that tag), session-level manual overrides are
  not historical-round scoped, and raw GSI alone cannot distinguish
  timeout-zero/elimination without killfeed/outcome evidence (explicit
  unknowns/uncertainty).

---

## 3. Real local demo stream replay validation

Using the local read-only demo
`/home/k0valik/projects/demo_lab/demos/g2-vs-ninjas-in-pyjamas-m1-nuke.dem`
via `scripts/demo-gsi/demo_to_gsi.mjs` (POV `huNter-`, interval 2s) produced a
1,283-payload stream with 23 recorded rounds (`eval/demo-gsi/streams/nuke_huNter.jsonl`,
gitignored). `scripts/economy-foundation/validate_real_session_smooth.py`
spawned the release engine, POSTed the stream to the loopback listener, and
called `session.smooth`/`session.replay`:

- All requests succeeded and repeated `session.smooth` results were identical
  (`repeatDeterministic:true`), as was repeated `session.replay`.
- Default subject resolved to final local side `T`: 2 segments —
  rounds 1–12 team-grid mode (`knownPlayers:0`, `unknownSlots:5` in that half
  because the local POV only had local/spectated raw blocks on the other
  side), rounds 13–23 player-factored mode (`knownPlayers:5`,
  `unknownSlots:0`) using the local/spectated GSI player blocks. Explicit
  `side CT` mirrors this (first-half player mode 5 known, second-half team
  mode 5 unknown slots); `distinctKnownPlayers`=5 and top-level
  `method`/`version` are `mixed_segment_methods`/`mixed_segment_versions`.
- `session.replay.postMatchSmoothing` was available, deterministic, and
  summarized the same 23-round smoothing. Evidence sources were
  `raw_gsi`/`raw_gsi:first_live` with causal prefix priors from prefix replay;
  no enemy allplayers/killfeed was present, so unknowns explicitly noted
  missing kill awards/deaths. No live/windows claim is made.

---

## 4. Contract, fixtures, tests and DemoLab follow-ups

- `contracts/demolab-contract.json`: adds feature `economy-smoothing`, method
  `session.smooth`, fixture `slice6.jsonl`, doc `economy-estimation-iteration5.md`.
- `docs/protocol.md`: documents `session.smooth` params/options/precedence/
  segments/errors/response, `session.replay.postMatchSmoothing`,
  `unknownSlot`, and the additive slice-6 change note.
- `fixtures/protocol/slice6.jsonl` validated by
  `protocol::validate_protocol_fixture_slice6` in `--selftest`/tests;
  `fixtures/sessions/slice6-session/` used by runtime/integration tests
  (determinism, selection, prior-only/team/caller/manual/partial roster,
  invalid requests, half-time roster swaps, replay summary).
- Expected green: `cargo fmt --all -- --check`,
  `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`,
  `python3 scripts/check_contracts.py`.
- DemoLab mirror/UI follow-up (not edited here): add a mirror of
  `session.smooth` and `postMatchSmoothing` summary in the fake-engine/UI,
  surface per-segment roster/unknown-slot and team-vs-player granularity
  tradeoff, show provenance/unknowns/versions, and offer a "post-match
  smoothing" replay view alongside causal estimates; avoid presenting
  post-match bands as live/causal values.

Offline reproduction (all outputs under gitignored `eval/`):

```sh
# ground truth + observables (if not already present)
node scripts/enemy-economy/extract_ground_truth.mjs \
  --demos-dir /home/k0valik/projects/demo_lab/demos \
  --out-dir eval/enemy-economy/ground-truth
node scripts/enemy-economy/extract_observables.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/enemy-economy/observables.jsonl

# release engine (used by session evaluation/real-session validator)
cargo build --locked --release -p gegenschlag-engine --bin gegenschlag-engine

# simulated saved-session smoothing evaluation (8 scenarios x 498 team-rounds)
node scripts/economy-foundation/evaluate_session_smoothing.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables.jsonl \
  --sessions-dir eval/economy-foundation/iter5_sessions \
  --out-dir eval/economy-foundation/iter5_session_predictions \
  --engine target/release/gegenschlag-engine
node scripts/economy-foundation/evaluate_smoothing.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter5_session_predictions \
  --out eval/economy-foundation/iter5_session_smoothing_report.json

# all-POV sensitivity subset
node scripts/enemy-economy/extract_observables.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/enemy-economy/observables_allpov.jsonl --povs all
node scripts/economy-foundation/evaluate_session_smoothing.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --observables eval/enemy-economy/observables_allpov.jsonl \
  --sessions-dir eval/economy-foundation/iter5_sessions_allpov \
  --out-dir eval/economy-foundation/iter5_predictions_allpov \
  --engine target/release/gegenschlag-engine --scenarios sparse_ledger_prefix
node scripts/economy-foundation/evaluate_smoothing.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions-dir eval/economy-foundation/iter5_predictions_allpov \
  --out eval/economy-foundation/iter5_allpov_smoothing_report.json

# real local demo session validation
node scripts/demo-gsi/demo_to_gsi.mjs \
  --demo /home/k0valik/projects/demo_lab/demos/g2-vs-ninjas-in-pyjamas-m1-nuke.dem \
  --pov huNter- --interval-seconds 2 \
  --out eval/demo-gsi/streams/nuke_huNter.jsonl \
  --summary eval/demo-gsi/streams/nuke_huNter.summary.json
python3 scripts/economy-foundation/validate_real_session_smooth.py \
  --stream eval/demo-gsi/streams/nuke_huNter.jsonl \
  --engine target/release/gegenschlag-engine \
  --out eval/economy-foundation/real_demo_session_smooth_report.json
```

---

## 5. Limitations, blockers and remaining work

- **Live Windows/CS2 validation** still deferred (no live capture/login/recording
  validation claimed; evaluation is offline/static-first per ADR-0017).
- **Factored player-mode team aggregate coverage** remains under-covered on
  sparse/dense noisy scoreboard rows and prefix priors lower it further;
  shared team variance/correlation modeling in factored DP and/or
  session-prior-aware calibration refit are the next algorithmic steps.
- **Generic-rules prefix prior** is a transparent causal prior but weaker than
  iteration-4 particle causal predictions for sparse cases; upgrading prefix
  prior generation to configurable causal particle/foundation forecasts (while
  preserving deterministic replay) is follow-up.
- **Noise/observation source scope:** saved-session HUD/vision scoreboard rows
  are simulated from demo observables; real OCR/GSI timing/noise validation
  remains future work. Raw GSI-only sessions lack killfeed/T deaths/verifier
  attribution and explicitly surface unknowns; manual overrides are
  session-level not round-scoped.
- **Team-grid vs player-grid presentation:** keep both granularities visible
  for decisions; team-grid is more accurate for team totals when team
  snapshots exist, player-grid provides per-player bands from per-player rows.
- **Dev/UI follow-up:** DemoLab mirror/UI/companion integration is not edited
  in this repo; the engine seam, fixtures and summaries are ready for it.

# Enemy-economy research handoff (slice: GGSC_TestTool fixtures, demo→GSI, offline harness)

> Continuation (second agent, 2026-12-26): the implemented/evaluated estimator,
> calibration, method comparison, engine integration and updated metrics are
> documented in [`enemy-economy-estimation.md`](enemy-economy-estimation.md).
> This handoff remains the point-in-time record of the first research slice.

Status: **research slice complete on branch `feature/enemy-economy-research`
(base `ab82ff3` on `main`), 2026-12-25/26.** This document is the handoff to
the second agent who will implement the enemy-team money/budget estimator in
Gegenschlag's runtime and evaluate it with the harness built here. No merge to
`main` was performed by the first agent.

Scope covered by this slice:

1. Mined/anonymized recorded GSI fixtures from `k0valik/GGSC_TestTool` and
   catalogued their coverage/quirks.
2. Hardened sidecar ingestion/derivation/persistence additively against those
   real payload shapes (BOM, `xpoverload`, `activity`, `observer_slot`,
   `previously`/`added` section-removal events, spectated-player snapshot,
   stale winner/bomb clearing across delta round rollovers) with tests.
3. Built a reproducible demo → synthetic **live-player** GSI JSONL generator,
   parser/round-trip validation, real-engine listener→store→derivation→replay
   validation, and schema/coverage comparison against recorded fixtures.
4. Built offline demo ground-truth extraction, observable-evidence extraction,
   a reusable metrics harness, mathematical/algorithmic analysis and pilot
   model probes for enemy-team economy estimation.
5. Documented everything here + `scripts/demo-gsi/README.md` and
   `scripts/enemy-economy/README.md`.

Local generated/eval artifacts live under gitignored `eval/` (real demos and
demo-derived payloads contain real player names/SteamIDs and must not be
committed). Scripts, fixtures, tests and this doc are committed.

---

## 1. `GGSC_TestTool` mining (`fixtures/gsi/recorded-ggsc-testtool/`)

- Source: <https://github.com/k0valik/GGSC_TestTool> (MIT), commit
  `725dbeb2983f5f37e5715563ac8e907b0cd88cb9`, directory `gsi_integration/`.
- Local clone (gitignored): `prior-art/GGSC_TestTool`; **no C# code/assets/
  models/tests copied**.
- Content mined: 17 passive snapshots (`GSI_20250820_*.json`, 2025-08-20,
  CS2 provider appid 730 version 14096, casual/warmup on de_dust2/de_mirage,
  single playing user's old cfg `provider,map,round,player_*` with no auth)
  plus hand-edited/annotated test examples (`.bak`, `god_gsi`, `over_winner`,
  `example_live`, `phase_round_live_freezetime`, commented/invalid sketches).
- Committed: 12 representative recorded passive payloads (`rec-*`), 6 compact
  curated valid-JSON examples (`curated-*`), `README.md`, `manifest.json`
  (original filename/SHA-256/byte size/BOM flag + anonymized SHA-256 +
  structural summary; catalog of all 39 examined files including invalid/
  skipped ones), and builder `scripts/fixtures/build_ggsc_testtool_fixtures.py`.
- **Anonymization:** real IDs/names are absent from the repo. Role/encounter
  order mapping: provider/local `76561198000000001` / `local_player`;
  spectated other `...0002` / `spectated_player`; further players `player_3`,
  `player_4`; UTF-8 BOM stripped; `_comment` keys removed; reformatted JSON.

### What the recorded fixtures actually contain

- Top-level unions: `provider`, `map`, `round`, `player`, `previously`,
  `added` (some payloads omit `map`/`round`/`player` or have partial blocks).
- `map`: `mode` (casual), `name` (de_dust2/de_mirage), `phase` (live/warmup),
  `round` (0/8/9), `team_ct`/`team_t` (`score`, `consecutive_round_losses`,
  `timeouts_remaining`, `matches_won_this_series`),
  `num_matches_to_win_series`. **No `round_wins`**, no team money, no
  spectators/souvenirs.
- `round`: `phase` (`freezetime/live/over`), `win_team` (only at over),
  `bomb` (`planted` only in curated hand-edited files; **no raw recorded
  passive payload captured plant/defuse/explode**).
- `player`: `steamid`, `name`, `xpoverload`, `observer_slot` (1..18 casual),
  `team`, `activity` (`playing`/`menu`), `match_stats`, `state` (`health`,
  `armor`, `helmet`, optional `defusekit`, `flashed/smoked/burning`, `money`,
  `round_kills`, `round_killhs`, `equip_value`; no `round_totaldmg`),
  `weapons` (`weapon_0..5`, `name`, `paintkit`, `type`, `state`, ammo fields;
  `weapon_taser` can omit `type`). Observed weapon names include knife/knife_t,
  glock, usp_silencer, ak47, awp, deagle, taser, smoke/flash/molotov.
- **No `allplayers`, `auth`, `phase_countdowns`, root `bomb`, `allgrenades`,
  `position`/`forward`, `tournamentdraft`** in any recorded payload.
- **No observer/GOTV capture.** The only spectating evidence is
  `player.steamid != provider.steamid` (`rec-01`, `curated-04`): the `player`
  block shows one spectated player (in `rec-01` a CT player while provider is
  the local account), and `previously` holds prior state.
- **Delta semantics:** absent nested keys/fields mean unchanged, not removed;
  `previously` carries old values and `true` for removed top-level sections
  (`rec-06` removes map/round; `rec-12` removes map); `added` marks new fields
  (`weapon_4: true`, `round.bomb: true`, weapon ammo subkeys). `rec-03` omits
  the whole `weapons` map while `previously.player.weapons` holds old states.
- Menu/leaving edge (`rec-05`, `rec-06`, `rec-12`): `player.activity=menu`,
  partial payloads with stale/zeroed local state (health 0, money 0, weapons
  {}), map/round disappearing.
- Numeric values are JSON numbers (unlike the older string-number synthetic
  fixtures); originals had UTF-8 BOM; `xpoverload` is the real key.
- Invalid source files (catalogued, skipped): commented JS-style JSON
  (`GSI_payload_live_bombplanted.json`, `commented_GSI_payload*.json`,
  `authorative_gsi.json`, `over_winner.txt.bak`,
  `phase_round_live_freezetime.txt.bak`, `live_bombplanted..json`).

---

## 2. Sidecar ingestion/persistence hardening (additive, tests green)

Implemented in `crates/gegenschlag-gsi` and `crates/gegenschlag-engine`:

- **BOM tolerance:** `GameState::from_slice`/`from_str` and engine
  `process_payload` strip a leading UTF-8 BOM (real dotnet-logged files had
  one; portable defensive parsing).
- **`xpoverload`:** `Player.xp_overload_level` now deserializes from
  `xpoverload` (alias `xp_overload_level`).
- **Activity/observer slot:** `PlayerObservation` tracks `activity` and
  `observer_slot`; `player.activity` changes emit a `player.activity`
  transition event; snapshot `localPlayer` gains optional additive
  `activity` (`TrackedValue`, with assumption when `menu`) and `observerSlot`.
- **Spectated player separate from local:** new
  `LiveTracker.spectated_observation`; while `player.steamid !=
  provider.steamid` local state keeps last directly observed local values and
  the spectated block is tracked separately. Snapshot `localPlayer.spectated`
  (`SpectatedPlayerSnapshot`: steamId/name/side/activity/observerSlot/alive/
  health/armor/helmet/defuseKit/money/equipmentValue/roundKills/headshotKills/
  matchStats/weapons) is populated while watching; never merged into local
  facts (spectated player may be teammate or enemy).
- **Removed-section events:** when a delta payload has
  `previously.<section> == true` and the section is absent, emits
  `map.removed`/`round.removed`/`player.removed`/`provider.removed`
  (deterministic in `events.ndjson` and replay).
- **Stale transient state fixed:** new round number or over→freezetime/live
  transition clears `round_winner`/`bomb_state`/planted/defused before
  applying present fields, so delta payloads omitting `win_team`/`bomb` do not
  leak the previous round's winner/bomb into the next round.
- **Delta `allplayers`:** absent block preserves previous observations; empty
  object clears; partial entries merge field-presence-aware instead of
  replacing the map.
- **Raw persistence already preserved everything:** `payloads.ndjson` keeps
  `previously`/`added`/`xpoverload` verbatim (auth stripped); replay frames
  now add optional `localActivity`, `localObserverSlot`,
  `spectatedSteamId`, `spectatedName`, `spectatedMoney`,
  `spectatedEquipmentValue`.
- **Tests added:** `gegenschlag-gsi` model tests parse all 18 recorded
  fixtures (also BOM-prefixed) and assert quirk field mapping; engine derive
  unit test walks `rec-01..06 + rec-12` asserting spectating switch,
  delta-preserved weapons, observer slot, menu activity, removal events,
  sticky state; snapshot test asserts activity/spectated/observerSlot; engine
  binary integration test posts the recorded sequence over HTTP (no-auth),
  inspects raw store fields and deterministic replay frames/events.
- `docs/protocol.md` additive protocol log updated. No existing methods/fields
  removed; `cargo fmt`/clippy/tests to be re-run before push (see §8).

---

## 3. Demo → synthetic live-player GSI reconstruction (`scripts/demo-gsi/`)

- `demo_lib.mjs` — shared DemoLab parser loading/timeline extraction (uses
  `<demolab>/src/lib/parser.js`, default sibling `../demo_lab`, `--demolab`,
  `DEMOLAB_DIR`), round/kill/bomb/roster/tick rows, validated loss-bonus/scores
  progression, GSI weapon name/type mapping.
- `demo_to_gsi.mjs` — deterministic JSONL stream for one demo + POV:
  `--demo`, `--pov <steamid|name>`, `--out`, `--summary`,
  `--spectate teammate|none`, `--interval-seconds` (default 1),
  `--tickrate` (default 64), `--base-timestamp`, `--no-gameover`,
  `--no-round-wins`. Default live-player sections only: `provider`, `map`
  (incl. `map.round_wins` because Gegenschlag's default cfg requests
  `map_round_wins`), `round`, `player` (`player_id/state/match_stats/weapons`).
  **No enemy/allplayers/positions/root-bomb/auth data is injected.** When the
  POV is dead and `--spectate teammate`, `player` switches to an alive teammate
  with `spectarget` (provider.steamid stays local), matching recorded real
  spectating semantics.
- `validate_engine_roundtrip.py` — spawns real `gegenschlag-engine`
  (`--stdio --no-auth --port 0 --data-dir tmp`), POSTs payloads in chunks of
  128 (< 256 listener queue) to avoid drops, waits for `payloadCount`, calls
  `session.list`/`session.replay`, checks frame/round/event counts,
  deterministic repeat replay, warnings, spectating frames, ledger
  reconciliation stats.
- `compare_coverage.py` — recursive schema/field/type/enum-value coverage
  comparison between recorded fixtures and generated streams.
- GSI validation helper: `crates/gegenschlag-gsi/examples/validate_jsonl.rs`
  parses each line with `GameState`, verifies serialize→parse round-trip, and
  prints sections/phases/bomb states/weapons/fields/errors.

### Validation results

10 streams over 5 demos (de_nuke, de_mirage, de_inferno, de_cache including a
28-round OT de_dust2), 2 POVs each (one initial CT, one initial T) + variants
`--spectate none` and `--no-round-wins`:

- `validate_jsonl`: 100% parsed + round-tripped (e.g. 2,264 / 1,482 / 2,355 /
  2,118 / 2,930 payloads per stream; 0 errors).
- Engine round-trip: all frames persisted, all rounds recorded (15/21/23/28),
  deterministic replay true, 0 skipped/warnings, spectating frame counts match
  reconstruction; `--spectate none` had 0 spectating frames; `--no-round-wins`
  still recorded all rounds from over payloads.
- Coverage delta vs 18 recorded/curated fixtures across 26,826 generated
  payloads: recorded paths 87, generated 54, common 50, no type diffs on common
  paths. **Only in generated:** `map.round_wins`, `map.round_wins.*`,
  `player.spectarget`, `player.state.round_totaldmg`. **Only in recorded:**
  `previously.*`, `added.*`, `player.xpoverload` (we emit full snapshots per
  tick and omit progression xp; sidecar now handles delta payloads too).
  Recorded top-level sections include `previously`/`added`; generated always
  has `provider/map/round/player` (recorded has missing sections in
  menu/warmup/minimal files).

### Feasibility and gaps (important for estimator design)

- Live GSI gives **the local player's full state**, map/round/phase/team
  scores/loss streak (`consecutive_round_losses`), and `round.bomb`
  (planted/defused/exploded) — **not enemy money/loadout/positions**, not
  enemy roster unless observer/allplayers sections are enabled, not killfeed,
  not planter/defuser identity, not T death count, not elimination-vs-timeout
  `win_condition`, not kill awards. Spectating `player` block may reveal one
  other player's state (could be teammate or enemy); our generator only
  spectates teammates.
- Demo round income at `endTick` already includes round-end awards; our over
  payloads carry that post-income money. Gegenschlag's current ledger records
  `local_money_at_over` from the over payload and computes
  `observedMoneyDelta = next_first_payload_money - at_over_money`, so with
  post-income over payloads the observed delta is often 0 and reconciliation
  shows a negative residual equal to round income (observed on all roundtripped
  streams: 12–21 nonzero reconciliations per stream). Real CS2 over-payload
  money timing is still unvalidated; either use last live payload money as
  pre-income base or model over-payload timing explicitly. This does **not**
  affect round winner/loss-bonus recording, which matched all rounds.
- Synthetic stream limitations: full snapshots (no sparse delta `previously`/
  `added`), `activity` always `playing`, synthetic ammo/mvps/score, no
  menu/scoreboard state, `round_wins` included due default cfg (old recorded
  cfg omitted), all `map` values competitive/`de_*` from demos, no `auth`.

Commands and full details: [`scripts/demo-gsi/README.md`](../scripts/demo-gsi/README.md).

---

## 4. Enemy-team money/budget estimation research

### 4.1 Problem definition

For the enemy side (opposite the local POV team) predict, per round, before
the round's hidden purchases are revealed:

- freeze-end team money aggregates: `pre_buy_money` (sum of players' cash
  before buys = `balance + cash_spent_this_round` at freeze end),
  `post_buy_money` (sum remaining cash after buys), `spent` (sum
  `cash_spent_this_round` at freeze end), `equip_value` (sum
  `current_equip_value` at freeze end), optionally `next_pre_buy_money`
  (forecast after observing the round outcome/events);
- team buy-tag distribution/label (`full/half/force/eco` structural actual
  loadout; affordability ≠ intent);
- per-player money/equipment/buy-tag estimates when roster/identities known;
- intervals, confidence, provenance, explicit unknowns and manual overrides.

Ground truth and definitions are in `scripts/enemy-economy/README.md` and
`eval/enemy-economy/ground-truth/` (gitignored).

### 4.2 Evidence available at runtime (observables)

| Evidence | What can be learned | Availability / caveats |
| --- | --- | --- |
| GSI map/round/phase/scores | round number, half/OT boundaries, team scores, `consecutive_round_losses` | high confidence, exact; loss bonus state derives from winner history (validated rules); half-start resets |
| GSI local player state | own money/equipment/weapons/health/kit, own buy intent | exact for local; does not reveal enemies; can seed team affordability but not enemy cash |
| GSI `round.bomb` | planted/defused/exploded timing, objective win ($3,500 vs $3,250), T-defused +$600 | no planter/defuser identity, no T death count, no timeout/elimination reason |
| GSI `player` spectated block | one other player's state if local dead/spectating | may be teammate or enemy depending camera; `player.steamid != provider.steamid`; sidecar now captures it separately (`localPlayer.spectated`) |
| OCR killfeed | kills/uniqueness: attacker/victim/assists/weapon/HS/teamkill, death timings, T deaths for CT $50/death, per-player kill awards ($300/$600/$900/$100/$1500 types), weapon-class constraints on killer loadout, survival/death for gear carry | perfect-killfeed simulation in observables; real OCR has identity/confidence/assist/icon errors, per-frame latency/occlusion; needs identity resolver + roster |
| Scoreboard capture (TAB) | enemy roster names/sides, kills/deaths/assists/HS%/DMG; **money/equipment visibility in real CS2 is unvalidated** (likely mode/observer dependent) | `scoreboardKdaFreeze`/`scoreboardMoneyFreeze` in observables; partial/occluded rows, OCR errors; snapshot timing (freeze/end) matters |
| GSI observer/allplayers (optional cfg) | all players' state incl. money/equip/weapons if enabled/allowed | not default live-player; observer/GOTV only; high traffic; out of default scope |
| Manual overrides | user-entered enemy money/equip/buy-tag/roster/weapon estimates | first-class provenance `manual`, conflicts surfaced, never overwritten by inferred; use when evidence missing |

Evidence not available from default live GSI: enemy positions, enemy
purchases/drops at buy time, enemy intent/strategy, enemy team total money
directly, hidden late buys (purchases after freeze end are rare ~3.8% of
player-rounds in corpus, mean $17/player-round but up to ~$700), exact
manual/auto drops.

### 4.3 Deterministic rules and exact quantities (validated ruleset `cs2-2025.12`)

From `docs/rules.md` / `rules.rs`, all exact on the demo corpus:

- Half/OT resets: rounds 1/13 start $800; rounds 25/28/31… start $12,500;
  all players reset cash/loadout at half start.
- Round end income per winning player: objective $3,500 (bomb exploded or
  defused), otherwise $3,250; defuser +$300; planter +$300.
- Loss bonus per losing player: ladder `[1400,1900,2400,2900,3400]` with
  state `(last_paid, consecutive_wins)` per side reset per half:
  - first loss of half (`half_start`) = $1,900 (pistol-loss override);
  - no prior loss since reset = $1,400;
  - lost after wins = `max(1400, last_paid - 500 * consecutive_wins)`;
  - consecutive losses = `min(3400, last_paid + 500)`.
- T planted + CT defused: every T player +$600 on top of loss bonus.
- T timeout with no plant: alive T players get $0 round-end income (kill
  awards retained); dead T players still get loss bonus.
- CT teamwide bonus: each CT player +$50 for every unique T player death in
  the round (any cause; win or lose).
- Kill awards credited immediately: pistol/rifle/LMG/grenade $300; SMG $600;
  P90 $300; shotgun $900; XM1014 $300; AWP/Zeus `$100`; knife $1,500; teamkill
  -$300; world/`planted_c4` $0.
- Money cap: $16,000 per player.

Cash recurrence per player `i`, round `r`:

```
pre_{i,r}      = end_{i,r-1}                        (or start money at half start)
post_{i,r}     = pre_{i,r} - spend_{i,r},  0 <= spend_{i,r} <= pre_{i,r}
end_{i,r}      = min(16000, post_{i,r} + kill_awards_{i,r} + plant_bonus_{i,r}
                    + round_end_income_{i,r} + late_adjustments_{i,r})
```

where `round_end_income` = win/loss + defuser/planter + T-defused + CT team
bonus (see rules); `spend` is the hidden freeze-time purchase; `late_adjustments`
are rare post-freeze buys (measured mean $17, nonzero 3.8% of player-rounds).

**What is exactly inferable live:**
- Loss-bonus state/payments per side from public winners/loss streaks →
  exact next loss bonus for either side.
- Win reward amount if objective (bomb flags/winner) vs elimination/time.
- T-defused +$600 if planted+defused (both public flags).
- With perfect killfeed: every kill award, teamkill penalty, unique T death
  count (CT bonus), death/survival per player, elimination vs timeout
  (all-dead test), timeout-zero applied per alive/dead T player.
- Money cap interactions per player when income lines known.
- Roster identity/sides from scoreboard KDA or resolved killfeed names.
- If a scoreboard money snapshot captures enemy money (when visible), direct
  measurement of post-buy cash (and equip value) at that instant; between
  snapshots, rules give exact bounds on drift.

**What remains unknown/latent:** freeze-time spend (`spend_{i,r}`, intent),
loadout/primary composition (except via weapon-class constraints from
killfeed/spectator/scoreboard equip), planter/defuser identity (single-player
+$300 attribution; team total +$300 known when enemy side was planter/defuser),
late buys/drops, exact equipment-value quirks (naive item-price sums match
observed equip value only ~56.6% per `docs/rules.md`), enemy money when no
scoreboard money/observer evidence.

### 4.4 Worked examples / bounds / equations

1. **Loss ladder exact (public):** round 1 CT wins → T loss bonus = $1,900
   (half-start override). If CT also wins rounds 2 and 3 → T losses $2,400,
   $2,900. If T then wins round 6, CT's next loss (after prior CT losses? T
   lost rounds, so CT `last_paid` was none until CT loses on round 6? In rule
   tracker CT lost round 6 only if T won; then `last_paid=None` → $1,400). Use
   `LossBonusTracker`/`progression` in code, never approximate counters.

2. **Exact round income given killfeed:** nuke round 10, T player `stavn`
   died, round bomb defused by CT with T planted. Exact lines: loss bonus
   $3,400 (T ladder) + T-defused $600 + kill award $300 (tec9 kill credited
   earlier during the round) = $4,300 total. Pre-end balance (after the kill
   award) was $1,200; round-end income was $4,000 (loss $3,400 + T-defused
   $600), so predicted next pre-buy = $1,200 + $4,000 = $5,200 and observed
   next pre-buy = $5,200 (residual $0). Without killfeed, the $300 kill award
   and T-death count for CT bonus are unknown, and planter/defuser individual
   +$300 attribution is unknown (on this round planter is another T player).

3. **Public-only interval for enemy team total cash (no killfeed):**
   Suppose after round 1 (T lost) T pre-buy for round 2 equals initial $800 × 5
   = $4,000? Wait pre-buy at round 2 is end money after round 1 income:
   `end_i,1 = 1600?` More generally with known income lines `Δ_i` and unknown
   spend `s_i ∈ [0, pre_i]`:
   - Upper bound (assume zero spend): `U_{T,r+1} = Σ_i min(16000, end_i,r)`
     propagated from known starts; with only public evidence and unknown
     kill awards/T deaths, use worst-case/expected bounds (e.g. each T death
     adds $50 to each CT → CT team bonus ∈ [$0, $250]; kill awards bounded by
     plausible kill count or treated as latent).
   - Lower bound (assume max spend): `L = max(0, U - Σ_i max_spend_i)` where
     `max_spend_i ≤ pre_i`; because players can spend nearly all cash, the
     pure deterministic bound width is ~`U` (hundreds of dollars wide only if
     spend was observed). Practical estimators therefore add a behavioral
     prior over spend or assimilate scoreboard money.
   - Exact per-line equations are in `docs/rules.md` /
     `compute_round_income_with`.

4. **Scoreboard money assimilation:** if a snapshot gives enemy post-buy cash
   `m_i^obs`, then between snapshot rounds `k..r` exact rules give bounds:
   `m_i^obs - Σ possible spend + Σ exact income ≤ m_i(r) ≤ min(16000,
   m_i^obs + Σ max income)`; if a later snapshot arrives, the difference
   `m_obs(t+1) - m_obs(t)` equals income minus spend over the interval, which
   reveals aggregate spending (and per-player if rows match), even without
   seeing individual purchases. Our pilot shows this collapses MAE (post-buy
   MAE 0 in the oracle-freeze-snapshot mode; pre-buy team MAE $107).

5. **CAP/edge cases:** cap `min(16000, …)` means large incomes must be clipped
   per player before summing, not after; timeout-zero sets alive T round-end
   income to 0 but keeps earlier kill awards; half-start reset ignores prior
   money and loadout; teamkill -$300 is recorded via cash-spent accounting
   quirks in some demo ticks (see corpus evidence).

### 4.5 Candidate estimation approaches (theory + tradeoffs)

1. **Deterministic rule propagation + interval bounds (cheap, transparent):**
   maintain exact `LossBonusTracker` and known income lines; propagate
   per-player cash **intervals** `[L_i, U_i]` with spend bounds
   `[0, min(pre_i, max_loadout_cost)]`; use exact killfeed/plant/defuse/T-death
   observations when present; widen only for unknown terms (planter/defuser
   ±300, unknown kill awards/T deaths). Pros: deterministic, provenance
   `rules`, never false precision; Cons: intervals very wide without spend
   observations; no buy intent.

2. **Bayesian state-space / HMM filtering:** hidden state per player
   `x_r = (cash, loadout/gear, alive)` (or team-level aggregate + discrete
   buy intent). Transition: economic recurrence + behavior policy
   `p(spend/loadout | cash, round context, loss streak, score, side,
   previous buy)`; observation model:
   `p(o_r | x_r)` from killfeed weapons/deaths/kill awards, scoreboard
   KDA/money/equip, bomb events. Forward filter:
   `b_r(x) ∝ p(o_r|x_r) Σ_{x'} p(x|x') b_{r-1}(x')`; report posterior means,
   quantiles and class probabilities. Discrete loadout tiers × cash bins make
   exact HMM feasible; continuous cash can be Gaussian/particle. Pros:
   principled uncertainty/probabilities; Cons: behavior prior/observation
   noise calibration; OCR errors/identity ambiguity; state explosion unless
   factored/team-structured.

3. **Particle filter / sequential Monte Carlo:** sample `N` particles over
   per-player cash/loadout/spend; at each round propose buy tier/spend from
   behavior prior conditioned on particle affordability; compute weights from
   observations (killfeed weapon-class/death/survival exact constraints,
   scoreboard money/equip Gaussian/interval likelihood, timeout/outcome exact
   rules); resample when ESS low; output mean/quantiles/class frequencies.
   Deterministic seeded RNG for reproducible replay/CI. Pros: handles
   nonlinear cap/constraints, easy to add evidence; Cons: sample variance,
   prior misspecification (observed in pilot cash bias), resampling degeneracy.

4. **Scoreboard-snapshot assimilation / measurement update:** treat
   scoreboard money/equip rows as noisy direct observations of `post_buy`
   cash/equip (Gaussian or bounded OCR error, confidence weighted); incorporate
   via particle reweighting/resampling, analytic Gaussian update
   `μ'=(τ_p μ_p + τ_o y)/(τ_p+τ_o)`, `σ'²=1/(τ_p+τ_o)` per independent player,
   or constrained projection respecting exact income/cap recurrence between
   snapshots; track occupancy/partial rows and **total unknown** when money
   column not visible. This is the highest-value evidence if/when OCR can
   capture enemy money reliably; do not assume its availability without
   Windows validation.

5. **L1/MAP smoothing / offline optimization (post-match/history):** over a
   whole saved session/demo with known per-round outcomes (and any
   scoreboard/killfeed evidence), solve for hidden spend/loadout sequence:
   `min Σ_r λ_r |spend_r - prior_spend(context_r)| + data_loss(...)`
   subject to exact cash recurrence, nonnegativity, cap, half resets, and
   observed measurements/deaths; dynamic programming over discrete
   spend/loadout tiers or MILP/ILP. Produces smoothed/retrospective estimates
   and can calibrate online behavior priors; not causal for live UI.

6. **Behavioral/intent modeling (cross-cutting):** fit spend/full-buy
   probability distributions by round bucket, side, score, loss streak,
   previous buy, cash/affordability; separate **affordability** (template
   remaining cost vs cash/owned gear) from **intent** (save/force/full). The
   corpus shows 21/21 actual eco team-rounds could afford force and 25/60
   force teams averaged ≥$3k start money; this is the dominant error in
   money-only/prior models. Calibrate with held-out demos (leave-one-demo-out
   or split), not in-sample; include behavioral regime shifts/patches.

7. **Manual/vision evidence fusion & provenance:** every estimated value
   `Tracked<Option<T>>` with source/confidence/assumptions/ranges; precedence
   GSI direct > manual > vision > inferred/rules; conflicts surfaced; manual
   overrides never silently overwritten; unknown lists explicit. Estimates
   feed suggestions/economy as clearly marked inferred inputs only.

### 4.6 Evidence priority (from pilot + analysis)

1. **Scoreboard money/equipment snapshots** (if visible) — largest error
   reduction (pilot post-buy/equip MAE collapses from ~$5–10k team to 0 on
   exact oracle snapshot; team pre-buy MAE $107). Priority to validate real
   CS2 scoreboard money visibility/OCR feasibility; even partial/lagged
   snapshots are extremely valuable.
2. **Public round outcome + loss-bonus tracking + bomb flags** — exact,
   cheap, always available; needed baseline for all approaches.
3. **Killfeed + identity roster** — exact kill awards, T deaths/CT bonus,
   survivor/death state, elimination-vs-timeout, killer weapon-class
   constraints; modest error reduction without money snapshots (pilot team
   post-buy MAE ~8.0k vs ~8.1k public; player MAE ~1.8k) but essential to make
   deterministic parts exact and to validate scoreboard/identity; OCR noise
   must be modeled.
4. **Loadout/equipment priors/templates** — needed for `equip_value`,
   affordability, buy-tag classification; price/equip quirks limit precision.
5. **Behavior/intent priors calibrated per context** — dominant remaining
   uncertainty for money and buy tags; escape from hand-tuned priors needs
   held-out calibration.
6. **Positions/spectating (optional)** — enemy positions not exposed; a
   spectated enemy block can give one-player truth but shouldn't be relied on.

### 4.7 Offline data + harness built

- `scripts/enemy-economy/extract_ground_truth.mjs`: corpus 12 demos / 249
  rounds / 498 team-rounds / 1,647 kills / 35 players; structure tags
  full 335, half 53, force 38, eco 72 (all 48 pistol-round teams eco);
  outcome reasons t_killed 88, ct_killed 74, bomb_exploded 43, bomb_defused
  29, time_ran_out 15; planted 134/defused 29/exploded 52. Income-model
  residual exact **2,225/2,230 (99.78%)** (5 known post-round bomb-explosion
  timing edge mismatches in one inferno round, same as `docs/rules.md`).
- `scripts/enemy-economy/extract_observables.mjs`: 498 observable records
  (2 POVs/demo, one initial CT + one initial T; each record gives enemy side
  opposite POV), separating `publicBefore`, `scoreboardKdaFreeze`,
  `scoreboardMoneyFreeze`, and `roundEvents` (future-only evidence).
- `scripts/enemy-economy/evaluate.mjs`: metrics for numeric targets
  (MAE/RMSE/bias/median AE/within $250/$500/$1000/$2000/interval
  coverage/width), buy-tag (accuracy, confusion, per-class P/R/F1, macro-F1,
  Brier/log-loss), per-player aggregates, breakdowns by actual buy tag,
  round bucket, side, demo, evidence regime; missing/unmatched reporting.
- `scripts/enemy-economy/pilot_estimators.mjs`: deterministic static-prior
  baseline + 240-particle behavioral filter with public / +killfeed+roster /
  +scoreboard-money regimes. Pilot output and reports under
  `eval/enemy-economy/` (gitignored; regenerate with README commands).

### 4.8 Pilot results (exploratory, in-sample, not final estimator)

498 team-rounds, 2,490 player-rounds (killfeed/scoreboard regimes):

| Regime | post-buy MAE/RMSE | coverage | equip MAE | pre-buy MAE | spent MAE | team tag acc / macroF1 / Brier |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| static calibration prior | 7,117 / 10,597 | 30% | 10,117 | 8,794 | 7,108 | 59.0% / 0.300 / 0.677 |
| public rules particle filter | 8,104 / 10,790 | 58% | 4,953 | 6,782 | 5,530 | 79.7% / 0.553 / 0.344 |
| + killfeed + roster KDA | 7,953 / 10,266 | 55% | 4,941 | 6,484 | 5,581 | 77.5% / 0.528 / 0.348 |
| + scoreboard money/equip oracle snapshot | 0 / 0 | 100% | 0 | 107 | 107 | 76.3% / 0.599 / 0.320 |

Killfeed per-player (2,490): post-buy MAE 1,797 (bias +1,020), pre-buy MAE
1,480, equip MAE 1,112, buy-tag accuracy 77.2% / macroF1 0.454. Oracle
scoreboard-money per-player post-buy/equip MAE 0, buy-tag accuracy 95.1%
(equip heuristic matches truth definition).

Caveats for second agent:
- These pilots are deliberately crude; the behavioral spend model
  systematically overestimates carried cash (positive bias) because it uses
  hand-tuned tag-level spend/gear distributions rather than a calibrated
  intent model; scoreboard-money mode was an oracle freeze-end snapshot (real
  OCR will be delayed/partial/noisy).
- Even with exact scoreboard post-buy money, team **buy-tag** accuracy stayed
  ~76% (team structure/primary composition is not directly observed;
  per-player tag uses observed equip heuristic). Buy-tag/intent modeling needs
  its own improvement (killfeed weapon constraints, spectated/observed gear,
  calibrated priors).
- Public vs killfeed difference is modest in this simple model because hidden
  spend dominates; killfeed still provides exact deterministic income
  components and is prerequisite for assimilating later snapshots cleanly.

### 4.9 Failure modes / risks / open questions

- **Real CS2 GSI validation deferred:** `round.win_condition`, over-payload
  money timing, `round.bomb` values/timing, spectating/`player.activity=menu`,
  delta `previously`/`added`, auth token echo, cfg section reload/coexistence.
- **Scoreboard money visibility unvalidated:** if CS2 competitive TAB does not
  show per-player money (likely), the highest-value evidence is unavailable
  without observer/allplayers or another source; plan accordingly and keep
  public/killfeed/prior estimates honest with wide intervals.
- **OCR quality/identity:** killfeed name/weapon/assist/icon errors, scoreboard
  row OCR errors/occlusion, identity ambiguity; use `gegenschlag-core::vision`
  / `identity` / `evidence` contracts; never silently accept low-confidence
  observations; vision confidence capped Medium.
- **Planter/defuser identity & timeout-zero:** missing from default GSI;
  killfeed infers eliminations/timeout but not planter/defuser ($300
  individual each; team total known when enemy side planted/defused);
  spectating/scoreboard may fill.
- **Late buys/drops, refunds, teamkill accounting:** corpus shows rare late
  spend and quirks (`cash_spent_this_round` includes some penalties); model
  as bounded noise/latent.
- **Equipment value semantics:** naïve item price sums match observed equip
  only 56.6%; treat `equip_value` as observed/estimated value with explicit
  assumptions, not price-derived truth.
- **Behavioral regime/domain shift:** pro-demo calibration may not match
  friend-stack live matches; keep manual overrides/assumptions first-class and
  calibrate locally later.
- **Caps/half/OT resets/edge timing:** always clip per player at $16,000,
  reset on rounds 1/13/25/28/31…, handle post-round kills/plants assigned to
  previous round and missing final payloads.
- **Persistence/replay/timing:** raw payloads store `previously`/`added`;
  events/replay deterministic; over-money timing gap identified above.

---

## 5. Files and commands for the second agent

Committed files in this slice:

- `fixtures/gsi/recorded-ggsc-testtool/` (`README.md`, `manifest.json`, 18
  fixtures), `scripts/fixtures/build_ggsc_testtool_fixtures.py`
- `crates/gegenschlag-gsi/src/model/{mod.rs,player.rs}` + tests; example
  `crates/gegenschlag-gsi/examples/validate_jsonl.rs`
- `crates/gegenschlag-engine/src/{derive.rs,snapshot.rs,engine.rs}` + tests in
  derive/snapshot and `crates/gegenschlag-engine/tests/integration.rs`
- `docs/protocol.md` additive log; `fixtures/gsi/README.md`; `README.md` map
- `scripts/demo-gsi/{demo_lib.mjs,demo_to_gsi.mjs,validate_engine_roundtrip.py,compare_coverage.py,README.md}`
- `scripts/enemy-economy/{extract_ground_truth.mjs,extract_observables.mjs,evaluate.mjs,pilot_estimators.mjs,README.md}`
- `docs/enemy-economy-research-handoff.md` (this file)

Recommended workflow to reproduce everything (see script READMEs for exact
options):

```sh
cd /home/k0valik/projects/Gegenschlag
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# demo -> GSI sample stream + parser/engine roundtrip
node scripts/demo-gsi/demo_to_gsi.mjs \
  --demo /home/k0valik/projects/demo_lab/demos/g2-vs-ninjas-in-pyjamas-m1-nuke.dem \
  --pov stavn --out eval/demo-gsi/streams/nuke_stavn.jsonl \
  --summary eval/demo-gsi/streams/nuke_stavn.summary.json
cargo run --quiet --locked -p gegenschlag-gsi --example validate_jsonl -- \
  eval/demo-gsi/streams/nuke_stavn.jsonl > /dev/null
cargo build --locked -p gegenschlag-engine
python3 scripts/demo-gsi/validate_engine_roundtrip.py \
  --stream eval/demo-gsi/streams/nuke_stavn.jsonl \
  --summary eval/demo-gsi/streams/nuke_stavn.summary.json \
  --report eval/demo-gsi/streams/nuke_stavn.roundtrip.json

# ground truth -> observables -> pilot predictions -> metrics
node scripts/enemy-economy/extract_ground_truth.mjs \
  --demos-dir /home/k0valik/projects/demo_lab/demos \
  --out-dir eval/enemy-economy/ground-truth
node scripts/enemy-economy/extract_observables.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --out eval/enemy-economy/observables.jsonl
node scripts/enemy-economy/pilot_estimators.mjs \
  --observables eval/enemy-economy/observables.jsonl \
  --out-dir eval/enemy-economy/predictions \
  --modes prior,public,killfeed,scoreboard_money
node scripts/enemy-economy/evaluate.mjs \
  --ground-truth-dir eval/enemy-economy/ground-truth \
  --predictions eval/enemy-economy/predictions/killfeed.jsonl \
  --out eval/enemy-economy/reports/killfeed.report.json
```

### Suggested next steps for the second agent

1. **Implement the estimator as a pure, versioned core module** (e.g.
   `gegenschlag-core::enemy_economy` or extend `suggestions`/`calibration`)
   consuming only observable inputs + `EconomyModel`; include:
   - deterministic rule skeleton (LossBonusTracker, exact income lines, cap,
     half/OT resets) as exact/high-confidence `rules` values;
   - explicit per-player/team interval bounds and unknowns;
   - calibrated behavioral buy/spend/loadout prior (fit offline with
     held-out demos/sessions; avoid in-sample overfitting; version calibration);
   - particle/HMM or interval-propagation estimator with deterministic seeded
     RNG, configurable particle count, diagnostic/version metadata;
   - assimilation seam for future scoreboard/vision observations (already
     reserved `vision` source) and manual overrides (precedence GSI > manual >
     vision > inferred/rules).
2. **Wire into engine snapshot/protocol additively** (probably
   `enemyEstimates`/`enemyTeam` fields: ranges/interval distributions,
   per-player entries with provenance/confidence/assumptions, evidence used,
   unknowns, estimator version, calibration version); keep existing fields
   backwards-compatible; update `fixtures/protocol/` + DemoLab mirror only when
   protocol changes (coordinate, don't break existing contract tests).
3. **Improve evidence use:** killfeed weapon-class constraints on killer
   loadout (e.g., AK/AWP => had primary; SMG/pistol/shots); exact T-death and
   timeout detection; bomb event/HUD planter/defuser identity if available;
   spectated-player block as one-player observation; scoreboard KDA/roster
   resolution; scoreboard money/equip assimilation with realistic lag/partial
   rows/OCR noise/confidence.
4. **Evaluate with the harness across all 12 demos** using causal iteration
   per `(demo,pov)` and report overall + per-tag/bucket/side/demo/evidence
   breakdowns; add leave-one-demo-out calibration; track interval calibration
   (coverage vs width) and buy-tag Brier/F1, not just point MAE.
5. **Decide/validate open questions before claiming live accuracy:** real
   Windows GSI fields/timing (over money, win condition, bomb/spectate),
   scoreboard money visibility in CS2 UI/OCR, behavior priors for friend-stack
   matches, manual override UX/schema for enemy fields (engine already accepts
   enemyTeam/players), protocol/UI exposure, retention/privacy of local
   eval artifacts.

---

## 6. Branch/commit/CI record

- Branch: `feature/enemy-economy-research`, created from `main` at
  `ab82ff3`; not merged by this agent.
- Local validation performed before push (see commit messages and CI run for
  final status): `cargo fmt --all -- --check`,
  `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`
  (workspace), `cargo build --locked -p gegenschlag-engine`,
  `gegenschlag-gsi` example validation, 10 demo→GSI stream validations + 12
  engine round-trips, ground-truth extraction across all 12 demos, pilot
  metrics via harness.
- CI: GitHub Actions matrix on the branch (Ubuntu/Windows) as configured in
  `.github/workflows/ci.yml`; push/check result recorded in the task report.

Open blockers/decisions for owner/second agent:

- Real Windows CS2 GSI payload validation still absent; over-payload money
  timing/ledger mismatch should be resolved with a real capture.
- Scoreboard money visibility/OCR feasibility is the biggest navigational
  uncertainty (pilot shows huge value if available; otherwise public+
  killfeed+behavioral priors must carry wide honest intervals).
- Planter/defuser identity and timeout-zero observability; killfeed identity/
  OCR confidence integration; behavior/intent model calibration protocol and
  train/validation split.
- Whether to expose enemy estimate intervals/provenance through protocol/UI
  now (additive) and how manual enemy overrides merge (schema exists).

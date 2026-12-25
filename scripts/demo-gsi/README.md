# Demo → synthetic live-player GSI reconstruction

Tools to parse native CS2 demos from a local read-only DemoLab checkout
and emit a deterministic stream of **live-player GSI-like payloads for one POV**
(provider/map/round/player_* only; no enemy `allplayers`, positions, root bomb
or other observer sections).

Real demos and generated streams stay local/gitignored under `eval/`; generated
payloads contain real player names/SteamIDs and are never committed.

## Requirements

- `node` (tested v26) + a local DemoLab checkout with the vendored/npm
  `@laihoe/demoparser2` parser (`<demolab>/src/lib/parser.js`), default
  `../demo_lab` relative to this repo or `--demolab` / `DEMOLAB_DIR`.
- `python3` (stdlib only) for the engine round-trip validator and coverage
  comparison.
- Rust toolchain for `gegenschlag-gsi` example (`validate_jsonl`) and
  `gegenschlag-engine` binary (`cargo build --locked -p gegenschlag-engine`).

## Commands

```sh
# 1) Reconstruct one demo/POV
node scripts/demo-gsi/demo_to_gsi.mjs \
  --demo /home/k0valik/projects/demo_lab/demos/g2-vs-ninjas-in-pyjamas-m1-nuke.dem \
  --pov huNter- \
  --out eval/demo-gsi/streams/nuke_huNter.jsonl \
  --summary eval/demo-gsi/streams/nuke_huNter.summary.json

# Options:
#   --spectate teammate|none   when local dead: show alive teammate block + spectarget (default) or local dead block
#   --interval-seconds <n>     periodic live sample spacing (default 1; 0 = boundary/event ticks only)
#   --tickrate <n>             demo tickrate assumption (default 64; DemoLab parser does not expose it)
#   --base-timestamp <sec>     deterministic provider.timestamp base (default 1766656000)
#   --no-gameover              omit final map.phase=gameover payload
#   --no-round-wins            omit map.round_wins (old GGSC cfg didn't request map_round_wins)

# 2) Parse/round-trip every line through gegenschlag-gsi (GameState model)
cargo run --quiet --locked -p gegenschlag-gsi --example validate_jsonl -- \
  eval/demo-gsi/streams/nuke_huNter.jsonl > eval/demo-gsi/streams/nuke_huNter.gsi-validate.json

# 3) End-to-end real engine listener/persistence/derivation/replay validation
cargo build --locked -p gegenschlag-engine
python3 scripts/demo-gsi/validate_engine_roundtrip.py \
  --stream eval/demo-gsi/streams/nuke_huNter.jsonl \
  --summary eval/demo-gsi/streams/nuke_huNter.summary.json \
  --report eval/demo-gsi/streams/nuke_huNter.roundtrip.json

# 4) Schema/field/value coverage comparison vs recorded fixtures
python3 scripts/demo-gsi/compare_coverage.py \
  --recorded-dir fixtures/gsi/recorded-ggsc-testtool \
  --generated eval/demo-gsi/streams/nuke_huNter.jsonl \
  --out eval/demo-gsi/streams/nuke_huNter.coverage.json
```

`validate_engine_roundtrip.py` spawns `gegenschlag-engine --stdio --no-auth
--port 0 --data-dir <tmp>`, POSTs payloads in bounded chunks (128; listener
queue is 256 so nothing is dropped), waits for `gsi.status.payloadCount`,
then checks `session.replay`: frame count, recorded rounds, deterministic
repeat replay, warnings, spectating frames, and ledger reconciliation stats.

## How reconstruction works

- Uses DemoLab's `parseHeader`, `parseEvents` (`player_death`, `player_hurt`,
  round/bomb events) and `parseTicks` (`balance`, `cash_spent_this_round`,
  `current_equip_value`, `armor_value`, `has_helmet`, `has_defuser`,
  `inventory`, `is_alive`, `team_num`, `health`, `user_id`).
- Sample ticks: each round's `startTick` (freezetime, pre-buy money),
  `freezeEndTick` (live start, post-buy money/equip), every kill tick, every
  bomb event tick, periodic live ticks (`--interval-seconds 1`), `endTick`
  (over, winner/score updated), plus optional final `gameover` payload.
- `round.phase`: `freezetime` before `freezeEndTick`, `live` between
  `freezeEndTick` and `endTick`, `over` at/after `endTick` (post-round kills
  remain over); `map.phase=live` during play and `gameover` on the final
  payload.
- `map.round_wins` is included by default because Gegenschlag's default live
  cfg requests `map_round_wins` (the old GGSC_TestTool cfg did not).
- Team scores and `consecutive_round_losses` follow the validated round rules
  (`demo_lib.mjs`: half-start reset, streak update at over, validated loss
  ladder).
- `round.bomb` is emitted only when the bomb is planted/defused/exploded
  (omitted when none, matching real recorded payloads).
- Player block is local while alive; when dead and `--spectate teammate`, the
  block switches deterministically to the first alive teammate (sorted
  SteamID) with `spectarget` and `provider.steamid` still local, exercising the
  real recorded spectating (`player.steamid != provider.steamid`) behavior.
  With `--spectate none` the local dead row is emitted.
- Money/equipment/weapons/health/armor/kit come from the demo tick at the
  sampled tick; weapon display names are mapped to `weapon_*` GSI names and
  types; synthetic ammo values are filled from a small table (ammo is not used
  by economy derivation); knives map to `weapon_knife`/`weapon_knife_t`;
  `C4 Explosive` maps to `weapon_c4`.
- `match_stats`: cumulative kills/assists/deaths derived from events; `mvps`
  is 0 and `score = 2*kills + assists` (approximation; economy code does not
  use match score).
- `round_kills`/`round_killhs`/`round_totaldmg` derived from in-round events up
  to the tick; `flashed`/`smoked`/`burning` are 0.

## Validation results (local run, 2026-12-25)

10 streams over 5 demos (including a 28-round OT match on de_dust2) and 2 POV
per demo (one initial CT, one initial T), plus `--spectate none` and
`--no-round-wins` variants:

- Every stream parsed and round-tripped through `gegenschlag-gsi::GameState`
  (`validate_jsonl`): 100% lines parsed/round-tripped, 0 errors. Examples:
  de_nuke 2,264 payloads; de_mirage 1,482; de_inferno 2,355; de_cache 2,118;
  de_dust2 (OT) 2,930.
- Every stream round-tripped through the real engine listener + store +
  derivation + replay: all frames stored, all rounds recorded
  (15/21/23/28 per demo), deterministic repeat replay true, no skipped
  payloads/warnings. Spectating frames matched the reconstructed counts.
- `--spectate none` produced 0 spectating frames; `--no-round-wins` still
  recorded all rounds from `round.phase=over` payloads.

### Schema/field delta vs recorded GGSC_TestTool fixtures

Across 26,826 generated payloads vs 18 recorded/curated fixtures:

- Recorded path count 87 / generated 54 / common 50; no leaf type mismatches
  on common paths.
- **Only in generated:** `map.round_wins`, `map.round_wins.*` (default live cfg
  requests `map_round_wins`), `player.spectarget` (spectating teammate),
  `player.state.round_totaldmg`.
- **Only in recorded:** `previously.*`, `added.*` (sparse delta blocks; our
  stream emits full snapshots per tick), `player.xpoverload` (synthetic stream
  omits progression xp), plus all `previously`/`added` nested paths.
- Recorded top-level sections `provider/map/round/player/added/previously`;
  generated `provider/map/round/player`. Recorded has `map` 16/18, `round`
  11/18, `player` 16/18 (menu/warmup/minimal partial payloads), while
  generated always includes all four.
- Both use numeric JSON numbers for numeric fields; real recorded files had a
  UTF-8 BOM which the sidecar now tolerates; generated files have no BOM.

## What live GSI cannot tell (gaps / limitations)

- **No enemy money/loadout/positions** unless the `player` block is spectating
  someone (and then only that one player) or observer/allplayers sections are
  enabled (not default; local feed has none). Our default stream never injects
  enemy state; spectating is restricted to teammates.
- `round.bomb` gives planted/defused/exploded state but **not planter/defuser
  identity**, T death count, killfeed events, kill awards, or whether a CT win
  was elimination vs timeout (no `win_condition` field in real payloads).
- `allplayers`, `auth`, `phase_countdowns`, root `bomb`, positions, grenades
  and `tournamentdraft` are absent in default live-player payloads, matching
  the recorded one-user fixtures.
- No sparse delta semantics (`previously`/`added`) are synthesized; real CS2
  payloads are delta-ish and can omit unchanged fields (the sidecar merge is
  field-presence aware and handles both).
- `player.activity` is always `playing`; menu/scoreboard overlays are not
  simulated.
- **Over-payload money timing mismatch found:** demo balance at `endTick`
  already includes round-end income (e.g., +$3,250 win / +$1,900 loss bonus),
  and our over payloads carry that post-income state. Gegenschlag's existing
  ledger records `local_money_at_over` at the over payload and computes
  `observedMoneyDelta = next_round_money - at_over_money`, so with post-income
  over money the delta is often 0 and ledger reconciliation shows a negative
  residual equal to the round income (21/21 nonzero in one nuke stream). Real
  CS2 over-payload money timing still needs Windows validation; either emit/use
  a pre-income base (last live payload) or adjust ledger accounting.
- Demo round data attributes post-round kills/plants to the same round; our
  payload stream samples post-round ticks as `round.phase=over` and the sidecar
  treats over payloads idempotently (round recorded once).

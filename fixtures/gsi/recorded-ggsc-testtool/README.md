# Recorded GSI fixtures from `GGSC_TestTool` (anonymized, representative)

Provenance:

- Source repository: <https://github.com/k0valik/GGSC_TestTool> (MIT, user-owned)
- Source commit: `725dbeb2983f5f37e5715563ac8e907b0cd88cb9`
- Source directory: `gsi_integration/`
- Mining date in this repo: 2026-12-25; source clone stays local/gitignored under
  `prior-art/GGSC_TestTool` and is never committed.
- Reference-only: no C# code, assets, ONNX models, tests or binaries were copied
  into Gegenschlag. Only the representative JSON payloads below were mined,
  anonymized and reformatted.

`manifest.json` records every copied fixture's original filename, original
SHA-256/byte size/UTF-8-BOM flag, anonymized SHA-256, category, notes, a
structural summary, and a catalog of all 39 files examined in the source
`gsi_integration/` directory (including skipped/invalid ones).

## What these fixtures are

The old tool (`gsi_integration/Program.cs`, plus the earlier 5-second dumper
described in `gsi_integration/GEMINI.md`) logged CS2 GSI HTTP POST bodies
received by a **single playing user's client** (cfg:
`provider`, `map`, `round`, `player_id`, `player_name`, `player_team`,
`player_state`, `player_match_stats`, `player_weapons`; no auth token).
Capture date 2025-08-20, provider `"Counter-Strike: Global Offensive"`,
appid `730`, version `14096`, maps `de_dust2` (casual, rounds 8-9 and round 0/1)
and `de_mirage` (casual warmup round 0).

- **17 passive files** (`GSI_20250820_*.json`) are snapshots of the latest raw
  HTTP payload at 5 s intervals, not merged canonical state. They therefore
  include *delta-style* payloads where unchanged nested fields are omitted and
  `previously`/`added` describe changes or removed sections.
- **Hand-authored / annotated files** in the same directory (`.bak`, `god_gsi`,
  `over_winner`, `example_live`, `phase_round_live_freezetime`, commented
  variants) are synthetic/edited test examples from that tool. A compact
  valid-JSON subset is copied as `curated-*`; invalid/commented sketches were
  catalogued but not copied.

### Anonymization

Real SteamIDs and player names are **not** stored in this repository. The
builder script (`scripts/fixtures/build_ggsc_testtool_fixtures.py`) replaces
them deterministically in role/encounter order:

- provider/latest local player -> `76561198000000001` / `local_player`
- other player block seen while spectating -> `76561198000000002` / `spectated_player`
- further distinct players -> `76561198000000003` / `player_3`, `76561198000000004` / `player_4`

Other transformations: stripped UTF-8 BOM (present on every original file),
removed `_*comment`/`_parentcomment` annotation keys in curated files, and
reformatted JSON (2-space indent + trailing newline). Map/mode/round/weapon/
score/state values are otherwise unchanged.

## Fixture catalog

### Recorded passive payloads (`rec-*`)

| File | Source original | What it demonstrates |
| --- | --- | --- |
| `rec-01-round-over-spectating-other.json` | `GSI_20250820_183056.json` | `round.phase=over`, `win_team=CT`; `player` block is a different SteamID than `provider` (spectated other player, CT); `previously.player.state.money` delta; casual dust2 round 8; no bomb field |
| `rec-02-freezetime-local-added-weapon.json` | `GSI_20250820_183101.json` | `round.phase=freezetime`, local player block, `added.player.weapons.weapon_4=true`, `previously` money/equip delta; full weapons (knife_t, glock, smoke, ak47, flashbang) |
| `rec-03-live-unchanged-weapons-delta.json` | `GSI_20250820_183106.json` | `round.phase=live`; player block omits `weapons` (unchanged delta) while `previously.player.weapons` holds prior slot states |
| `rec-04-live-observer-slot-change.json` | `GSI_20250820_183111.json` | `round.phase=live`; full player block; `previously.player.observer_slot` 18->17 (observer slots can exceed 9 in casual) |
| `rec-05-live-menu-activity-dead-zeroed.json` | `GSI_20250820_183251.json` | round 9 live, scores 7-2, loss streaks 1/3; `player.activity=menu`, health 0, armor 0, money 0, `weapons {}`; `previously.player.activity=playing` |
| `rec-06-menu-partial-sections-removed.json` | `GSI_20250820_183256.json` | payload with only `provider` + `player` identity/activity (`menu`); `map` and `round` removed; `previously.map=true`, `previously.round=true`, `previously.player` holds last full state |
| `rec-07-warmup-local-full-weapons.json` | `GSI_20250820_183702.json` | `map.phase=warmup` on de_mirage round 0; `round` block absent; full weapons incl. molotov; `previously` weapon states |
| `rec-08-warmup-health-armor-change.json` | `GSI_20250820_183717.json` | warmup health 59 armor 99 after damage, `round_kills=1`; full weapons; `previously` state delta |
| `rec-09-warmup-utility-used-weapons-shrink.json` | `GSI_20250820_183727.json` | warmup weapon list shrinks after utility use (flash/molotov gone); `round_kills=1`, assists 1 |
| `rec-10-warmup-taser-added.json` | `GSI_20250820_183732.json` | warmup `added.player.weapons.weapon_4=true`; `weapon_taser` entry omits `type`; `previously` equip_value 4800->4400 |
| `rec-11-warmup-death-zero-weapons.json` | `GSI_20250820_183747.json` | warmup health 0 armor 0 deaths 1 round_kills 3 weapons {} |
| `rec-12-menu-partial-map-removed-previous-state.json` | `GSI_20250820_183752.json` | menu payload with `map` removed (`previously.map=true`) and `previously.player` full last state |

### Curated / hand-authored fixtures (`curated-*`, not raw capture)

| File | Source original | Notes |
| --- | --- | --- |
| `curated-01-bomb-planted-added-round.json` | `live_bombplanted.json.bak` | `round.phase=live`, `round.bomb=planted`, `added.round.bomb=true`, `previously` weapon state swap; casual; player local (deagle) |
| `curated-02-bomb-planted-and-win-team.json` | `god_gsi.json` | `round.phase=live` with both `bomb=planted` and `win_team=T` (artificial edge); `added.round.bomb=true`, `previously.map=true`, `previously.round=true`; no weapons block |
| `curated-03-freezetime-warmup-previous.json` | `phase_round_live_freezetime.json.bak` | `round.phase=freezetime`; `previously.map.phase=warmup`; `added.player.weapons` ammo fields; player dead->alive state delta |
| `curated-04-round-over-player-switch.json` | `over_winner.json.bak` | `round.phase=over` `win_team=T`; player block is a different SteamID/name than provider; `previously.player` is another player; `added` weapons/xpoverload |
| `curated-05-round-over-no-player.json` | `over_winner.json` | minimal payload: `provider` + `map` + `round` only (no player block); over win T; casual round 1 |
| `curated-06-live-no-player.json` | `example_live.json` | minimal payload: `provider` + `map` + `round` live only; no player block; casual round 9 |

## Coverage catalog

### Sections present in recorded passive payloads

- Top-level unions: `provider`, `map`, `round`, `player`, `previously`, `added`.
- `provider`: `name`, `appid`, `version`, `steamid`, `timestamp` (all JSON
  numbers where numeric, unlike the older string-number synthetic fixtures).
- `map`: `mode` (`casual`), `name` (`de_dust2`, `de_mirage`), `phase`
  (`live`, `warmup`), `round` (0, 8, 9), `team_ct`/`team_t` (`score`,
  `consecutive_round_losses`, `timeouts_remaining`, `matches_won_this_series`),
  `num_matches_to_win_series`. No `round_wins`, `current_spectators`,
  `souvenirs_total`, team name/flag.
- `round` (absent in warmup and menu partial payloads): `phase`
  (`freezetime`, `live`, `over`), `win_team` (`CT`, `T`, only at over),
  `bomb` (`planted` only in curated hand-authored files; no raw recorded file
  captured a plant/defuse/explode).
- `player` (absent in curated minimal payloads and sparse delta):
  `steamid`, `name`, `xpoverload`, `observer_slot` (1..18 casual),
  `team` (`CT`/`T`), `activity` (`playing`/`menu`), `match_stats`
  (`kills`, `assists`, `deaths`, `mvps`, `score`), `state` (`health`, `armor`,
  `helmet`, `defusekit` (when present), `flashed`, `smoked`, `burning`,
  `money`, `round_kills`, `round_killhs`, `equip_value`; no `round_totaldmg`),
  `weapons` (`weapon_0..weapon_5`, `name`, `paintkit`, `type`, `state`,
  `ammo_clip`, `ammo_clip_max`, `ammo_reserve`; some entries omit `type` and
  ammo fields).
- `previously` / `added`: arbitrary nested partial objects; boolean `true`
  marks section removal (`map`, `round`, `player`) or added fields
  (`added.player.weapons.weapon_4: true`, `added.round.bomb: true`,
  `added.player.weapons.weapon_1: {ammo_clip:true,...}`).
- `player.weapons`: observed names `weapon_knife`, `weapon_knife_t`,
  `weapon_glock`, `weapon_usp_silencer`, `weapon_ak47`, `weapon_awp`,
  `weapon_deagle`, `weapon_taser`, `weapon_smokegrenade`, `weapon_flashbang`,
  `weapon_molotov`; types `Knife`, `Pistol`, `Rifle`, `SniperRifle`,
  `Grenade`, and omitted/None (taser); states `active`, `holstered`,
  `reloading`.

### Explicitly absent / unverified in these fixtures

- **No `allplayers` section** in any captured payload (one-user live cfg).
- **No `auth` block** (old cfg had no auth token).
- **No `phase_countdowns`, root `bomb`, `allgrenades`, `tournamentdraft`,
  `position`/`forward`, `map.round_wins`**.
- **No observer/GOTV/GOTV-replay capture** and no payload where the client
  connects as a spectator; the only spectating evidence is `player.steamid !=
  provider.steamid` in `rec-01`/`curated-04`, showing one player block for the
  spectated player.
- **No bomb plant/defuse/explode event in raw passive files**; only curated
  hand-authored files show `round.bomb=planted`. Timeout/defusal/explosion
  payloads are not present.
- **No buy menu, killfeed, damage events or round event stream**; kills are only
  visible indirectly via `match_stats` and `round_kills`/`round_killhs`.
- **No `round_wins`** because that section was not requested by the old cfg;
  Gegenschlag's default live cfg does request `map_round_wins`.

### Notable quirks for ingestion/derivation

1. Real payloads are delta-ish: absent nested keys mean unchanged, not removed;
   `previously` carries old values and `true` for removed top-level sections.
   Example: `rec-03` omits `player.weapons` entirely while `previously` holds
   the previous weapon states.
2. `rec-01` shows `player` can be a different (spectated) player while
   `provider.steamid` remains the local account.
3. `rec-05`/`rec-06`/`rec-12` show `player.activity=menu` and partial payloads
   where `map`/`round` disappear (leaving match / scoreboard overlay), with
   stale/zeroed local state fields.
4. `xpoverload` is the real key (not `xp_overload_level`).
5. `observer_slot` can be 1..18 in casual, not just 0..9.
6. Recorded originals carry a UTF-8 BOM; copies here have it stripped so they
   are plain JSON. The sidecar parser also strips BOM defensively.
7. `round.bomb` is omitted when there is no bomb; sidecar must not let a stale
   `defused`/`exploded` state leak into the next round when a payload lacks it.

### Skipped/invalid source files (catalogued in `manifest.json`)

Skipped valid-but-duplicate passive snapshots: `GSI_20250820_183707/183712/183722/183737/183742.json`,
`hasprevious.json`, `phase_round_live_freezetime.json` (no player; covered by
curated variants). Not copied because invalid or commented sketches:
`GSI_payload_live_bombplanted.json`, `commented_GSI_payload*.json`,
`authorative_gsi.json`, `live_bombplanted..json`, `over_winner.txt.bak`,
`phase_round_live_freezetime.txt.bak` (JS-style comments / dangling commas /
unclosed braces in the source files).

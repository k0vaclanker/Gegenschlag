# Gegenschlag engine NDJSON protocol v0 (unstable)

Status: **slice 1 contract, protocol `0`, intentionally malleable.** No
backwards compatibility is promised; engine and DemoLab update together at
relay checkpoints. Keep field additions additive where practical and record
breaking changes in this file/commit messages.

This document is the authoritative contract for `gegenschlag-engine`'s
stdio protocol, the `EconomySnapshot` shape, manual override schema and the
local session store layout. Fixture examples live in
[`fixtures/protocol/slice1.jsonl`](../fixtures/protocol/slice1.jsonl).

## 1. Transport

- Newline-delimited UTF-8 JSON on stdin/stdout.
- **stdout is protocol only.** Logs/diagnostics go to stderr.
- stdin EOF or the `shutdown` method exits cleanly after flushing pending
  output.
- No network listening except the loopback-only GSI HTTP endpoint
  (`127.0.0.1`); there is no control port.
- Max inbound protocol line length: 2 MiB (larger lines produce an
  `INVALID_REQUEST` error and are ignored safely).

### Requests

```json
{"id": 1, "method": "hello", "params": {"client": "demolab", "clientVersion": "1.0.1"}}
```

- `id`: non-empty string or number chosen by the client; echoed verbatim.
- `method`: string.
- `params`: optional JSON object (defaults to `{}`); methods that take no
  params accept omitted/`{}`.

### Responses

Success:

```json
{"id": 1, "ok": true, "result": { ... }}
```

Failure:

```json
{"id": 1, "ok": false, "error": {"code": "INVALID_REQUEST", "message": "port must be 1..65535", "details": {"field": "port"}}}
```

`details` is optional. Error codes used in v0:

| Code | Meaning |
| --- | --- |
| `INVALID_REQUEST` | Malformed JSON line, missing/invalid params/fields |
| `UNKNOWN_METHOD` | Method name not implemented |
| `GSI_CFG_WRITE_FAILED` | Could not resolve/created/read/write the GSI cfg file |
| `GSI_BIND_FAILED` | Loopback listener could not bind the requested address/port |
| `SESSION_NOT_FOUND` | Requested `sessionId` does not exist |
| `SESSION_ID_INVALID` | `sessionId` failed safe-ID validation |
| `INTERNAL_ERROR` | Unexpected engine failure |
| `NOT_SUPPORTED` | Method/feature intentionally unavailable in this slice |

### Events

Asynchronous push messages have no `id`:

```json
{"event": "economy.snapshot", "seq": 42, "params": { ... }}
```

- `seq` is a global monotonically increasing event counter (starts at 1).
- `params` is the event payload.
- Events emitted in slice 1: `gsi.status`, `economy.snapshot`, `warning`.
- `economy.snapshot` and `gsi.status` are coalesced/throttled (snapshots at
  most ~5 Hz / 200 ms window on payload activity; manual changes are applied
  immediately to pull state and emitted on the same throttled stream). UI
  should render the latest event and can also pull with `economy.getState`.
- `warning` params: `{"code": "GSI_CFG_RESTART_NEEDED"|"GSI_AUTH_REJECTED"|"GSI_MALFORMED_PAYLOAD"|"GSI_BIND_FAILED"|"SESSION_STORE_DROPPED"|..., "message": "...", "details": {...}?}`. Nonfatal; never contains tokens/secrets.

## 2. Handshake and methods

### `hello`

Params (all optional): `{"client": "demolab", "clientVersion": "1.0.1"}`.

Result:

```json
{
  "engine": "gegenschlag-engine",
  "engineVersion": "0.1.0",
  "protocol": 0,
  "rulesetVersion": "cs2-2025.12",
  "features": ["gsi", "sessions", "economy-ledger", "suggestions", "manual-overrides", "vision-stub"],
  "modes": ["live"]
}
```

### `engine.status`

Params `{}`. Result:

```json
{
  "engineVersion": "0.1.0",
  "protocol": 0,
  "rulesetVersion": "cs2-2025.12",
  "dataDir": "/abs/path/to/data",
  "gsi": { "...": "GsiStatus, see below" },
  "session": {"currentSessionId": "20261225T101500000Z-ab12cd", "sessionCount": 3},
  "warnings": [{"code": "GSI_CFG_RESTART_NEEDED", "message": "Restart CS2 to load the GSI config"}]
}
```

### `GsiStatus` (used by `gsi.status`, `gsi.configure`, `gsi.uninstall`, `engine.status.gsi` and the `gsi.status` event)

```json
{
  "running": true,
  "port": 3791,
  "boundAddr": "127.0.0.1:3791",
  "cfgPath": "/path/to/game/csgo/cfg/gamestate_integration_Gegenschlag.cfg",
  "cfgInstalled": true,
  "cfgMatchesCurrent": true,
  "requiresCs2Restart": false,
  "observerMode": false,
  "localPlayerSteamId": "76561198000000001",
  "lastPayloadAtMs": 1766657699500,
  "payloadCount": 12,
  "connected": true,
  "sessionId": "20261225T101500000Z-ab12cd",
  "warnings": []
}
```

- `port`: configured/listening port (the actual bound port if running).
- `boundAddr`: `127.0.0.1:<port>` or `null` when not running.
- `cfgPath`: resolved/generated cfg file path, or `null` if no cfg directory
  has been resolved yet.
- `cfgInstalled`: our unique cfg file exists at `cfgPath`.
- `cfgMatchesCurrent`: file exists and its exact bytes equal the current
  rendered cfg (current port/token/sections).
- `requiresCs2Restart`: true after this engine wrote/changed/removed the cfg
  or changed listener port/token; CS2 only reads GSI cfg files on launch.
  Persisted until a later configure writes an identical cfg and the flag was
  not already set? It remains true for the current engine/config generation
  once any cfg mutation occurred; a clean engine start with a matching cfg
  reports false. Documented for UI guidance.
- `observerMode`: persisted observer/heavy-section profile flag (additive
  slice-1 alignment field).
- `localPlayerSteamId`: local anchor from `provider.steamid` (or last known),
  `null` before the first payload.
- `lastPayloadAtMs`: epoch ms of last accepted payload, `null` before first.
- `payloadCount`: accepted GSI payloads since engine start.
- `connected`: listener running and last payload age <= 30,000 ms.
- `sessionId`: current/latest session id or `null`.
- `warnings`: list of warning objects relevant to GSI/config.

### `gsi.status`

Params `{}`. Result: `GsiStatus`.

### `gsi.configure`

Params (all optional):

```json
{
  "cs2Dir": "/path/to/Counter-Strike Global Offensive",
  "cfgDir": "/explicit/path/to/game/csgo/cfg",
  "port": 3791,
  "sections": ["provider", "map", "map_round_wins", "round", "player_id", "player_state", "player_match_stats", "player_weapons"],
  "observerMode": false
}
```

- `cfgDir`: explicit directory receiving `gamestate_integration_Gegenschlag.cfg`.
- `cs2Dir`: CS2 install dir (`.../Counter-Strike Global Offensive`),
  `.../game/csgo`, `.../csgo`, or a `cfg` directory; resolved to the cfg
  directory. If neither `cfgDir` nor `cs2Dir` is passed, the previously
  configured directory or Steam/CS2 auto-discovery is used.
- `port`: `1..=65535`; `0` asks the OS for an ephemeral port (tests only;
  the actual bound port is written into the cfg and reported). Default
  persisted port is `3791`.
- `sections`: subset of `provider`, `map`, `map_round_wins`, `round`,
  `player_id`, `player_state`, `player_match_stats`, `player_weapons`,
  `player_position`, `phase_countdowns`, `allplayers_id`,
  `allplayers_state`, `allplayers_match_stats`, `allplayers_weapons`,
  `allplayers_position`, `allgrenades`, `bomb`, `tournamentdraft`.
  Default live-player sections: `provider`, `map`, `map_round_wins`, `round`,
  `player_id`, `player_state`, `player_match_stats`, `player_weapons`.
  Observer-only sections (`allplayers_*`, `allgrenades`, `bomb`,
  `phase_countdowns`, `player_position`) are only written when explicitly
  listed or `observerMode: true`.
- `observerMode`: if true, adds the observer-only sections to the selected
  sections (unless `sections` was explicitly supplied, in which case the
  explicit list wins plus observer additions? v0: explicit `sections` wins
  exactly; when `sections` is omitted and `observerMode` true, default live
  sections + observer sections are written).
- On success: generates a random auth token if none exists (persisted in
  `<dataDir>/gsi.json`, never returned/logged), writes the unique cfg using
  URI `http://127.0.0.1:<port>/`, timeout `5.0`, buffer `0.1`, throttle
  `0.1`, heartbeat `15.0`, no BOM, and (re)binds the listener as needed.
- Never writes/touches `gamestate_integration_demolab.cfg` or any other
  service cfg. Only `gamestate_integration_Gegenschlag.cfg` is managed.
- Result: `GsiStatus` plus `"changed": true|false` (whether cfg bytes or
  listener binding changed).
- Errors: `GSI_CFG_WRITE_FAILED`, `GSI_BIND_FAILED`, `INVALID_REQUEST`.

### `gsi.uninstall`

Params `{}`. Removes only `gamestate_integration_Gegenschlag.cfg` from the
resolved cfg directory (never other cfg files). Result: `GsiStatus` plus
`"removed": true|false`. Sets `requiresCs2Restart` if a file was removed.

### `economy.getState`

Params `{"sessionId": "..."}` (optional).

- Without `sessionId`: current live `EconomySnapshot`, or `null` before the
  first payload/session exists.
- With `sessionId`: replay snapshot for that stored session (same shape as
  `session.replay.snapshot`); `SESSION_NOT_FOUND` if missing.

### `manual.get`

Params `{"sessionId": "..."}` (optional, defaults to current session).
Result:

```json
{"sessionId": "20261225T101500000Z-ab12cd", "overrides": {}, "updatedAtMs": null}
```

When there is no current session/override file: `{"sessionId": null,
"overrides": {}, "updatedAtMs": null}`. Invalid/missing explicit `sessionId`
returns `SESSION_NOT_FOUND`/`SESSION_ID_INVALID`.

### `manual.set`

Params:

```json
{"sessionId": "...", "overrides": { "...": "ManualOverrides schema, replace semantics" }}
```

- `sessionId` optional (defaults to current session; no current session ->
  `INVALID_REQUEST`).
- `overrides` must be a JSON object (replace semantics: the stored override
  document becomes this object; use `{}` or `manual.clear` to clear).
- Persists `overrides.json` atomically under the session directory, rebuilds
  the effective `EconomySnapshot` (provenance/conflicts updated), emits
  `economy.snapshot`, and returns the updated `EconomySnapshot` as
  `result`.
- Shape errors return `INVALID_REQUEST`.

### `manual.clear`

Params `{"sessionId": "..."}` (optional). Clears overrides (`{}`), persists,
returns updated `EconomySnapshot`.

### `session.list`

Params `{}`. Result:

```json
{
  "sessions": [
    {
      "sessionId": "20261225T101500000Z-ab12cd",
      "mapName": "de_dust2",
      "mode": "competitive",
      "createdAtMs": 1766657000000,
      "updatedAtMs": 1766657699500,
      "lastPayloadAtMs": 1766657699500,
      "payloadCount": 12,
      "roundsSeen": 5,
      "localSteamId": "76561198000000001",
      "side": "CT",
      "endedAtMs": null,
      "rulesetVersion": "cs2-2025.12",
      "engineVersion": "0.1.0"
    }
  ]
}
```

Sessions are sorted newest-first (`createdAtMs` then `sessionId`). `side` is
the local anchor side (`CT`/`T`/null). `endedAtMs` is set when a session is
closed by a later session boundary/new session.

### `session.replay`

Params `{"sessionId": "..."}`. Loads `payloads.ndjson`, re-runs the same
derivation/economy pipeline deterministically, and returns:

```json
{
  "sessionId": "20261225T101500000Z-ab12cd",
  "meta": { "...": "SessionSummary shape (same as session.list entry)" },
  "payloadCount": 12,
  "snapshot": { "...": "EconomySnapshot derived from stored payloads" }
}
```

Errors: `SESSION_NOT_FOUND`, `SESSION_ID_INVALID`.

### `vision.status`

Params `{}`. Result (stub; no capture/OCR/models):

```json
{"available": false, "provider": "stub", "capabilities": []}
```

Future `vision.observation` events are reserved but not emitted in slice 1.

### `rules.get` (debug/info, optional)

Params `{}`. Result: `{rulesetVersion, sources, constants, prices, templates}`.

### `shutdown`

Params `{}`. Result `{"shuttingDown": true}`; engine flushes stdout and exits
0 after stopping the listener. stdin EOF does the same without a response.

## 3. `EconomySnapshot`

Every effective/derived/estimated value is wrapped in a **TrackedValue**:

```json
{"value": 3500, "source": "gsi", "confidence": "high", "assumptions": ["..."]}
```

- `value`: value or `null` when unknown.
- `source`: `"gsi" | "manual" | "vision" | "inferred" | "rules" | "unknown"`.
- `confidence`: `"high" | "medium" | "low" | "unknown"`.
- `assumptions`: optional array of strings (omitted when empty).
- Unknown is explicit: `{"value": null, "source": "unknown", "confidence": "unknown"}`.
- Merge precedence: GSI direct facts for the local player (and observed
  `allplayers`) > manual override > vision > inferred/rules. A manual value
  that conflicts with a direct GSI fact does not override it silently; the
  conflict is listed in `overrides.conflicts` and a warning may be emitted.

Snapshot top-level shape (additive/mutable in v0):

```json
{
  "rulesetVersion": "cs2-2025.12",
  "protocol": 0,
  "engineVersion": "0.1.0",
  "sessionId": "20261225T101500000Z-ab12cd",
  "seq": 4,
  "atMs": 1766657700000,
  "gsi": {
    "connected": true,
    "lastPayloadAtMs": 1766657699500,
    "payloadCount": 12,
    "payloadAgeMs": 500
  },
  "match": {
    "map": {"value": "de_dust2", "source": "gsi", "confidence": "high"},
    "mode": {"value": "competitive", "source": "gsi", "confidence": "high"},
    "phase": {"value": "live", "source": "gsi", "confidence": "high"},
    "round": {"value": 5, "source": "gsi", "confidence": "high"},
    "roundPhase": {"value": "live", "source": "gsi", "confidence": "high"},
    "score": {
      "ct": {"value": 3, "source": "gsi", "confidence": "high"},
      "t": {"value": 1, "source": "gsi", "confidence": "high"}
    },
    "lossStreak": {
      "ct": {"value": 0, "source": "gsi", "confidence": "high", "assumptions": ["from map.team_ct.consecutive_round_losses"]},
      "t": {"value": 1, "source": "gsi", "confidence": "high", "assumptions": ["from map.team_t.consecutive_round_losses"]}
    },
    "winTeam": {"value": null, "source": "unknown", "confidence": "unknown"},
    "bomb": {"value": "none", "source": "gsi", "confidence": "medium", "assumptions": ["round.bomb is not populated for live players with default sections"]}
  },
  "localPlayer": {
    "steamId": {"value": "76561198000000001", "source": "gsi", "confidence": "high"},
    "name": {"value": "alice", "source": "gsi", "confidence": "high"},
    "side": {"value": "CT", "source": "gsi", "confidence": "high"},
    "watching": {"value": false, "source": "gsi", "confidence": "high", "assumptions": ["watching=true means the player block is a spectated teammate/dead local player"]},
    "alive": {"value": true, "source": "gsi", "confidence": "high"},
    "health": {"value": 100, "source": "gsi", "confidence": "high"},
    "armor": {"value": 100, "source": "gsi", "confidence": "high"},
    "helmet": {"value": true, "source": "gsi", "confidence": "high"},
    "defuseKit": {"value": true, "source": "gsi", "confidence": "high"},
    "money": {"value": 3500, "source": "gsi", "confidence": "high"},
    "equipmentValue": {"value": 5000, "source": "gsi", "confidence": "high"},
    "roundKills": {"value": 0, "source": "gsi", "confidence": "high"},
    "roundHeadshotKills": {"value": 0, "source": "gsi", "confidence": "high"},
    "matchStats": {
      "value": {"kills": 5, "assists": 1, "deaths": 2, "mvps": 1, "score": 16},
      "source": "gsi",
      "confidence": "high"
    },
    "weapons": {
      "value": [
        {"name": "weapon_knife", "class": "knife"},
        {"name": "weapon_glock", "class": "pistol"}
      ],
      "source": "gsi",
      "confidence": "high"
    }
  },
  "team": {
    "side": {"value": "CT", "source": "gsi", "confidence": "high"},
    "players": [
      {
        "steamId": "76561198000000001",
        "name": {"value": "alice", "source": "gsi", "confidence": "high"},
        "source": "gsi",
        "side": {"value": "CT", "source": "gsi", "confidence": "high"},
        "alive": {"value": true, "source": "gsi", "confidence": "high"},
        "money": {"value": 3500, "source": "gsi", "confidence": "high"},
        "equipmentValue": {"value": 5000, "source": "gsi", "confidence": "high"},
        "buyTag": {"value": "full", "source": "inferred", "confidence": "low", "assumptions": ["heuristic from observed equipmentValue/loadout"]},
        "weapons": {"value": [{"name": "weapon_knife", "class": "knife"}, {"name": "weapon_glock", "class": "pistol"}], "source": "gsi", "confidence": "high"}
      }
    ],
    "knownPlayers": {"value": 1, "source": "gsi", "confidence": "high"},
    "unknownSlots": {"value": 4, "source": "inferred", "confidence": "medium", "assumptions": ["standard 5-player team; live GSI does not expose teammates without observer/allplayers sections"]},
    "averageMoney": {"value": null, "source": "unknown", "confidence": "unknown"},
    "equipmentValue": {"value": 5000, "source": "gsi", "confidence": "low", "assumptions": ["only local player observed"]},
    "buyTag": {"value": "full", "source": "inferred", "confidence": "low", "assumptions": ["single observed player; team average unknown"]}
  },
  "enemyTeam": {
    "known": {"value": false, "source": "unknown", "confidence": "unknown"},
    "estimatedAverageMoney": {"value": null, "source": "unknown", "confidence": "unknown"},
    "estimatedEquipmentValue": {"value": null, "source": "unknown", "confidence": "unknown"},
    "buyTag": {"value": "unknown", "source": "unknown", "confidence": "unknown"},
    "players": []
  },
  "projection": {
    "nextRound": {
      "roundNumber": {"value": 6, "source": "rules", "confidence": "high"},
      "isHalfStart": {"value": false, "source": "rules", "confidence": "high"},
      "startMoney": {"value": null, "source": "rules", "confidence": "high"},
      "ifWin": {
        "outcome": "win",
        "side": {"value": "CT", "source": "gsi", "confidence": "high"},
        "totalMoney": {"value": 6750, "source": "inferred", "confidence": "medium", "assumptions": ["uses current GSI money + projected income; unknown kill awards excluded"]},
        "lines": [
          {"code": "win.round", "label": "Round win (elimination/time)", "amount": {"value": 3250, "source": "rules", "confidence": "high"}, "assumptions": ["assumes elimination/time win; objective win pays 3500"]}
        ],
        "assumptions": ["kill awards/plant/defuse not observable from live GSI in slice 1"]
      },
      "ifLoss": {
        "outcome": "loss",
        "side": {"value": "CT", "source": "gsi", "confidence": "high"},
        "totalMoney": {"value": 4800, "source": "inferred", "confidence": "medium", "assumptions": ["uses current GSI money + projected loss income"]},
        "lines": [
          {"code": "loss.bonus", "label": "Loss bonus", "amount": {"value": 1400, "source": "inferred", "confidence": "medium"}, "assumptions": ["fallback initial loss estimate when half history is unknown"]}
        ],
        "assumptions": ["assumes loss with no plant/defuse context; CT team kill bonus not projected"]
      },
      "expected": {"value": null, "source": "unknown", "confidence": "unknown", "assumptions": ["no round outcome observed yet"]},
      "assumptions": ["projection is a rules-based estimate; unknown kill awards/objective details are called out per line"]
    },
    "ledger": [
      {
        "round": 4,
        "winner": {"value": "CT", "source": "gsi", "confidence": "medium", "assumptions": ["observed from round end/round_wins"]},
        "localSide": {"value": "CT", "source": "gsi", "confidence": "medium"},
        "localOutcome": {"value": "win", "source": "gsi", "confidence": "medium"},
        "observedMoneyDelta": {"value": null, "source": "unknown", "confidence": "unknown"},
        "estimatedIncome": {"value": null, "source": "unknown", "confidence": "unknown"},
        "notes": ["basic observed ledger entry; full per-player income breakdown follows in slice 2"]
      }
    ]
  },
  "suggestions": [
    {
      "id": "team-buy",
      "kind": "buy",
      "target": "team",
      "title": "Team buy guidance",
      "recommendation": {"value": "full_buy", "source": "inferred", "confidence": "low", "assumptions": ["based on observed local player money/equipment only; teammates unknown"]},
      "rationale": "Local player can afford a full buy; teammate economy is unknown.",
      "assumptions": ["teammate and enemy economy unknown"],
      "inputs": {"enemyBuyTag": {"value": "unknown", "source": "unknown", "confidence": "unknown"}}
    }
  ],
  "enemyEstimates": {
    "buyTag": {"value": "unknown", "source": "unknown", "confidence": "unknown"},
    "averageMoney": {"value": null, "source": "unknown", "confidence": "unknown"},
    "equipmentValue": {"value": null, "source": "unknown", "confidence": "unknown"},
    "assumptions": ["live GSI does not expose enemy economy; add a manual estimate to feed calculations"],
    "feedsInto": ["suggestions", "projection"]
  },
  "overrides": {
    "active": false,
    "updatedAtMs": null,
    "summary": {},
    "conflicts": []
  },
  "unknowns": [
    {"path": "enemyTeam.estimatedAverageMoney", "reason": "live GSI does not expose enemy economy", "hint": "Add a manual enemy estimate in the live UI"},
    {"path": "team.unknownSlots", "reason": "live GSI exposes only the local player by default", "hint": "Add manual teammate estimates or enable observer sections"}
  ],
  "warnings": []
}
```

Notes:

- `overrides.conflicts` entries: `{"path": "localPlayer.money", "gsi": 3500, "manual": 4000, "message": "GSI direct fact takes precedence; manual value is ignored for this field"}`.
- `projection.nextRound` always contains `ifWin` and `ifLoss` branches; `expected` is populated when the current round `phase == "over"` and `win_team` is known (selected branch with source `rules`/`inferred`). Half-start rounds report `startMoney` from rules and reset projection totals to start money.
- `projection.ledger` is a basic observed history in slice 1; slice 2 deepens per-player/per-round income recomputation.
- Additive alignment fields emitted in slice 1 (all `TrackedValue` unless
  noted): `localPlayer.buyTag` (manual or inferred loadout/affordability hint)
  and plain `localPlayer.notes` when supplied; `team.label`, `team.weapons`,
  `team.armor`, `team.helmet`, `team.defuseKit`, `team.alive` (manual or
  explicit unknown), plain `team.notes`, and `team.assumptions` array;
  `enemyTeam.side`, `enemyTeam.label`, `enemyTeam.weapons`, `enemyTeam.armor`,
  `enemyTeam.helmet`, `enemyTeam.defuseKit`, `enemyTeam.alive` (manual or
  explicit unknown), plain `enemyTeam.notes`, and `enemyTeam.assumptions`
  array; player/teammate entries carry plain `notes` when supplied. Manual
  team/enemy aggregate fields are surfaced with `source: "manual"`; GSI
  local/observed facts still take precedence and conflicts are listed in
  `overrides.conflicts` (including teammate/observed-player conflicts).
- `manual.set`/`manual.clear` return the **effective updated snapshot** with
  applied overrides, provenance and conflicts (the published fixture
  `slice1.jsonl` manual.set response now shows this consistently), and emit
  `economy.snapshot`.
- Enemy estimates from manual overrides are marked `manual`/`inferred` and referenced in `suggestions[].inputs`/`projection` inputs; they never overwrite direct GSI facts.
- Unknowns list must be shown explicitly by the UI; do not render `null` as `$0`.

## 4. Manual overrides schema (mutable/open)

`overrides` is an open JSON object; recognized fields below are applied by
the engine, unknown keys are preserved and returned by `manual.get`.

- `assumptions` accepts either a single string or an array of strings.
- `buyTag` accepts arbitrary lowercase tag strings (e.g. `full`, `half`,
  `force`, `eco`, `pistol`); common tags are classified internally where
  useful, and manual tags are surfaced as `manual` values.
- `team` and `enemyTeam` accept aggregate `label`, `side`, `weapons`,
  `armor`, `helmet`, `defuseKit`, `alive`, `notes` in addition to
  `averageMoney`/`equipmentValue`/`buyTag` (and `enemyTeam.players`), and they
  are surfaced in the effective snapshot; `localPlayer`/players accept
  `notes`.

```json
{
  "localPlayer": {
    "name": "alice",
    "side": "CT",
    "buyTag": "pistol",
    "notes": "local override note",
    "alive": true,
    "health": 100,
    "armor": 100,
    "helmet": true,
    "defuseKit": false,
    "money": 4200,
    "equipmentValue": 5100,
    "weapons": ["weapon_m4a1_silencer"],
    "buyTag": "full"
  },
  "teammates": {
    "76561198000000002": {
      "name": "bob",
      "side": "CT",
      "alive": true,
      "money": 4000,
      "equipmentValue": 5000,
      "buyTag": "full",
      "armor": 100,
      "helmet": true,
      "defuseKit": false,
      "weapons": ["weapon_m4a1"]
    }
  },
  "team": {
    "label": "Stack",
    "side": "CT",
    "averageMoney": 4200,
    "equipmentValue": 5000,
    "buyTag": "full",
    "weapons": ["weapon_m4a1"],
    "armor": 100,
    "helmet": true,
    "defuseKit": true,
    "alive": true,
    "notes": "team estimate"
  },
  "enemyTeam": {
    "label": "Enemy",
    "side": "T",
    "averageMoney": 4500,
    "equipmentValue": 5100,
    "buyTag": "full",
    "weapons": ["weapon_ak47"],
    "armor": 100,
    "helmet": true,
    "defuseKit": false,
    "alive": true,
    "notes": "estimated from buy pattern",
    "players": {
      "enemy-1": {"name": "enemy-1", "money": 4500, "equipmentValue": 5100, "buyTag": "full"}
    }
  },
  "notes": "enemy saved last round",
  "assumptions": ["enemy economy guessed from previous round"]
}
```

Semantics:

- Local player fields: GSI direct value wins; manual value used when GSI
  value is unavailable/unknown; differing manual value recorded as conflict.
- `teammates` entries (keyed by SteamID or label) add/override team players
  not directly observed; if the same player is directly observed by GSI, GSI
  wins with conflict recording.
- `enemyTeam` feeds `enemyTeam` estimates and suggestion/projection inputs as
  `manual`/`inferred` values.
- `notes`/`assumptions` are displayed in provenance/override summary.

## 5. Local data directory and session store

Data dir resolution: `--data-dir <dir>` > `GEGENSCHLAG_DATA_DIR` env >
`<user data>/gegenschlag` (`$XDG_DATA_HOME/gegenschlag` or
`~/.local/share/gegenschlag` on Linux; `%APPDATA%\gegenschlag` on Windows;
`~/Library/Application Support/gegenschlag` on macOS).

```text
<dataDir>/
  gsi.json                       # persisted listener/cfg settings + auth token (never logged/returned)
  sessions/
    <sessionId>/
      meta.json                  # format: 0, timestamps, map/mode/counts/summary
      payloads.ndjson            # append-only raw payload log {seq, receivedAtMs, raw}
      overrides.json             # manual override document (atomic writes)
      events.ndjson              # optional derived event log
      latest.json                # optional derived resume snapshot
```

- Session IDs: sortable local timestamp + random suffix, safe charset
  `[A-Za-z0-9_-]`, e.g. `20261225T101500000Z-ab12cd`.
- Session boundaries: first payload; map name/mode change; warmup -> live for
  a new match; `gameover` followed by a new warmup/payload; or a new match
  after gameover.
- Raw payload log line: `{"seq": 1, "receivedAtMs": 1766657699500, "raw": { ... }}`.
  The GSI `auth` block is stripped before persistence/derivation so tokens
  are never written to session files.
- Writes to `meta.json`, `overrides.json`, `latest.json`, `gsi.json` use
  atomic tmp+rename writes. `payloads.ndjson`/`events.ndjson` are appended
  and flushed.
- `meta.json` contains: `format` (0), `sessionId`, `mapName`, `mode`,
  `createdAtMs`, `updatedAtMs`, `lastPayloadAtMs`, `payloadCount`,
  `roundsSeen`, `localSteamId`, `side`, `endedAtMs`,
  `rulesetVersion`, `engineVersion`.
- Bounded raw queue: listener responds HTTP 2xx before disk I/O; if the
  bounded queue overflows, payloads are dropped/coalesced with a warning
  (never blocking CS2). No hidden retries or network calls.

## 6. Engine CLI

```text
gegenschlag-engine [OPTIONS]

--help, -h                 Print help and exit
--version, -V              Print version and exit
--stdio                    Speak NDJSON protocol on stdin/stdout (default)
--data-dir <dir>           Data directory (default: env/platform user data)
--cs2-dir <dir>            CS2 install/game dir used to resolve cfg dir
--csgo-dir <dir>           Explicit csgo/cfg dir (same as --cs2-dir alias for cfg resolution)
--config <path>            Explicit path to gamestate_integration_Gegenschlag.cfg
--port <u16>               GSI listener port (default 3791; 0 = ephemeral)
--no-auth                  Test/fixture mode: accept GSI payloads without auth token (never exposed over protocol; default auth required)
--listen-only              Run only the GSI listener (dev diagnostics; no stdio protocol)
--selftest                 Run internal self-test and exit
```

Default startup starts the loopback listener on the configured/default port;
the unique cfg is only written by `gsi.configure` (or when `--config`/`--cs2-dir`/`--csgo-dir` is provided? v0: CLI resolves cfg dir but still requires `gsi.configure` to write). If the default port is busy at startup, the engine keeps running (`running:false`) and reports a warning; `gsi.configure` can retry a port.

## 7. Protocol changes log

- 2026-12-25: initial protocol v0 contract published with slice 1 fixture.
- 2026-12-25: slice 1 engine implementation landed against the published v0
  contract with no breaking field/method changes. Clarifications: fixture
  numeric/string values (e.g. suggestion labels, timestamps, ids) are
  illustrative while field names/shapes are the contract; `--no-auth` is CLI
  test/fixture-only and never exposed over the protocol; failed
  `gsi.configure` bind leaves any previous listener/running cfg intact; the
  GSI `auth` block is stripped from persisted raw payloads/session files;
  `sessionId` on `manual.set` must be the active session (historical sessions
  are read-only in slice 1).
- 2026-12-25: DemoLab live-economy alignment pass (non-breaking, additive):
  fixed fixture `slice1.jsonl` so the `manual.set` response (and replay
  snapshot) shows the effective overridden snapshot with
  `overrides.active: true`, manual provenance and `localPlayer.money`
  conflict; engine now accepts `assumptions` as string or array and arbitrary
  lowered `buyTag` strings; team/enemy aggregate manual fields
  (`label`, `side`, `weapons`, `armor`, `helmet`, `defuseKit`, `alive`,
  `notes`) and local/player `notes` are surfaced additively with tracked
  provenance; teammate/observed-player conflicts are merged into
  `overrides.conflicts`; `GsiStatus.observerMode` added; `UNKNOWN_METHOD`
  message is `Unknown method: <name>`. No methods/events renamed.

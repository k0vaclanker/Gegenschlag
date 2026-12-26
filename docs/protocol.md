# Gegenschlag engine NDJSON protocol v0 (unstable)

Status: **slice 3 (OBS display capture) contract, protocol `0`, intentionally
malleable.** No backwards compatibility is promised; engine and DemoLab update
together at relay checkpoints. Keep field additions additive where practical
and record breaking changes in this file/commit messages. Slice 3 extends the
slice-2 contract additively with a clean OBS Studio display-capture subsystem
(capture status/preflight/configure/start/stop/screenshot/frames/frame.get,
capture status/frame events, `engine.status.capture`,
`session.replay.captureFrames`); see [`obs-capture.md`](obs-capture.md) for
architecture/runbook/research. Slice-1 fixture [`slice1.jsonl`](../fixtures/protocol/slice1.jsonl)
remains the historical checkpoint; slice-2 transcript is
[`slice2.jsonl`](../fixtures/protocol/slice2.jsonl); slice-3 capture transcript
is [`slice3.jsonl`](../fixtures/protocol/slice3.jsonl).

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
| `CAPTURE_CONFIG_INVALID` | Invalid capture configuration/params |
| `CAPTURE_ALREADY_RUNNING` | `capture.start`/`capture.configure` requested while capture is running/connected |
| `CAPTURE_HLAE_DETECTED` | Clean-game preflight detected known HLAE markers and `requireCleanGame` is true |
| `CAPTURE_OBS_NOT_FOUND` | Managed-mode OBS executable could not be resolved |
| `CAPTURE_OBS_CONFIG_FAILED` | Isolated OBS config directory/files could not be prepared/written |
| `CAPTURE_OBS_LAUNCH_FAILED` | Managed OBS process failed to spawn/exit during startup |
| `CAPTURE_OBS_CONNECT_FAILED` | OBS WebSocket connect/Hello/Identified failed |
| `CAPTURE_OBS_AUTH_FAILED` | OBS WebSocket authentication failed/missing password |
| `CAPTURE_OBS_PROTOCOL_ERROR` | OBS WebSocket protocol/timeout error |
| `CAPTURE_OBS_REQUEST_FAILED` | OBS rejected a WebSocket request (request status code/comment in details) |
| `CAPTURE_UNSAFE_SOURCE` | Existing/configured OBS source kind is not an allowed display-capture kind (e.g. `game_capture`) |
| `CAPTURE_DISPLAY_NOT_FOUND` | Configured `displayIndex` not available/enabled in OBS |
| `CAPTURE_FORMAT_UNSUPPORTED` | Configured image format not supported by OBS |
| `CAPTURE_SOURCE_KIND_UNSUPPORTED` | Configured display-capture source kind not available in this OBS build |
| `CAPTURE_PLATFORM_UNSUPPORTED` | Managed launch unsupported on this platform (macOS in this slice) |
| `CAPTURE_NOT_RUNNING` | Capture not started/connected |
| `NO_ACTIVE_SESSION` | On-demand/frame query needs an active GSI session (or explicit existing `sessionId`) |
| `CAPTURE_SCREENSHOT_FAILED` | Screenshot request failed/malformed |
| `CAPTURE_IMAGE_INVALID` | Returned screenshot bytes invalid/undecodable/dimension parse failed |
| `CAPTURE_STORE_FAILED` | Frame file/manifest storage failure |
| `FRAME_NOT_FOUND` | Requested capture `frameId` not in the session manifest |
| `FRAME_FILE_MISSING` | Manifest entry exists but frame file unreadable/missing |
| `CAPTURE_IO_FAILED` | Underlying capture I/O failure |

### Events

Asynchronous push messages have no `id`:

```json
{"event": "economy.snapshot", "seq": 42, "params": { ... }}
```

- `seq` is a global monotonically increasing event counter (starts at 1).
- `params` is the event payload.
- Events emitted in slice 1: `gsi.status`, `economy.snapshot`, `warning`.
- Slice 3 additive events: `capture.status` (params = `CaptureStatus`, emitted on
  start/stop/configure/error state changes) and `capture.frame` (params =
  `FrameRecord`, emitted for each persisted frame). Capture warnings/errors use
  the existing `warning` event with `CAPTURE_*`/`OBS_*` codes; warning messages
  never contain passwords/tokens.
- `economy.snapshot` and `gsi.status` are coalesced/throttled (snapshots at
  most ~5 Hz / 200 ms window on payload activity; manual changes are applied
  immediately to pull state and emitted on the same throttled stream). UI
  should render the latest event and can also pull with `economy.getState`.
- `warning` params: `{"code": "GSI_CFG_RESTART_NEEDED"|"GSI_AUTH_REJECTED"|"GSI_MALFORMED_PAYLOAD"|"GSI_BIND_FAILED"|"SESSION_STORE_DROPPED"|"CAPTURE_HLAE_DETECTED"|"CAPTURE_OBS_AUTH_FAILED"|"CAPTURE_MANIFEST_RECOVERED"|"OBS_VERSION_UNEXPECTED"|..., "message": "...", "details": {...}?}`. Nonfatal; never contains tokens/secrets/passwords.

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
  "features": ["gsi", "sessions", "economy-ledger", "suggestions", "manual-overrides", "vision-stub", "rules-parity", "replay-frames", "enemy-priors", "calibration", "enemy-economy", "obs-capture", "economy-foundation", "economy-forecast", "economy-observations", "economy-adaptive", "economy-smoothing"],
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
  "calibration": {"version": "calibration-2025.12", "source": "builtin", "rulesetVersion": "cs2-2025.12", "priceTableVersion": "cs2-prices-2025.12"},
  "retention": {"maxSessions": null},
  "gsi": { "...": "GsiStatus, see below" },
  "capture": { "...": "CaptureStatus, see capture.status below" },
  "session": {"currentSessionId": "20261225T101500000Z-ab12cd", "sessionCount": 3},
  "warnings": [{"code": "GSI_CFG_RESTART_NEEDED", "message": "Restart CS2 to load the GSI config"}]
}
```

`engine.status.capture` is the same object as `capture.status` (additive slice 3).
`retention.maxSessions` is `null` unless the optional
`GEGENSCHLAG_MAX_SESSIONS=<n>` environment seam is set (oldest ended stored
sessions are pruned when a new session is created; a warning
`SESSION_RETENTION_PRUNED` is emitted). `calibration.source` reports `builtin`
or the applied local calibration path.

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

### `economy.estimate` (additive slice 5)

Params `{ "sessionId"? string, "subjects"?: [...] , "strategy"?: string,
"options"?: EstimateOptions }` for the active session (historical sessions are
read-only; `SESSION_NOT_FOUND`/`SESSION_ID_REQUIRED` style errors on mismatch).
Subjects accept string shortcuts `"ownTeam"`, `"enemyTeam"`, `"localPlayer"` or
tagged objects `{"kind":"team","side":"CT"}` /
`{"kind":"player","side":"T","playerId":"..."}` (default own+enemy teams).

Result: `{sessionId, round, estimates: [EconomyEstimate...], evidence,
assumptions, unknowns, versions}`. Each `EconomyEstimate` contains
`subject`, `resolved` (concrete `team`/`player`), `round`, `phase`, `metrics`
(named `NumericEstimate`: `point/low/high/median/stdDev/nominalCoverage/
quantiles/source/confidence/basis/assumptions`), `tags` (`CategoricalEstimate`
with normalized `distribution`), optional `players`, `source`, `confidence`,
`basis` (`deterministic_rules|direct_observation|calibrated_prior|speculative|
unknown`), `evidence`, `versions`, `method`, `intervalNominalCoverage`,
`assumptions` and explicit `unknowns`. Available estimators are exposed by
`economy.strategy` (default `generic-rules`; legacy adapters
`enemy-economy-particle`, `enemy-economy-intervals`, `static-prior`).

### `economy.forecast` (additive slice 5)

Params `{ "sessionId"?, "subjects"?, "strategy"?, "estimateOptions"?,
"options"?: ForecastOptions }`. `ForecastOptions`:
`{horizon?: 1, scenarios?: [{label, probability?, winner, planted?, defused?,
exploded?, basis?, assumptions?}], defaultWinProbability?,
defaultObjectiveProbability?, futureStepScenarios?, futureOutcomeModel?:
"calibrated"|"speculative", expectedIntervalMode?:
"quantile_mixture"|"envelope", useForecastIntervalCalibration?: true,
includeNextBuy?, intervalLowQuantile?, intervalHighQuantile?}`. When the
current round outcome is observed (public `win_team`/round over or ingested
outcome), a single `observed_outcome` branch is produced; otherwise explicit
scenarios or calibrated/default win/loss × objective/elimination branches are
used. Unobserved future outcomes use explicit `futureStepScenarios` when
supplied, then explicit `defaultWinProbability`/`defaultObjectiveProbability`,
then the embedded/overlaid calibrated future-outcome model
(`future-outcome-2025.12.2`; target win probability from causal public context
plus estimated target **and opponent** pre-buy/equipment absolute, bucket-
relative and differential features; winner-side objective probability from
round-end objective labels; and winner-side planted-given-non-objective
probability; basis `calibrated_prior`), then 0.5/0.3 speculative defaults when
disabled or unavailable. When a calibrated elimination branch has a
non-negligible planted probability it splits into
`target_*_elimination_planted` / `target_*_elimination_no_plant` branches
(5 branches per node in typical T-side cases; objective branches keep bomb
flags), preserving normalized scenario probabilities. Opponent team estimates
supplied in `estimates` are propagated alongside the target subject through
recursive scenarios when the model consumes opponent features. `horizon` is supported in `1..=4`: horizon 1 is the next-round
forecast; horizon `h > 1` recursively propagates through `h - 1` future
unobserved round outcomes (step `h` outcome is round `from_round + h - 1`
producing target round `from_round + h`), preserving exact deterministic rules
(half/OT resets, loss ladder, rewards, caps) conditioned on each path.
`horizon > 1` requires `includeNextBuy=true` (next-round purchases are needed
to propagate later rounds).

Result: `{sessionId, fromRound, forecasts: [EconomyForecast...], evidence,
assumptions, unknowns, versions}`. Each `EconomyForecast` has `subject`,
`resolved`, `fromRound`, `targetRound`, `horizon`, `branches` (each with
`scenario`, `metrics` including `nextRoundPreBuyMoney`/`nextPreBuyMoney`/
`nextRoundPostBuyMoney`/`nextRoundSpent`/`nextRoundEquipValue`/`roundEndCash`,
`tags`, optional `players`, provenance/basis/assumptions/unknowns), optional
`expected` (only when every branch has a probability; mixture point with a
probability-weighted quantile-mixture interval by default, nominal coverage
from `intervalLowQuantile`/`intervalHighQuantile`; or conservative branch
envelope in `envelope` mode; quantile intervals apply the versioned
`forecast-interval-calibration-2025.12.2` conformal fixture by default),
optional `horizonSteps` (per-step
`step/targetRound/branches/expected/assumptions/unknowns` slices when
`horizon > 1`; terminal branches mirror `horizonSteps[horizon-1]`), optional
`outcomeModelVersion` (present when the calibrated future-outcome model
supplied probabilities), `evidence`, `versions`, `method`, `adaptiveContext`,
`assumptions` and `unknowns`. Multi-round branch `scenario.probability` is the
joint path probability; each branch carries explicit `basis`
(`deterministic_rules` / `calibrated_prior` / `direct_observation` /
`speculative`).

### `economy.smooth` (additive post-match, non-causal)

Pure/stateless post-match team/player-economy smoothing over saved/completed
rounds. Params `{"rounds": [{round, teamIncome, incomeSigma?, preReset?,
observedPostBuy?, observationSigma?, spendRatioMean, spendRatioSigma,
spendSigmaFloor?, preBuyPrior?, preBuyPriorSigma?, postBuyPrior?,
postBuyPriorSigma?, players?: [{playerId?, name?, income, incomeSigma?,
preReset?, observedPostBuy?, observationSigma?, spendRatioMean,
spendRatioSigma, spendSigmaFloor?, preBuyPrior?, preBuyPriorSigma?,
postBuyPrior?, postBuyPriorSigma?}...]}...], "config"?: {gridStep?, maxCash?,
intervalLowQuantile?, intervalHighQuantile?, initialPreMean?,
initialPreSigma?, useIntervalCalibration?, intervalCalibration?,
playerParticles?, playerTrajectories?, playerCashCap?, playerSeed?}}`. Inputs
must be strictly increasing rounds; each half/OT segment starts with `preReset`
(or the first round uses `preBuyPrior` or `initialPreMean`). Optional
`preBuyPrior`/`postBuyPrior` are causal particle/posterior team totals fed as
Gaussian state priors/pseudo-observations (with positive sigma). When every
round supplies a non-empty `players` list (1..=5 consistent players), the
smoother dispatches to the player-aware path with exact per-player `$16k` caps,
per-player income/attribution and per-player observations/priors: team
snapshot/prior rounds use a deterministic seeded particle filter with shared
team spend factor and ancestral/FFBS smoothing
(`player_particle_smoother_v1`); per-player snapshot rounds use factored
independent per-player exact grid DP (`player_factored_grid_smoother_v1`) and
aggregate team bands by independence quadrature. Team-level input remains the
default (`team_grid_map_smoother_v1`). Outputs derive observable
`evidenceClass` (`prior_only`/`observed`/`interpolated`), `statePrior`,
`exactPlayerCaps`, optional per-round `players` (same band shape plus
`income`/`hasObservation`/`unknownSlot`), and apply the versioned
`smoothing-interval-calibration-2025.12.2` conformal fixture by default
(disable with `useIntervalCalibration:false`; exact resets/zero-width bands are
never widened and player/team bands are clamped to physical caps). Returns
`{postMatch: true, causal: false, method, version, playerMode,
exactPlayerCaps, rounds: [{round, preBuyMoney, postBuyMoney, spent, endCash
(point/low/high), teamIncome, hasObservation, postMatch, causal, method,
version, intervalNominalCoverage, evidenceClass, statePrior, players?,
exactPlayerCaps, assumptions}]}`. Every output is explicitly marked
post-match/non-causal and does not mutate live session state. For persisted
sessions use additive `session.smooth` below (deterministic replay from
stored raw payloads/observations/manual overrides); `economy.smooth` remains
the stateless caller-supplied-input path.

### `economy.observe` (additive slice 5)

Params `{ "sessionId"?, "batches"?: [EconomyObservationBatch...],
"visionBatches"?: [{round, moment?, batch: ObservationBatch}] }` (active
session only; at most 64 batches; at least one batch/visionBatch required).

`EconomyObservationBatch`:
```json
{
  "batchId": "unique-batch-id",
  "round": 5,
  "moment": "freeze_end",
  "observedAtMs": 1766657700000,
  "source": "gsi|manual|vision|inferred|rules|unknown",
  "channel": "gsi_scoreboard",
  "confidence": 0.95,
  "observations": [
    {"type": "public", "mapName": "de_dust2", "localSide": "CT", "scoreCt": 3, "scoreT": 1, "...": "..."},
    {"type": "roster", "playerId": "...", "name": "...", "side": "CT", "confidence": 0.9},
    {"type": "playerState", "moment": "freeze_end", "playerId": "...", "side": "CT",
     "money": 3500, "equipmentValue": 5000, "preBuyMoney": 4000, "spent": 500,
     "weapons": [], "source": "gsi", "confidence": 1.0},
    {"type": "scoreboardRow", "moment": "freeze_end", "playerId": "...",
     "side": "T", "kills": 2, "deaths": 1, "money": 2400,
     "equipmentValue": 3200, "source": "vision", "confidence": 0.9},
    {"type": "kill", "attackerName": "a", "victimName": "b", "weapon": "ak47",
     "headshot": false, "teamkill": false, "suicide": false, "source": "vision", "confidence": 0.9},
    {"type": "bomb", "kind": "planted|defused|exploded|dropped|pickedUp",
     "playerId": "...", "site": "A", "source": "vision", "confidence": 0.8},
    {"type": "roundOutcome", "winner": "CT", "planted": true, "defused": true,
     "exploded": false, "planterId": "...", "defuserId": "...", "source": "gsi", "confidence": 1.0},
    {"type": "nameMention", "text": "...", "source": "vision", "confidence": 0.7}
  ]
}
```
The `type` discriminator avoids collision with `bomb.kind`. Observations are
validated/bounded/deduped; identities are resolved conservatively; conflicts
surface in ledger/rejection summaries. `visionBatches` are converted with the
same normalized adapter as `ingest_vision_batch` (killfeed/scoreboard/bomb/name
mention). Optional `preBuyMoney`/`spent` fields activate the bounded online
behavior overlay when present.

Response result: `{sessionId, reports: [IngestReport...], summary:
ObservationSummary, adaptivePolicy, behaviorOverlay, updatesScored, snapshot}`.
Persists accepted batches to `observations.ndjson`; trusted GSI/vision
rows update the online contextual bandit and persist `adaptive_policy.json`;
emits `economy.observation` then `economy.snapshot`. Duplicate batch ids and
observations are suppressed; low-confidence/malformed inputs are rejected
without mutating facts.

### `economy.strategy` (additive slice 5)

Params `{}`. Result: `{defaultEstimator, defaultForecaster, estimators:
[StrategyDescriptor...], forecasters: [...], adaptivePolicy: AdaptivePolicySummary,
behaviorOverlay: OnlineBehaviorOverlaySummary|null, observationSummary:
ObservationSummary|null, selectedArms}`.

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
  "snapshot": { "...": "EconomySnapshot derived from stored payloads" },
  "summary": {
    "sessionId": "20261225T101500000Z-ab12cd",
    "mapName": "de_dust2",
    "mode": "competitive",
    "payloadCount": 12,
    "frames": 12,
    "events": 34,
    "localSide": "CT",
    "rulesetVersion": "cs2-2025.12",
    "calibrationVersion": "calibration-2025.12",
    "rounds": {
      "roundsObserved": 5,
      "wins": 3,
      "losses": 2,
      "totalEstimatedIncome": {"value": 16000, "...": "TrackedValue"},
      "totalObservedMoneyDelta": {"value": 15000, "...": "TrackedValue"}
    }
  },
  "frames": [
    {
      "seq": 1,
      "receivedAtMs": 1766657699500,
      "map": "de_dust2",
      "mode": "competitive",
      "mapPhase": "live",
      "round": 5,
      "roundPhase": "live",
      "winner": null,
      "bomb": "none",
      "scoreCt": 3,
      "scoreT": 1,
      "localSteamId": "76561198000000001",
      "localSide": "CT",
      "localAlive": true,
      "localWatching": false,
      "localMoney": 3500,
      "localEquipmentValue": 5000,
      "events": ["payload.received", "round.started"]
    }
  ],
  "events": [
    {"type": "session.created", "atMs": 1766657699500, "sessionId": "20261225T101500000Z-ab12cd"},
    {"type": "payload.received", "seq": 1, "receivedAtMs": 1766657699500, "map": "de_dust2", "round": 5, "mapPhase": "live", "roundPhase": "live"},
    {"type": "round.recorded", "payloadSeq": 2, "receivedAtMs": 1766657700000, "round": 5, "detail": "CT", "winner": "CT", "bomb": "defused"}
  ],
  "rounds": [ { "...": "same LedgerEntry array as snapshot.projection.ledger" } ],
  "captureFrames": [ { "...": "FrameRecord array from capture/manifest.json (additive slice 3)" } ],
  "postMatchSmoothing": {
    "available": true, "postMatch": true, "causal": false,
    "method": "player_factored_grid_smoother_v1", "version": "...",
    "side": "CT", "playerMode": true, "exactPlayerCaps": true,
    "roundCount": 4, "latestRound": { "...": "latest SmoothedTeamRound" },
    "versions": { "rulesetVersion": "cs2-2025.12" }, "unknownCount": 0
  }
}
```

- `frames` has one deterministic frame per stored payload in `seq` order
  (malformed/corrupt stored entries are skipped with a
  `REPLAY_PAYLOAD_SKIPPED` warning, not fatal).
- `captureFrames` is the session's capture manifest frames (empty when capture
  was not used; corrupt manifest adds `CAPTURE_MANIFEST_INVALID` warning).
- `events` is recomputable from the stored payloads and matches the live
  `events.ndjson` derivation (session.created, payload.received, transition
  events such as `round.started`/`half.start`/`round.over`/`bomb.planted`/
  `round.recorded`/`spectating.started`, and `session.ended` when ended).
  `events.ndjson` contains only payload-derived events; override state lives in
  `overrides.json`.
- Replay uses the same active rules/calibration model and stored
  `overrides.json` as live snapshots (historical sessions are read-only for
  mutations).
- `postMatchSmoothing` is an additive deterministic compact summary from the
  same saved-session smoothing path as `session.smooth` (default side/options,
  full completed-round sequence). When no completed rounds exist it is
  `{"available": false, "postMatch": true, "causal": false, "reason": "..."}`
  and does not fail replay.

Errors: `SESSION_NOT_FOUND`, `SESSION_ID_INVALID`.

### `session.smooth` (additive post-match, non-causal)

Deterministic post-match smoothing over a persisted session
(`<dataDir>/sessions/<sessionId>/`), deriving per-round inputs from raw GSI
payloads, derived completed rounds, normalized observation ledger
(`observations.ndjson`), manual overrides (`overrides.json`) and optional
caller inputs. Pure/read-only: no session mutation, no events; any existing or
historical session can be smoothed (does not require an active live session).

Params:

```json
{
  "sessionId": "20261227T120000000Z-syn006",
  "side": "CT",
  "subject": {"kind": "team", "side": "CT"},
  "rounds": {"from": 1, "to": 4},
  "options": {
    "useLedgerObservations": true,
    "useRawSnapshots": true,
    "includeManualObservations": true,
    "playerMode": "auto",
    "playerAttribution": "observed",
    "causalPrior": "prefix",
    "teamObservationSigma": 450,
    "playerObservationSigma": 250,
    "manualObservationSigma": 1000,
    "callerObservationSigma": 250
  },
  "priors": [
    {"round": 2, "preBuyPrior": 19000, "preBuyPriorSigma": 1500,
     "postBuyPrior": 6000, "postBuyPriorSigma": 1500}
  ],
  "observations": [
    {"round": 2, "teamPostBuy": 12000, "teamSigma": 450,
     "players": [{"name": "alice", "postBuy": 3000, "sigma": 250}]}
  ],
  "config": {"gridStep": 250, "useIntervalCalibration": true}
}
```

- `sessionId` defaults to the active session id when omitted; `side` (`CT`/`T`)
  or `subject` (same subjects as `economy.estimate`, resolved from persisted
  perspective) selects the target side; conflict or unresolvable side returns
  `INVALID_REQUEST`. `rounds` defaults to all completed recorded rounds;
  accepts an array of round numbers or `{from?, to?}`; selection filters
  returned `rounds`/`inputs` but smoothing always uses the full completed
  session sequence/segments (list entries must name completed rounds; unknown
  selection returns `INVALID_REQUEST`).
- Input derivation (all outputs remain `postMatch: true, causal: false`):
  - Round outcome/income: derived completed rounds + normalized ledger
    `roundOutcome`/`kill`/bomb observations supply winner/reason/planted/
    defused/planter/defuser/kills; rules compute team/player income,
    half/OT resets, loss bonus, planter/defuser/T-defused/CT bonuses and kill
    awards. Unobserved killfeed/T-death facts are explicit `unknowns` with
    modeled `incomeSigma` rather than fabricated certainty.
  - Post-buy snapshots: first live GSI player blocks (local/spectated/
    `allplayers`) from persisted payloads; normalized ledger scoreboard/player
    rows with post-buy money; static manual player/team money as weak fallback
    when direct observations are absent; optional caller `observations`
    override (source `caller`). Explicit precedence: caller > raw GSI >
    ledger GSI > manual static > ledger vision/inferred. Default modeled
    sigmas: team `$450`, player `$250`, manual `$1000` (all configurable;
    values are measurement-noise assumptions, not observation accuracy claims).
  - `useLedgerObservations`/`useRawSnapshots`/`includeManualObservations`
    toggle these evidence classes independently.
  - `playerMode`: `auto` (default) uses the player-aware smoother when a
    non-empty side roster and per-player observations exist; `team` forces the
    team grid; `player` forces player mode. Known roster slots (from raw
    GSI/ledger/manual/caller identities, max 5) are padded to 5 slots with
    explicit anonymous `unknownSlot: true` slots carrying residual team income
    and static priors; `unknownSlots` reports the count. Known slots keep
    observed identities/income/attribution; `playerAttribution:"anonymous"`
    equalizes income across slots.
  - Spend-ratio priors come from the model's calibrated static bucket fixture
    (`roundBucket` side bucket) or caller prior overrides.
  - `causalPrior`: `prefix` (default) feeds causal pre-buy/post-buy/spent
    predictions computed from prefix-replayed tracker + observation batches
    (rounds `< r` only, strategy `generic-rules`) as Gaussian state priors and
    ratio prior; `none` disables automatic causal priors; caller `priors`
    (round-scoped, explicit sigmas required for supplied points) are always
    applied and override prefix values. A mid-half start without reset/prior
    falls back to a static bucket start prior with an explicit assumption.
- Config is `TeamSmoothingConfig` (`gridStep`, `maxCash`, interval quantiles,
  `initialPreMean/Sigma`, `useIntervalCalibration`, `intervalCalibration`,
  `playerParticles`, `playerTrajectories`, `playerCashCap`, `playerSeed`).
- Result shape:

```json
{
  "sessionId": "...", "postMatch": true, "causal": false, "deterministic": true,
  "side": "CT", "method": "player_factored_grid_smoother_v1",
  "version": "economy-postmatch-player-factored-2025.12.1",
  "playerMode": true, "exactPlayerCaps": true,
  "roster": [{"playerId": "...", "name": "alice", "sources": ["raw_gsi", "ledger_scoreboard"]}],
  "knownPlayers": 5, "unknownSlots": 0, "distinctKnownPlayers": 5,
  "segments": [{"index": 0, "fromRound": 1, "toRound": 4, "roundCount": 4,
    "playerMode": true, "exactPlayerCaps": true, "method": "...", "version": "...",
    "knownPlayers": 5, "unknownSlots": 0, "roster": ["..."]}],
  "selection": {"mode": "range", "from": 1, "to": 4, "rounds": [1, 2, 3, 4]},
  "availableRounds": [1, 2, 3, 4],
  "causalPriorSource": "prefix_rules",
  "versions": {"smoothingMethod": "...", "smoothingVersion": "...",
    "intervalCalibrationVersion": "smoothing-interval-conformal-2025.12.2",
    "rulesetVersion": "cs2-2025.12", "calibrationVersion": "...",
    "behaviorVersion": "...", "modelSource": "..."},
  "evidence": {"sources": ["raw_gsi", "ledger_vision"], "rawPayloadCount": 12,
    "ledgerBatchCount": 3, "recordedRounds": 4, "selectedRounds": 4,
    "causalPriorRounds": 4, "callerPriorRounds": 0, "manualOverrideActive": false},
  "inputs": [{"round": 1, "teamIncome": 17800, "incomeSigma": 738,
    "incomeBasis": ["win reward $3500 x5 (objective)", "defuser bonus $300"],
    "preReset": 4000, "teamObservation": null,
    "playerObservations": [{"slot": 0, "playerId": "...", "name": "alice",
      "known": true, "postBuyMoney": 50, "sigma": 250, "source": "raw_gsi",
      "confidence": 1.0, "moment": "first_live"}],
    "prior": {"source": "prefix_rules", "...": "..."},
    "spendRatioMean": 0.8375, "spendRatioSigma": 0.3121, "playerMode": true}],
  "rounds": [ { "...": "SmoothedTeamRound (same shape as economy.smooth)" } ],
  "assumptions": ["..."],
  "unknowns": [{"path": "session.smooth.inputs", "reason": "..."}]
}
```

Semantics for multi-half/OT sessions: smoothing segments are split at half/OT
resets (`round 1/13/25/28/31...`) because CS2 sides swap rosters at halves and
economy resets decouple segments. Each segment builds its own roster (must be
<=5) and runs independently; results are merged in round order. Per-segment
metadata is returned in `segments[]`; top-level `knownPlayers`/
`unknownSlots` are the maximum over segments (not a sum) and
`distinctKnownPlayers`/`roster` cover the union of identities seen. If segment
methods/versions differ, top-level `method`/`version` are explicit
`mixed_segment_methods`/`mixed_segment_versions`.

Errors: `SESSION_ID_INVALID`, `SESSION_NOT_FOUND`, `INVALID_REQUEST`
(invalid options/rounds/priors/observations, no completed recorded rounds,
roster >5 within a segment, smoothing validation failure). Deterministic replay: same saved
session/model/params always returns byte-identical JSON; `session.replay`
additionally includes `postMatchSmoothing` summary (below) computed by the
same path. Live Windows/CS2 accuracy is not claimed; offline synthetic-session
validation is in `docs/economy-estimation-iteration5.md`.

### `vision.status`

Params `{}`. Result (stub; no capture/OCR/models):

```json
{"available": false, "provider": "stub", "capabilities": []}
```

Future `vision.observation` events are reserved but not emitted in slice 1.

### Capture methods (additive slice 3; see [`obs-capture.md`](obs-capture.md))

Clean local OBS Studio **display capture** control over obs-websocket v5. The
sidecar never injects/hooks/reads game memory and never uses HLAE; OBS Game
Capture/Window Capture source kinds are refused. OBS is an external GPL-2.0
program (no linking). All frames are stored per GSI session. Password is
write-only and never returned/logged.

#### `capture.status`

Params `{}`. Result: `CaptureStatus`:

```json
{
  "provider": "obs-websocket-v5",
  "state": "idle|starting|running|stopping|stopped|error|blocked",
  "running": false,
  "connected": false,
  "launchMode": "managed|existing",
  "captureMethod": "obs-display-capture",
  "safety": {"displayCaptureOnly": true, "gameInjection": false, "hlaeIntegration": false, "hlaeGuardBestEffort": true},
  "obsExecutable": null,
  "obsRunning": false,
  "obsVersion": null,
  "obsWebSocketVersion": null,
  "obsWebSocketEndpoint": "ws://127.0.0.1:4460",
  "profileName": "GegenschlagCapture",
  "collectionName": "GegenschlagCapture",
  "sceneName": "GegenschlagCapture",
  "sourceName": "GegenschlagDisplay",
  "sourceKind": "monitor_capture|xshm_input_v2|...",
  "displayIndex": 0,
  "displaySelected": null,
  "intervalMs": 1000,
  "imageFormat": "jpg",
  "imageWidth": 1280,
  "imageCompressionQuality": 80,
  "maxFrames": 300,
  "skewToleranceMs": 250,
  "captureOnTransitions": true,
  "requireCleanGame": true,
  "guard": { "...": "GuardReport (see capture.preflight)" },
  "sessionId": null,
  "framesCaptured": 0,
  "framesEvicted": 0,
  "framesSkipped": 0,
  "lastFrame": null,
  "lastError": null,
  "warnings": [{"code": "OBS_VERSION_UNEXPECTED", "message": "..."}]
}
```

#### `capture.preflight`

Params `{}`. Runs the best-effort clean-game/HLAE guard and launch-plan check
without launching OBS. Result:

```json
{
  "cleanGame": true,
  "hlaeDetected": false,
  "requireCleanGame": true,
  "checkedAtMs": 1766658100000,
  "method": "linux-proc|windows-toolhelp|unsupported",
  "bestEffort": true,
  "detected": [{"kind": "process|cmdline|module", "pid": 123, "processName": "HLAE.exe", "detail": "HLAE.exe"}],
  "warnings": [],
  "limitations": ["best-effort process/module/cmdline name match only; renamed or custom HLAE hooks may be missed", "..."],
  "launchMode": "managed|existing",
  "obsExecutable": null,
  "obsConfigRoot": null,
  "launchPlanError": null,
  "webSocketEndpoint": "ws://127.0.0.1:4460",
  "config": { "...": "sanitized CaptureConfig summary (no password)" }
}
```

The guard is heuristic only, never a VAC/anti-cheat guarantee. `cleanGame`
means no known HLAE marker was visible; `capture.start` refuses with
`CAPTURE_HLAE_DETECTED` when `requireCleanGame` is true and `hlaeDetected` is
true. `requireCleanGame: false` only skips refusal (the capture path still
never injects/uses HLAE).

#### `capture.configure`

Params (all optional; omitted fields keep current values; requires capture
stopped/not connected, otherwise `CAPTURE_ALREADY_RUNNING`):

```json
{
  "launchMode": "managed|existing",
  "obsExecutable": "/path/to/obs64.exe or empty-string-to-clear",
  "obsWebSocketPort": 4460,
  "webSocketPassword": "write-only new password (never returned/logged)",
  "profileName": "GegenschlagCapture",
  "collectionName": "GegenschlagCapture",
  "sceneName": "GegenschlagCapture",
  "sourceName": "GegenschlagDisplay",
  "sourceKind": "monitor_capture|xshm_input_v2|xshm_input|display_capture|screen_capture|pipewire-screen-capture-source or empty-string-to-clear",
  "displayIndex": 0,
  "intervalMs": 1000,
  "captureOnTransitions": true,
  "imageFormat": "jpg|png|jpeg|bmp",
  "imageWidth": 1280,
  "imageCompressionQuality": 80,
  "maxFrames": 300,
  "skewToleranceMs": 250,
  "requireCleanGame": true,
  "requestTimeoutMs": 5000,
  "startTimeoutMs": 45000
}
```

- `imageWidth: 0` clears to full source resolution (`null`); valid explicit width
  `8..=4096`. `intervalMs` `250..=60000`. `maxFrames` `1..=10000`.
  `skewToleranceMs` `0..=60000`. `displayIndex` `0..=15`.
- `sourceKind` must be in the display-capture allowlist; `game_capture` and
  `window_capture` are rejected with `CAPTURE_CONFIG_INVALID`.
- Persists `<dataDir>/capture.json` atomically (owner-only `0600` on Unix).
- Result: `CaptureStatus` plus `"changed": true|false`. Errors:
  `CAPTURE_CONFIG_INVALID`, `CAPTURE_ALREADY_RUNNING`, `INVALID_REQUEST`.

#### `capture.start`

Params `{}`. Runs clean-game guard (`CAPTURE_HLAE_DETECTED` refusal when
required), then in `managed` mode prepares isolated OBS config, launches OBS,
and waits for the loopback WebSocket server; in `existing` mode connects to the
configured `127.0.0.1:<port>` server. Verifies OBS version, supported image
format, selects/creates the private scene + display-capture source, ensures it
is in the program scene, selects `displayIndex` via OBS properties and disables
cursor capture. Result: `CaptureStatus` (`state:"running"`, `running:true`,
`connected:true`, version/source fields). Errors: `CAPTURE_ALREADY_RUNNING`,
`CAPTURE_HLAE_DETECTED`, `CAPTURE_OBS_NOT_FOUND`, `CAPTURE_OBS_CONFIG_FAILED`,
`CAPTURE_OBS_LAUNCH_FAILED`, `CAPTURE_OBS_CONNECT_FAILED`,
`CAPTURE_OBS_AUTH_FAILED`, `CAPTURE_OBS_PROTOCOL_ERROR`,
`CAPTURE_OBS_REQUEST_FAILED`, `CAPTURE_UNSAFE_SOURCE`,
`CAPTURE_DISPLAY_NOT_FOUND`, `CAPTURE_FORMAT_UNSUPPORTED`,
`CAPTURE_PLATFORM_UNSUPPORTED`. Emits `capture.status` (and a `warning` event on
start failure).

#### `capture.stop`

Params `{}`. Stops the timed loop, closes WebSocket, and terminates a managed
OBS process (best-effort graceful signal/kill; forced fallback). Idempotent.
Result: `CaptureStatus` (`state:"stopped"`). Emits `capture.status`.

#### `capture.screenshot`

Params `{}`. Requires capture running/connected and an active GSI session
(`NO_ACTIVE_SESSION` otherwise; `CAPTURE_NOT_RUNNING` when stopped). Takes an
immediate frame, correlates it with the nearest GSI payload sample, persists
frame+manifest, emits `capture.frame`. Result: `FrameRecord` (same shape as
manifest entry/event).

#### `capture.frames`

Params `{"sessionId": "..."}` (optional; defaults to the active GSI session;
requires `NO_ACTIVE_SESSION`/`SESSION_NOT_FOUND`/`SESSION_ID_INVALID`
otherwise). Result:

```json
{"sessionId": "20261225T101500000Z-ab12cd", "count": 1, "frames": [ { "...": "FrameRecord" } ]}
```

#### `capture.frame.get`

Params `{"sessionId": "...", "frameId": 1, "includeImage": false}` (`sessionId`
optional default current; `frameId` required; `includeImage` optional default
`false`). Result: `FrameRecord`, plus `"imageData": "data:image/<mime>;base64,..."`
when `includeImage` is true. Errors: `SESSION_*`, `NO_ACTIVE_SESSION`,
`FRAME_NOT_FOUND`, `FRAME_FILE_MISSING`.

#### `FrameRecord` and GSI correlation

```json
{
  "frameId": 1,
  "sessionId": "20261225T101500000Z-ab12cd",
  "capturedAtMs": 1766658101000,
  "requestedAtMs": 1766658100990,
  "responseAtMs": 1766658101010,
  "requestLatencyMs": 20,
  "trigger": "timed|manual|transition",
  "sourceName": "GegenschlagDisplay",
  "sourceKind": "xshm_input_v2|monitor_capture|...",
  "displayIndex": 0,
  "roi": {"x": 0, "y": 0, "width": 1920, "height": 1080},
  "width": 1920,
  "height": 1080,
  "format": "jpg",
  "quality": 80,
  "filePath": "capture/frames/frame-00000001.jpg",
  "bytes": 184320,
  "correlation": {
    "sessionId": "20261225T101500000Z-ab12cd",
    "payloadSeq": 1,
    "payloadReceivedAtMs": 1766658100990,
    "deltaMs": 10,
    "absDeltaMs": 10,
    "skewToleranceMs": 250,
    "withinTolerance": true,
    "matchQuality": "within_tolerance|outside_tolerance|no_payload",
    "round": 5,
    "roundPhase": "live",
    "map": "de_dust2",
    "mapPhase": "live",
    "assumptions": ["frame capturedAtMs is the midpoint of the OBS GetSourceScreenshot request/response timestamps", "..."]
  }
}
```

- `capturedAtMs` = midpoint `(requestedAtMs + responseAtMs) / 2`; true game
  frame lies within the request/response window (`requestLatencyMs` is the
  uncertainty). `deltaMs = capturedAtMs - payloadReceivedAtMs` signed (positive
  = frame after payload receipt); `absDeltaMs <= skewToleranceMs` defines
  `withinTolerance`. Tie-break prefers the payload already received at/before
  frame time, then lower seq.
- GSI `payloadReceivedAtMs` is local listener receipt time; CS2 GSI
  `buffer`/`throttle` may lag game state. Correlation is temporal, never exact
  game-event equality; consumers must surface delta/tolerance/assumptions and
  treat `outside_tolerance`/`no_payload` as uncorrelated.
- `capture.status`/`engine.status.capture`/`capture.frames` never include the
  WebSocket password or frame bytes; `capture.frame.get` returns bytes only on
  explicit `includeImage: true`.

### `rules.get` (debug/info, optional)

Params `{}`. Result: `{rulesetVersion, priceTableVersion, calibrationVersion,
calibrationSource, sources, constants, prices, templates, calibration,
parityFixture, ruleTable}`.

- `constants`/`prices`/`templates` reflect the active model after any optional
  `<dataDir>/calibration.json` rules/price overlay (defaults are the validated
  `cs2-2025.12` tables).
- `calibration` is the active calibration profile (enemy priors, drop
  buffer/priority, optional price/rule overlay values).
- `parityFixture` points at the committed anonymized parity fixture
  `fixtures/parity/cs2-2025.12.json` (no raw demos/player data).
- `ruleTable` is the serializable versioned `RuleTable` used by pure core
  calculations.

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

Slice 2 additive fields (all optional/defaulted for tolerant readers):

- Top-level: `calibrationVersion`, `calibrationSource`.
- `localPlayer.loadout`: `{actual: {tag, weapons, primaryCount, utilityCount,
  hasArmor, hasHelmet, hasDefuseKit, equipmentValue?, assumptions},
  affordability: {tag, money?, remainingFullCost, remainingGunCost,
  remainingForceCost, ownedItems, assumptions}}` — actual observed loadout is
  classified separately from template affordability (capability, not intent).
- `team.players[]` and `enemyTeam.players[]` add `actualBuyTag` and
  `affordabilityBuyTag` (`TrackedValue` strings).
- `team.actualBuyTag`, `team.affordabilityBuyTag`, `team.buyMetrics`:
  `{knownPlayers, actualTags[], affordabilityTags[], actualTeamTag,
  affordabilityTeamTag, actualDistribution, affordabilityDistribution,
  assumptions}`.
- `team.buyTag` retains its slice-1 manual/observed/inferred semantics.
- `localPlayer.projection` / `projection`:
  - `projection.local`: `{savedEquipmentValue, purchasingPower,
    nextRoundMoneyIfWin, nextRoundMoneyIfLoss, assumptions}` (all
    `TrackedValue`).
  - `projection.summary`: `{roundsRecorded, wins, losses,
    totalEstimatedIncome, totalObservedMoneyDelta}`.
  - `projection.ledger[]` entries extend the slice-1 shape with
    `reason`, `planted`, `defused`, `bombState` (`TrackedValue`),
    `incomeLines[]` (local lines), `players[]` (`PlayerRoundLedger`:
    `steamId?, name, side, alive, source, won, roundKills, incomeLines[],
    estimatedIncome, observedMoneyDelta, estimatedNextMoney,
    reconciliation?, assumptions`), optional `reconciliation`
    (`{expectedIncome, observedDelta, difference, note}`), and `assumptions[]`.
    `estimatedIncome` is now populated from versioned rules where computable;
    unknown/unobservable facts (defuser/planter/T deaths/kill weapons) stay
    explicit in assumptions/reconciliation. Local player is `players[0]` when
    known; observed allplayers and manual teammate entries follow.
- `projection.nextRound` branches now include observed-context lines when
  available (`win.defuser`, `plant.bonus`, `ct.team_kill_bonus`,
  `loss.t_defused`, `loss.timeout_zero`, `kill.awards` estimated low-confidence
  from observed `round_kills`) and objective win rewards when bomb state is
  known; unavailable facts remain assumptions.
- `enemyEstimates.priors`: transparent calibrated prior estimate:
  `{buyTag, averageMoney, equipmentValue, moneyRange:{min,max},
  equipmentRange:{min,max}, buyProbabilities:{full,half,force,eco},
  context[], assumptions[], modelVersion}` — all `TrackedValue`s marked
  `inferred`/`low` unless manual inputs override a field (`manual`/`high`).
  Legacy `enemyEstimates.buyTag/averageMoney/equipmentValue` remain
  manual/unknown only (never fabricated). `enemyTeam.priors` mirrors it.
- `suggestions[]`:
  - `team-buy` (existing id/index) adds typed inputs (`enemyPriorBuyTag`,
    `round`, `lossStreak`, `teamBuyTag`, `teamAffordabilityTag`,
    `teamActualTag`, `teamPlayersKnown`) and optional `side`/`context`.
  - `team-drop` becomes a real donor/recipient suggestion when known/manual
    teammate economy exists: recommendation `drop_to_recipient` or
    `no_drop_needed` (still `null`/unknown with no teammate data as in slice 1),
    optional `donor`, `recipient`, `safetyBuffer`, `weaponPriority[]`,
    `side`, `context[]`; uses calibrated buffer/priority. Manual teammate
    overrides feed it; GSI facts never overwritten.
  - `team-force` (new third card) gives `full_buy`/`half_buy`/`force_buy`/
    `eco_save` guidance from affordability/context and enemy prior/manual
    inputs, with assumptions.
- Enemy priors/manual estimates feed suggestions/projection context only as
  marked inferred/manual inputs; they never overwrite GSI/manual facts.

Slice 4 additive field (tolerant readers may omit):

- `enemyEconomy`: optional detailed causal enemy-team estimate from the pure
  `gegenschlag-core::enemy_economy` estimator (`EnemyTeamEstimate`; omitted
  when the current round/side is not yet known). Shape (all money values are
  `MoneyEstimate` = `{point, low, high, source, confidence, assumptions?}`):
  ```json
  {
    "round": 5, "enemySide": "T", "phase": "freeze_end",
    "teamPreBuyMoney": {"point": 18600, "low": 12500, "high": 24800, "source": "inferred", "confidence": "low", "assumptions": ["..."]},
    "teamPostBuyMoney": {"point": 6900, "low": 2100, "high": 11700, "source": "inferred", "confidence": "low"},
    "teamSpent": {"point": 11700, "low": 5200, "high": 16000, "source": "inferred", "confidence": "low"},
    "teamEquipValue": {"point": 17800, "low": 10800, "high": 24800, "source": "inferred", "confidence": "low"},
    "teamNextPreBuyMoney": {"point": 9300, "low": 4800, "high": 14000, "source": "inferred", "confidence": "low"},
    "teamBuyTag": {"point": "full", "distribution": {"full": 0.71, "half": 0.18, "force": 0.07, "eco": 0.04}, "source": "inferred", "confidence": "low"},
    "players": [{"playerId": "76561198000000002", "name": "enemy", "side": "T", "identified": true, "preBuyMoney": {...}, "postBuyMoney": {...}, "spent": {...}, "equipValue": {...}, "buyTag": {...}, "assumptions": []}],
    "evidence": {"sources": ["public", "local_player"], "roundsCommitted": 4, "killsObserved": 0, "scoreboardRowsObserved": 0, "moneyRowsAssimilated": 0, "directRowsAssimilated": 0},
    "assumptions": ["..."], "unknowns": [{"path": "enemyTeam.teamPreBuyMoney", "reason": "...", "hint": "..."}],
    "estimatorVersion": "enemy-economy-2025.12.1", "calibrationVersion": "behavior-2025.12.1",
    "rulesetVersion": "cs2-2025.12", "method": "particle_filter", "intervalNominalCoverage": 0.8, "confidence": "low"
  }
  ```
  - `evidence.sources` uses canonical labels: `public`, `local_player`,
    `local_match_stats`, `roster`, `killfeed`, `scoreboard_kda`,
    `scoreboard_money`, `spectated_enemy`, `manual`.
  - Values can be inferred/rules/vision/gsi/manual with explicit unknowns and
    assumptions; intervals are calibrated posterior quantiles (inflation from
    behavior calibration; deterministic `rule_intervals`/`static_prior`
    evaluation methods exist in the offline harness only).
  - Manual enemy overrides merge with precedence GSI direct facts > manual >
    vision > inferred/rules (manual team `averageMoney`/`equipmentValue` are
    average per-player values × team size for team totals; manual player rows
    override inferred per-player fields; conflicts with GSI are noted in
    assumptions). Manual overrides affect both `enemyEconomy` and legacy
    `enemyTeam`/`enemyEstimates`.
  - Live engine populates `enemyEconomy` from public tracker replay +
    spectated-enemy GSI block + manual overrides (killfeed/scoreboard OCR
    ingestion is not wired into the live engine yet; the offline evaluator
    and core API support them). Existing `enemyTeam`/`enemyEstimates` fields
    keep their slice-1/2 semantics.
  - New `hello.features` entry: `enemy-economy`. See
    [`enemy-economy-estimation.md`](enemy-economy-estimation.md) for methods,
    calibration, evaluation metrics and blockers; fixture
    `fixtures/protocol/slice4.jsonl` shows the additive shape.

Slice 5 additive snapshot fields (tolerant readers may omit; omitted when empty/unavailable):

- `economyEstimates`: `[EconomyEstimate]` generic foundation estimates for
  own and enemy teams (subject `ownTeam`/`enemyTeam`, concrete `resolved`
  side, metrics/tags/player breakdown, basis/provenance/evidence/unknowns,
  versions/method). Selected by the adaptive policy from the strategy registry
  (or override/calibration).
- `economyForecasts`: `[EconomyForecast]` causal scenario/expected forecasts
  for own/enemy teams (see `economy.forecast` shape).
- `economyObservations`: `ObservationSummary` (rounds/batches/conflicts/
  rejections/evidence/revision) when observation batches were ingested.
- `economyAdaptive`: `AdaptivePolicySummary` (version/arms/updates/contexts/
  global stats).
- `behaviorOverlay`: `OnlineBehaviorOverlaySummary` when trusted observed
  purchases/equipment activated the bounded online overlay.

These fields are additive; legacy `enemyEconomy`, `enemyTeam`,
`enemyEstimates` remain unchanged. `session.replay` recomputes them from the
persisted raw payloads + `overrides.json` + `observations.ndjson` +
`adaptive_policy.json`.

Notes:

- `overrides.conflicts` entries: `{"path": "localPlayer.money", "gsi": 3500, "manual": 4000, "message": "GSI direct fact takes precedence; manual value is ignored for this field"}`.
- `projection.nextRound` always contains `ifWin` and `ifLoss` branches; `expected` is populated when the current round `phase == "over"` and `win_team` is known (selected branch with source `rules`/`inferred`). Half-start rounds report `startMoney` from rules and reset projection totals to start money.
- `projection.ledger` now carries full per-round/player rules-based history
  (slice-2 depth); slice-1 contract fields remain present.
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
  gsi.json                       # persisted listener/cfg settings + auth token (never logged/returned, 0600 Unix)
  capture.json                   # persisted capture config + OBS WebSocket password (never returned/logged, 0600 Unix)
  obs/config/obs-studio/...      # managed Linux isolated OBS config tree (XDG_CONFIG_HOME)
  sessions/
    <sessionId>/
      meta.json                  # format: 0, timestamps, map/mode/counts/summary
      payloads.ndjson            # append-only raw payload log {seq, receivedAtMs, raw}
      overrides.json             # manual override document (atomic writes)
      events.ndjson              # optional derived event log
      latest.json                # optional derived resume snapshot
      capture/
        manifest.json            # atomic frame manifest {format:0, sessionId, frames:[FrameRecord]}
        frames/
          frame-00000001.jpg     # atomic captured frames (png/jpg/bmp), retention-capped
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
- Capture retention: `capture.json.maxFrames` (default 300 per session) evicts
  oldest manifest entries/files after each new frame; corrupt manifests are
  quarantined to `manifest.json.invalid.<ms>` and reset with a warning. Windows
  managed mode uses `<OBS portable root>/config/obs-studio` instead of
  `<dataDir>/obs/config` (see [`obs-capture.md`](obs-capture.md)).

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


## 8. Slice 2 calibration overlay, vision reservation and replay notes

### Optional local calibration overlay (`<dataDir>/calibration.json`)

No network fetch is ever performed. If `<dataDir>/calibration.json` exists the
engine loads it at startup, validates `version`/`rulesetVersion`, applies
optional `rules`/`prices` overlays and uses the calibration profile for enemy
priors and drop/force suggestions. Invalid files are ignored with a
`CALIBRATION_INVALID` warning and the built-in defaults stay active.
`engine.status.calibration.source` and `rules.get.calibrationSource` report
the source.

Schema (all fields optional/defaulted except version guard semantics):

```json
{
  "format": 0,
  "version": "calibration-2025.12",
  "rulesetVersion": "cs2-2025.12",
  "enemyPriors": {
    "pistol": {"full": 0.15, "half": 0.25, "force": 0.35, "eco": 0.25,
               "averageMoney": 800, "moneySpread": 150,
               "equipmentValue": 900, "equipmentSpread": 800, "notes": []},
    "early": { "...": "same bucket shape" },
    "mid": { "...": "same bucket shape" },
    "late": { "...": "same bucket shape" },
    "earlyRounds": 2,
    "lateRounds": 1
  },
  "drop": {
    "safetyBuffer": 4000,
    "minSurplus": 800,
    "weaponPriority": ["AWP", "AK-47", "M4A1-S", "M4A4", "..."],
    "recipientNeedBelow": 3000
  },
  "prices": {"AK-47": 2700},
  "rules": {
    "rulesetVersion": "cs2-2025.12",
    "winRewardElimination": 3250,
    "moneyCap": 16000,
    "lossLadder": [1400, 1900, 2400, 2900, 3400],
    "killAwardOverrides": {"ak47": 300}
  },
  "notes": ["local calibration note"],
  "enemyBehavior": { "...": "optional EnemyBehaviorCalibration overlay (see fixtures/enemy-economy/behavior-2025.12.json); validated, defaults to embedded calibration" },
  "adaptivePolicy": { "...": "optional AdaptivePolicy overlay (see fixtures/economy-foundation/adaptive-2025.12.json); validated, defaults to embedded adaptive fixture" },
  "futureOutcomeModel": { "...": "optional FutureOutcomeModel overlay (see fixtures/economy-foundation/future-outcome-2025.12.json); validated, defaults to embedded model" },
  "forecastIntervalCalibration": { "...": "optional ForecastIntervalCalibration overlay (see fixtures/economy-foundation/forecast-interval-calibration-2025.12.json); validated, defaults to embedded fixture" }
}
```

The built-in versioned rule/price tables live in
`gegenschlag-core::rules` (`RuleTable`, `PriceTable`) and are exposed by
`rules.get`; the committed anonymized parity fixture
[`fixtures/parity/cs2-2025.12.json`](../fixtures/parity/cs2-2025.12.json) is
validated in CI (`calibration::run_parity`).

### Reserved `vision.observation` event (not emitted in slice 2)

Vision/OCR runtime remains trait/type/stub only (`vision.status` returns
`available:false, provider:"stub", capabilities:[]`; no capture/OCR/model
dependencies in the engine). The validated standalone PP-OCRv6 small/medium
inference baseline is documented in
[`ocr-inference-validation.md`](ocr-inference-validation.md) and
`scripts/ocr/`. Offline extraction/segmentation validation is documented in
[`vision-extraction-validation.md`](vision-extraction-validation.md): a
model-free workspace CLI (`gegenschlag-vision`) and pure core modules consume
external probe OCR JSON; they do not add protocol methods or emit runtime
events.

The reserved future event shape mirrors
`gegenschlag-core::vision::ObservationBatch` (additive, camelCase fields;
optional fields omitted when absent):

```json
{
  "event": "vision.observation",
  "seq": 123,
  "params": {
    "seq": 7,
    "observedAtMs": 1766658000000,
    "source": "local-ocr",
    "confidence": 0.82,
    "frame": {"id": 42, "capturedAtMs": 1766657999990, "width": 1920, "height": 1080},
    "observations": [
      {"killfeedKill": {"killer": "alice", "victim": "bob", "weapon": "ak47", "headshot": true, "confidence": 0.9,
        "assists": ["carol"], "killerIdentityKey": "76561198000000001", "victimIdentityKey": "76561198000000002",
        "assistIdentityKeys": ["76561198000000003"], "penetration": true, "blinded": null,
        "weaponIconConfidence": 0.84, "rawText": "alice + carol ak47 bob"}},
      {"scoreboardRow": {"steamidOrName": "76561198000000001", "side": "CT", "money": 3500, "kills": 5, "deaths": 2,
        "equipmentValue": 5000, "confidence": 0.8, "assists": 1, "hsPercent": 50, "damage": 620, "alive": true,
        "identityKey": "76561198000000001", "canonicalName": "alice"}},
      {"bombEvent": {"kind": "planted", "confidence": 0.95}},
      {"playerNameSeen": {"text": "alice", "confidence": 0.9}}
    ]
  }
}
```

Additive contract notes (no methods/events renamed):

- `VisionCapabilities` may carry optional `layoutProfile`, `modelVersion` and
  `warnings`; the stub still returns `available:false, provider:"stub"`,
  `capabilities:[]` and omits the optional fields.
- `ObservationBatch::validate(&VisionValidationLimits)` validates finite
  confidence in `0..=1`, non-empty bounded `source`, non-zero frame dimensions
  when present, bounded observation count (`maxObservations`, default 256) and
  bounded text fields (`maxTextChars`, default 512); malformed batches return
  `VisionError::InvalidBatch` without mutating state.
- `gegenschlag-core::identity` provides SteamID-first conservative identity
  resolution and roster mention splitting; `evidence` provides per-round
  buffering/reconciliation and killfeed↔scoreboard cross-validation;
  `vision::timing` provides pure `TabHoldDetector`/burst/backoff contracts;
  `vision::icon` provides pure template scoring/manifest/provider seams. None
  of these mutate effective economy facts today.
- Any future vision-derived effective value must carry provenance
  `source:"vision"` with confidence/assumptions and must never silently override
  direct GSI/manual facts; merge precedence stays GSI > manual > vision >
  inferred/rules. Vision confidence is capped at `Medium`
  (`vision_confidence_from_score`/`merge_with_vision`); conflicts are surfaced
  explicitly.

### GSI settings permission hardening

`<dataDir>/gsi.json` (contains the generated GSI auth token) is written
atomically with owner-only permissions (`0600`) on Unix. The token remains
absent from protocol messages, logs, status/status events, snapshots and
session artifacts.

## 9. Protocol changes log (continued)

- 2026-12-25: slice 2 additive contract published (checkpoint commit):
  ledger/history extension (`reason`, `planted`, `defused`, `bombState`,
  `incomeLines`, `players`, `reconciliation`, `assumptions`, populated
  `estimatedIncome`); `projection.local`/`summary`; loadout actual vs
  affordability (`localPlayer.loadout`, team/player
  `actualBuyTag`/`affordabilityBuyTag`, `team.buyMetrics`); enemy
  priors/ranges/probabilities (`enemyEstimates.priors`, `enemyTeam.priors`);
  real drop/force suggestions (`team-drop` details, new `team-force` card);
  `session.replay` `summary`/`frames`/`events`/`rounds`; `engine.status`
  `calibration`/`retention`; `rules.get` calibration/rule-table/parity fields;
  optional `<dataDir>/calibration.json` overlay; `GEGENSCHLAG_MAX_SESSIONS`
  retention seam; `events.ndjson` is strictly payload-derived/recomputable;
  `gsi.json` permissions `0600`; reserved `vision.observation` event shape
  documented. No slice-1 methods/fields removed or renamed; slice-1 fixture
  kept as historical transcript and new `fixtures/protocol/slice2.jsonl` added.

- 2026-12-25: slice 3 additive contract — clean OBS Studio display-capture
  subsystem (`obs-capture` feature): `capture.status`, `capture.preflight`,
  `capture.configure`, `capture.start`, `capture.stop`, `capture.screenshot`,
  `capture.frames`, `capture.frame.get`; events `capture.status` and
  `capture.frame`; additive `engine.status.capture` and
  `session.replay.captureFrames`; per-session `capture/manifest.json` +
  `capture/frames/*` storage and `<dataDir>/capture.json` (0600 Unix, password
  never returned/logged); pure core GSI<->frame correlation with explicit
  signed `deltaMs`, configurable `skewToleranceMs`, `withinTolerance` and
  `matchQuality`; best-effort clean-game/HLAE preflight guard
  (`CAPTURE_HLAE_DETECTED` refusal when required); display-capture-only source
  allowlist (game/window capture refused); all prior methods/fields preserved.
  OBS 33.0.3 execution is still blocked on the local Ivy Bridge CPU (official
  Ubuntu 26.04 binary requires x86-64-v3); real Linux X11 validation later
  passed with apt OBS 32.1.0/obs-websocket 5.7.2 (see `docs/obs-capture.md`).
  Fixture `slice3.jsonl` added.
- 2026-12-25: real OBS Linux X11 validation fixes (additive/behavioral, no
  protocol fields removed): role-aware RFC6455 masking (client masks ping/pong/
  close; server frames unmasked; invalid masking rejected; mock enforces too)
  and close handshake; Linux default display source kind `xshm_input_v2`
  (legacy `xshm_input` obsolete in OBS 32+), `GetInputKindList` validation and
  `CAPTURE_SOURCE_KIND_UNSUPPORTED`; ignore disabled XSHM "Select a Display"
  placeholder; retry obs-websocket `207 NotReady` during startup until
  `startTimeoutMs`; mock/integration coverage for OBS version mismatch warning,
  extended frame lengths, masking enforcement. Validated with real OBS 32.1.0
  on X11 (1366x768 display capture of Firefox) while `OBS_VERSION_UNEXPECTED`
  warning is surfaced gracefully; official 33.0.3 target remains blocked on
  this CPU. `sourceKind` examples/fixture updated to `xshm_input_v2`.

- 2026-12-26: vision extraction validation additive notes (no methods/events
  added or renamed): `vision.observation` reserved event fields expanded
  additively (assist names/keys, marker flags, weapon-icon confidence, raw
  text; scoreboard assists/HS%/damage/alive/identity key/canonical name) with
  camelCase field names; `ObservationBatch::validate` bounds; optional
  `VisionCapabilities` layout/model/warnings fields. Offline `gegenschlag-vision`
  CLI and fixtures are validation-only; `vision.status` remains the disabled
  stub. See [`vision-extraction-validation.md`](vision-extraction-validation.md).

- 2026-12-26: vision extraction follow-up (additive docs/tests only, no
  protocol methods/events/fields changed): headless `gegenschlag-vision bridge`
  emits validated `ObservationBatch` and `economy.observe`-compatible
  `visionBatches` payloads from pure extraction output (fixtures tested through
  core adaptation and engine `economy.observe` integration), plus
  small-vs-medium OCR comparison/fixture-robustness coverage. `vision.status`
  remains the disabled stub; no runtime capture/OCR/provider is wired into the
  engine and no runtime UI ingestion is claimed. See
  [`vision-extraction-validation.md`](vision-extraction-validation.md) and
  [`ocr-inference-validation.md`](ocr-inference-validation.md).

- 2026-12-25/26: recorded-GGSC_TestTool ingestion hardening (additive, all
  prior fields/events preserved): `GameState::from_slice`/`from_str` and engine
  raw payload parsing tolerate a leading UTF-8 BOM; `player.xpoverload` is
  mapped to `Player.xp_overload_level` (alias `xp_overload_level` accepted);
  raw `previously`/`added` blocks remain persisted verbatim in
  `payloads.ndjson` and are now also surfaced as transition events when a
  delta payload explicitly removes a top-level section (`map.removed`,
  `round.removed`, `player.removed`, `provider.removed` when
  `previously.<section> == true` and the section is absent);
  `player.activity` changes emit `player.activity`; `SnapshotLocalPlayer`
  gains optional additive `activity`, `observerSlot`, and `spectated`
  (`SpectatedPlayerSnapshot`: separate observation of the currently spectated
  `player` block when `player.steamid != provider.steamid`; it may be a
  teammate or an enemy depending on the spectator camera and is never merged
  into local facts); replay frames gain optional `localActivity`,
  `localObserverSlot`, `spectatedSteamId`, `spectatedName`, `spectatedMoney`,
  `spectatedEquipmentValue`. Transient `round_winner`/`bomb`/planted/defused
  state is cleared on round rollover (new round number or over->freezetime/live
  when the delta payload omits `win_team`/`bomb`), preventing stale values from
  leaking into the next round; absent/delta `allplayers` entries merge field
  presence-aware instead of replacing the map. No schema version bump (format
  0 mutable); fixtures `fixtures/gsi/recorded-ggsc-testtool/` and derived
  handoff notes added.

- 2026-12-26: slice 4 additive enemy-economy estimator contract:
  `enemyEconomy` optional snapshot field (`EnemyTeamEstimate`: team/player
  money/equipment/buy-tag estimates with intervals, provenance, confidence,
  assumptions, explicit unknowns, evidence summary and estimator/calibration/
  ruleset versions); `hello.features` adds `enemy-economy`; optional
  `enemyBehavior` calibration overlay in `<dataDir>/calibration.json`;
  `economy.snapshot` and `session.replay` snapshots include the field when
  available. Existing `enemyTeam`, `enemyEstimates`, methods and events are
  unchanged. New fixture `fixtures/protocol/slice4.jsonl` added and validated
  in `main.rs --selftest`/protocol tests. Documented in
  `docs/enemy-economy-estimation.md`; DemoLab mirror/fake-engine follow-up
  needed for the additive field/feature.

- 2026-12-26: slice 5 additive generic economy foundation/forecast/adaptive
  contract: snapshot fields `economyEstimates`, `economyForecasts`,
  `economyObservations`, `economyAdaptive`, `behaviorOverlay`; methods
  `economy.estimate`, `economy.forecast`, `economy.observe`,
  `economy.strategy`; events `economy.observation` (in addition to existing
  `economy.snapshot`); `hello.features` adds `economy-foundation`,
  `economy-forecast`, `economy-observations`, `economy-adaptive`; optional
  `adaptivePolicy` overlay in `<dataDir>/calibration.json`; per-session
  `observations.ndjson` + `adaptive_policy.json` replay persistence.
  `EconomyObservation` uses a `type` discriminator (not `kind`) to avoid
  collision with bomb `kind`. Existing slice-1..4 methods/fields/events and
  `enemyEconomy` preserved; fixture `fixtures/protocol/slice5.jsonl` added
  and validated in `--selftest`/tests. DemoLab mirror/fake-engine follow-up
  pending. Documented in `docs/economy-estimation-foundation.md`.


- 2026-12-27: iteration 3 additive estimation/forecast contract notes (no
  methods/events/features renamed/removed): `ForecastOptions` adds optional
  `futureOutcomeModel`, `expectedIntervalMode`, `useForecastIntervalCalibration`;
  `EconomyForecast` adds optional `outcomeModelVersion`; expected intervals
  default to probability-weighted quantile mixtures with versioned forecast
  interval conformal calibration (`forecast-interval-calibration-2025.12.1`,
  hierarchical step/evidence-regime/role/width-bucket/target scales) and a
  calibrated future-outcome model overlay (`futureOutcomeModel`,
  `future-outcome-2025.12.2`). `economy.smooth` inputs add optional
  `preBuyPrior`/`preBuyPriorSigma`/`postBuyPrior`/`postBuyPriorSigma` and
  config `useIntervalCalibration`/`intervalCalibration`; outputs add
  `evidenceClass`/`statePrior` and apply the versioned smoothing interval
  calibration (`smoothing-interval-calibration-2025.12.2`). Particle interval
  regimes add `killfeed_noisy`, `kda_noisy`, `scoreboard_money_precise`
  (`interval-conformal-2025.12.2`). Legacy fields/shapes remain valid.

- 2026-12-27: iteration 4 additive estimation/forecast/smoothing notes (no
  methods/events/features renamed/removed): calibrated future-outcome model
  fixture version `future-outcome-2025.12.2` adds both-team economy features,
  round-end objective semantics, winner-side `plantedModels`, and optional
  planted/unplanted elimination scenario branches (`ForecastScenario.planted`
  now distinguishes planted elimination outcomes; `outcomeModelVersion` reflects
  the new fixture). Forecast JSONL/evaluation exposes planted marginal and
  planted/no-plant elimination probabilities; the forecast interval
  calibration fixture is version `forecast-interval-conformal-2025.12.2`. `economy.smooth` inputs add
  optional per-round `players` (per-player income/caps/attribution/
  observations/priors) and config `playerParticles`/`playerTrajectories`/
  `playerCashCap`/`playerSeed`; outputs add optional `players` breakdown and
  `exactPlayerCaps`/`playerMode`, methods `player_particle_smoother_v1` /
  `player_factored_grid_smoother_v1`, and smoothing interval calibration
  version `smoothing-interval-conformal-2025.12.2` with player target keys
  (`player_pre`/`player_post`/`player_spent`/`player_end_cash`). Legacy
  team-only inputs/outputs remain valid.

- 2026-12-27: iteration 5 additive saved-session post-match smoothing contract
  (no methods/events/features renamed/removed): new method `session.smooth`
  and `hello.features` entry `economy-smoothing`; `session.replay` adds
  optional deterministic `postMatchSmoothing` summary; `SmoothedPlayerRound`
  adds optional `unknownSlot`; `economy.smooth` stateless behavior remains
  compatible. New fixture `fixtures/protocol/slice6.jsonl` and synthetic saved
  session fixture `fixtures/sessions/slice6-session/` added; documented in
  `docs/economy-estimation-iteration5.md`.


### Optional local vision runtime (additive, slice 7)

`hello.features` adds `vision-local-runtime`. `vision.status` remains the legacy
stub (`available:false`, `provider:"stub"`) until the user explicitly configures
the optional local provider via `vision.configure` (`<dataDir>/vision.json`).
`vision.analyze` runs the external local `ocr-probe` + `gegenschlag-vision`
pipeline on captured frames only when enabled, and can optionally ingest the
validated observation batches through `economy.observe`. No OCR/model crates are
linked into the default build; no background OCR/network/game hooks are used.
See `docs/vision-runtime-integration.md` and `fixtures/protocol/slice7.jsonl`.

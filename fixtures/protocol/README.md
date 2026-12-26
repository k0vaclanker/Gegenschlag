# Protocol fixtures

`slice1.jsonl` is the historical slice-1 relay contract example transcript for
protocol `0`; `slice2.jsonl` is the full slice-2 additive contract transcript
(calibration/retention, full ledger/history, loadout actual vs affordability,
enemy priors, real suggestions, replay frames/events); `slice3.jsonl` is the
slice-3 additive OBS display-capture transcript (`capture.*` methods,
`capture.status`/`capture.frame` events, frame manifest/correlation shape);
`slice4.jsonl` is the slice-4 additive enemy-economy estimator contract sample
(`enemyEconomy` snapshot field, evidence/unknowns/versioning and manual
override precedence; `hello.features` adds `enemy-economy`); `slice5.jsonl` is
the slice-5 additive generic foundation contract sample (`economyEstimates`,
`economyForecasts`, `economyObservations`, `economyAdaptive`,
`behaviorOverlay`, `economy.estimate`/`economy.forecast`/`economy.observe`/
`economy.strategy`, `economy.observation` event and feature list entries).
Each JSONL line is `{"dir":"c2s"|"s2c","msg":<protocol message>}`:

- `c2s`: a request/line sent by the client to engine stdin;
- `s2c`: a response or asynchronous event emitted by engine stdout.

Values like `sessionId`, timestamps, paths, `seq` and payload counts are
illustrative; shapes/field names are the contract. See `docs/protocol.md`.
Fixture `fixtures/gsi/*.json` are synthetic GSI payloads and
`fixtures/gsi/multi_round_session.jsonl` is a synthetic multi-payload session
sequence (no real players or secrets); the `auth` token fixture is only for
local tests. `fixtures/parity/cs2-2025.12.json` is an anonymized compact
rules-parity fixture (no raw demos/player data).

`slice7.jsonl` is the slice-7 additive optional local vision runtime contract sample (`vision.status` legacy stub vs configured local provider, `vision.configure`, `vision.analyze`, `vision-local-runtime` feature; no OCR/model crates linked in default build).

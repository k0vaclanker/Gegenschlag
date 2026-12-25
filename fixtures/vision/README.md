# Vision/OCR extraction fixtures

Pure-core and headless-CLI fixtures used by default workspace tests and the
local OCR validation pipeline (`scripts/ocr/vision-validation.py`). No real
SteamIDs/credentials/secrets are present.

- `observation_batches.jsonl` — synthetic `ObservationBatch` JSONL covering
  extended killfeed/scoreboard/bomb/player-name observations, camelCase wire
  shape and validation bounds (read by core tests).
- `identity_cases.json` — synthetic roster + exact/alias/confusable/homoglyph/
  side-gated/assist/mention cases (read by core identity tests).
- `evidence_cases.json` — synthetic per-round evidence reconciliation cases
  (dedup, ghost/dead-killer, confidence gate, GSI local-anchor inviolability,
  side mismatch, scoreboard death-delta cap, killfeed↔scoreboard cross-
  validation; read by core evidence tests).
- `tokens/roster.json`, `tokens/scoreboard_roster.json`, `tokens/killfeed_tokens.json`,
  `tokens/scoreboard_tokens.json` — synthetic full-frame OCR token inputs and
  expected extraction behavior for the model-free `gegenschlag-vision` CLI
  integration tests. The scoreboard fixture omits the bottom big score digit to
  exercise round-history half-win recovery.
- `icons/synthetic/` — two hand-written 16x16 PGM placeholder patterns +
  valid manifest for the `IconTemplateProvider`/manifest seam and CLI
  `icon-check`. **Not real CS2 weapon icons**; see `icons/README.md` for the
  local `pak01_dir.vpk` extraction blocker.
- `validation/` — human-transcribed ground truth (`expected_killfeed.json`,
  `expected_scoreboard.json`), synthetic-ID roster for the committed
  video-derived fixtures (`roster.json`), committed base-variant per-frame
  extraction+comparison JSON (`frames/`), and the latest full validation
  summary (`summary.json`, includes base + upscaled geometry comparison).
  These derive from the committed `scripts/ocr/baselines/screenshots/`
  fixtures (third-party video captured with permission; local test data only,
  not ground-truth player/live game data or VAC/Windows validation). Raw OCR
  probe JSON stays gitignored under `eval/vision/`.

See [`docs/vision-extraction-validation.md`](../../docs/vision-extraction-validation.md)
for pipeline usage, metrics, failure modes and caveats.

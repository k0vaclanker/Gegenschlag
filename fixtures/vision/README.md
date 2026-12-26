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
- `tokens/killfeed_1080p_tokens.json` — scaled 1920×1080 equivalent of the
  base killfeed tokens (resolution-independent segmentation/identity exercise).
- `tokens/killfeed_4x3_ui_tokens.json` + `layout_1024x768_4x3.json` (fixtures/vision/) — synthetic
  4:3 / 75% UI-scale layout where the default 16:9 profile misses left tokens;
  exercises `--layout` custom calibration (not a real captured profile).
- `tokens/killfeed_markers_weapons_tokens.json` — punctuation-tolerant marker
  (`HS!`, `PEN.`, `Wall-bang`, `Blinded!`) and weapon alias (`Desert Eagle`,
  `P2000`) parsing fixture.
- `tokens/scoreboard_1440p_equip_tokens.json` — scaled 2560×1440 scoreboard
  fixture with an optional `Equipment` column plus OCR numeric/money variants
  (`S2,500`, `6O%`, `8S8`, `l2`, bare equipment values).
- `bridge/` — deterministic `gegenschlag-vision bridge` outputs and extracted
  `economy.observe` request payloads (`visionBatches`) for the synthetic
  killfeed/scoreboard fixtures. Used by CLI/core and engine integration tests
  without requiring OCR models/binaries in CI; not runtime UI ingestion.
- `icons/synthetic/` — two hand-written 16x16 PGM placeholder patterns +
  valid manifest for the `IconTemplateProvider`/manifest seam and CLI
  `icon-check`. **Not real CS2 weapon icons**; see `icons/README.md` for the
  local `pak01_dir.vpk` extraction blocker.
- `validation/` — human-transcribed ground truth (`expected_killfeed.json`,
  `expected_scoreboard.json`), synthetic-ID roster for the committed
  video-derived fixtures (`roster.json`), committed base-variant per-frame
  extraction+comparison JSON (`frames/`), and the latest full validation
  summary (`summary.json`, includes base + upscaled geometry comparison).
  `tier-comparison.json` records the reproducible PP-OCRv6 small vs medium
  accuracy/field/latency/RSS/thread comparison on these fixtures, synthetic
  fixtures, the 3 reference HUD screenshots and thread benchmarks
  (`scripts/ocr/compare-ocr-tiers.py`); compact metrics only, raw OCR stays
  under gitignored `eval/`.
  These derive from the committed `scripts/ocr/baselines/screenshots/`
  fixtures (third-party video captured with permission; local test data only,
  not ground-truth player/live game data or VAC/Windows validation). Raw OCR
  probe JSON stays gitignored under `eval/vision/`.

See [`docs/vision-extraction-validation.md`](../../docs/vision-extraction-validation.md)
for pipeline usage, metrics, failure modes and caveats.

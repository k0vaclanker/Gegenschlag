# Optional local OCR/vision runtime (Gegenschlag)

Status: **optional local runtime seam + model-free CLI/tests implemented; real 1080p/1440p capture calibration, weapon-icon extraction and Windows/CS2 runtime validation remain deferred.**

## Scope and safety

- Default build/CI remains model-free: no MNN/OCR/image crates are linked into the
  engine; `ocr-probe` and `gegenschlag-vision` are external local executables.
- `vision.status` keeps the exact legacy stub (`available:false, provider:"stub",
  capabilities:[]`) unless the user explicitly enables/configure via
  `vision.configure` (`<dataDir>/vision.json`, sanitized summaries never expose
  absolute local paths).
- No background OCR runs automatically; `vision.analyze` runs only on explicit
  request over already-captured OBS display-capture frames (no game hooks,
  injection, memory reads or network).
- External probe/CLI execution validates configured paths/models/pins, returns
  explicit errors when models/probe are unavailable, and never fabricates
  observations; identity resolution remains conservative (roster/SteamID-first,
  explicit unknowns/rejections).

## Components

- `crates/gegenschlag-core/src/vision/runtime.rs`: pure frame selection/correlation
  planning, confidence/dedup filtering, `ObservationBatch`/`economy.observe`
  payload assembly and deterministic tests.
- `crates/gegenschlag-vision-runtime/`:
  - library: local config (`vision.json`), session/fixture frame manifests,
    conservative roster loading, external OCR-probe + vision-CLI backends,
    pin/status checks and runner orchestration;
  - CLI `gegenschlag-vision-runtime <plan|check|run>`: `plan` works model-free;
    `check` verifies local backend/configuration (sanitized); `run` executes the
    external probe/CLI pipeline over fixture manifests or persisted OBS capture
    session frames, optionally emitting `economy.observe` payloads.
- Engine integration: additive `vision.configure` / `vision.analyze` methods,
  replay/persistence/config warnings, optional ingest through `economy.observe`.
- Fixtures: `fixtures/vision/runtime/fixture_manifest.json` points at the
  committed staged OBS killfeed frames + scoreboard screenshots and capture/GSI
  samples; `fixtures/protocol/slice7.jsonl` documents the additive protocol.

## Commands

```sh
cargo run --locked -p gegenschlag-vision-runtime -- plan \
  --manifest fixtures/vision/runtime/fixture_manifest.json --kind auto
cargo run --locked -p gegenschlag-vision-runtime -- check \
  --probe-bin eval/ocr/probe/target/release/ocr-probe \
  --vision-cli-bin target/release/gegenschlag-vision \
  --models-dir prior-art/ocr-rs/models
```

`run` additionally needs the pinned local PP-OCRv6 models and built probe/vision
CLI (see `docs/ocr-inference-validation.md`); raw models/OCR outputs stay
gitignored. Model-dependent validation was not completed in this iteration; the
existing offline pipeline/bridge validation remains in
`docs/vision-extraction-validation.md`.

## Validation and blockers

- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`,
  `cargo test --locked` and `python3 scripts/check_contracts.py` cover pure/core,
  config, manifest, backend-fake, runner/filter, engine/protocol integration and
  contract checks without model files.
- Deferred: real model-dependent end-to-end run on staged frames, real 1080p/1440p
  OBS captures/non-16:9 UI scale, weapon icon extraction (missing
  `csgo/pak01_dir.vpk` + VRF CLI), Windows/CS2/OBS 33.0.3/VAC validation.

# Gegenschlag

Clean-room live **Counter-Strike 2 economy companion sidecar** written in
Rust.

`gegenschlag-engine` is a local-only sidecar owned by DemoLab. It receives
Counter-Strike 2 Game State Integration (GSI) payloads on a loopback-only
HTTP listener, persists raw sessions under a local data directory, derives
transparent live economy state with explicit provenance/unknowns, and speaks
newline-delimited JSON over stdio (`protocol: 0`, unstable).

> Status: slice 4 enemy-economy estimator + slice 5 generic economy
> estimation/forecasting foundation + iterations 2–4 (multi-round horizons,
> joint both-team calibrated future-outcome model with planted-on-elimination
> branches, quantile/conformal forecast intervals, causal-prior team/player
> post-match smoothing and refined evidence-regime/player interval calibration;
> see
> [`docs/economy-estimation-iteration4.md`](docs/economy-estimation-iteration4.md)
> and [`docs/economy-estimation-iteration3.md`](docs/economy-estimation-iteration3.md)).
> Earlier slice 3 OBS display-capture baseline remains available
> ([`docs/obs-capture.md`](docs/obs-capture.md)). The protocol is intentionally
> malleable; there is no backwards-compatibility promise yet.

## DemoLab contract and release artifacts

- `contracts/demolab-contract.json` is the machine-readable engine contract exported for DemoLab:
  engine/version/protocol/ruleset, hello features/modes, protocol methods/events, protocol fixture
  list, docs, OBS/SDK expected versions, OCR/MNN model pins and release asset naming.
- `python3 scripts/check_contracts.py` (plus `--self-test`) validates the contract against the
  engine source constants, dispatch/events, docs, protocol fixtures, OBS/OCR pins, committed
  fixture hashes and Cargo metadata. It runs in Gegenschlag CI; the Rust unit test
  `contract_tests::exported_demolab_contract_matches_engine_hello` (`cargo test --locked`) also
  checks it against `Engine::hello_result()`. DemoLab's cross-repo job checks out this repo at a
  pinned commit and verifies the same contract and fixture mirror.
- Tagged `v*` releases build `gegenschlag-engine-windows-x64.zip` and
  `gegenschlag-engine-linux-x64.tar.gz` (binary, `LICENSE`, `NOTICE`, third-party notices,
  `contracts/demolab-contract.json`, `manifest.json`) plus `SHA256SUMS`,
  `gegenschlag-release-pin.json` and GitHub OIDC attestations. `workflow_dispatch` is a build-only
  dry run; branches/pull requests never publish. DemoLab pins exact tag/commit/asset sizes/SHA-256.

## Workspace

```text
crates/
  gegenschlag-gsi/     # adapted cs2-gsi model/listener/cfg/steam (MIT OR Apache-2.0 attribution)
  gegenschlag-core/    # pure versioned rules/prices/calibration/parity, ledger, loadout, overrides, suggestions, vision/identity/evidence/timing/icon contracts, frame/correlation types
  gegenschlag-capture/ # clean OBS Studio display-capture controller/provider (obs-websocket v5), frame store, HLAE preflight guard, mock server
  gegenschlag-vision-cli/ # model-free headless CLI `gegenschlag-vision`: OCR JSON -> killfeed/scoreboard/identity extraction, ROI/icon manifest checks
  gegenschlag-engine/  # binary `gegenschlag-engine`: CLI, session store, derivation/replay, capture worker, NDJSON protocol
docs/
  protocol.md          # NDJSON stdio protocol v0 contract + snapshot/override/replay/calibration/capture schemas
  rules.md             # versioned ruleset, prices, templates, parity fixture and calibration notes
  obs-capture.md       # OBS 33.0.3 display capture architecture/runbook/research/validation checklist
  vision-extraction-validation.md # killfeed/scoreboard OCR extraction pipeline, fixtures, metrics, failure modes, icon blocker
  enemy-economy-research-handoff.md # GGSC_TestTool fixtures, demo->GSI reconstruction, enemy-economy research/harness/pilot handoff
  enemy-economy-estimation.md # enemy-economy estimator design, behavior calibration/LODO, methods comparison, ablations, engine integration
  economy-estimation-foundation.md # generic both-team estimation/forecasting foundation, observations/vision adapters, adaptive bandit/online overlay, historical analysis and validation
  economy-estimation-iteration2.md # iteration 2: multi-round horizon forecasts, noisy-vision interval fix + conformal calibration, post-match team smoothing
  economy-estimation-iteration3.md # iteration 3: calibrated future-outcome model, quantile/forecast interval calibration, causal-prior smoothing, refined interval regimes
  economy-estimation-iteration4.md # iteration 4: joint both-team outcome model, planted-on-elimination forecasts, player-aware smoothing, calibration refits
fixtures/
  gsi/                 # synthetic GSI payloads/sequences (no real players/tokens)
    recorded-ggsc-testtool/ # anonymized representative recorded one-user payloads (provenance/manifest)
  parity/              # anonymized compact demo-corpus parity fixture (no raw demos/player data)
  protocol/            # protocol fixture JSONL (slice1 checkpoint + slice2 transcript + slice3 capture + slice4 enemy-economy + slice5 foundation/adaptive)
  economy-foundation/  # aggregate calibration fixtures: adaptive policy, interval calibration, future-outcome model, forecast/smoothing interval calibration (no ids/raw data)
  vision/              # synthetic vision/identity/evidence/token/icon fixtures + validation artifacts
scripts/
  demo-gsi/            # demo -> deterministic synthetic live-player GSI JSONL + validation/coverage tools
  enemy-economy/       # offline demo ground truth, observable evidence records, evaluation harness, pilot probes, behavior calibration
  economy-foundation/  # both-team historical corpus analysis + adaptive/interval/outcome/forecast/smoothing calibration/simulation
```

## Build and test

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

CI (`.github/workflows/ci.yml`) runs on Ubuntu and Windows with Cargo caching
and `cache-on-failure`. No release/publish workflow exists.

## Running

```sh
cargo run -p gegenschlag-engine -- --data-dir /tmp/gegenschlag --port 3791 --stdio
```

See `gegenschlag-engine --help`. The engine is normally spawned by DemoLab's
Electron main process with an explicit `--data-dir`; stdout carries protocol
messages only and logs go to stderr.

## Security and privacy

- GSI listener binds `127.0.0.1` only and validates the cfg auth token with a
  constant-time comparison. Tokens are never logged, returned over the
  protocol or persisted in session payload logs.
- No hidden network access, no control port, no game memory/hooks/input
  simulation. Capture uses OBS Studio (external GPL-2.0 process, not linked or
  bundled) display capture over a loopback-only obs-websocket v5 client; OBS
  Game Capture/Window Capture and HLAE/injection are never used. The clean-game
  HLAE preflight is best-effort only (not an anti-cheat/VAC guarantee). Capture
  config (`capture.json`, OBS WebSocket password) is hardened `0600` on Unix;
  the password is never logged/returned/placed in OBS argv. Captured frames are
  local-only under session dirs, capped by `maxFrames`.
- Raw GSI payloads, sessions, manual overrides and snapshots are persisted
  locally under the selected data directory; `<dataDir>/gsi.json` is hardened
  to owner-only `0600` on Unix.
- Full rules/prices/ledger/history/replay frames and suggestions are computed
  locally; optional `<dataDir>/calibration.json` overlays are validated and
  never fetched from the network. Vision runtime remains trait/type/stub only.

## OCR validation baseline (vision phase prep)

The local PP-OCRv6 small/medium OCR inference baseline is validated and
documented in this repository: [`docs/ocr-inference-validation.md`](docs/ocr-inference-validation.md)
plus `scripts/ocr/` (`MODEL_PINS.json`, validation scripts, Rust probe,
deterministic fixtures/golden outputs and committed CS2 HUD/killfeed/scoreboard
screenshots for OCR/vision checks). It uses the clean-room `ocr-rs` fork +
published `mnn-runtime` 0.1.0 with the pinned prebuilt MNN 3.6.1 archive
(build-time only; runtime local/offline). Model binaries stay in the
`k0vaclanker/ocr-rs` fork/Hugging Face source repos and are not committed here.
Run `scripts/ocr/validate-ocr.sh --quick --with-screenshots` for the quick
baseline + reference-screenshot smoke check.

### Vision/OCR extraction validation (model-free core + headless CLI)

Pure segmentation/entity/evidence/identity/timing/icon contracts live in
`gegenschlag-core::vision` (+ `identity`, `evidence`) and are unit-tested
without models. The workspace CLI `gegenschlag-vision` consumes external probe
OCR JSON and emits structured killfeed/scoreboard extraction with warnings,
identity resolution, observations and ROI scaling. Local validation against the
8 captured killfeed frames, 2 scoreboard screenshots, synthetic resolution/
layout/equipment fixtures (plus upscaled geometry variants) is documented with
metrics/failure modes in
[`docs/vision-extraction-validation.md`](docs/vision-extraction-validation.md);
scripts are `scripts/ocr/vision-validation.py`,
`scripts/ocr/compare-ocr-tiers.py` (small vs medium:
`fixtures/vision/validation/tier-comparison.json`; medium costs ~4.4× disk,
~2.7× RSS and ~5–9× latency without fixing known failures, so small remains
the default) and `scripts/vision/probe-weapon-icons.py` (weapon icon extraction
is blocked by the missing `csgo/pak01_dir.vpk` index locally; synthetic
placeholder manifest fixtures + pure scorer/seam are in place). The CLI also
has a pure headless `bridge` command wrapping extraction output into a
validated `ObservationBatch` / `economy.observe`-compatible `visionBatches`
payload (`fixtures/vision/bridge/`, tested through core adaptation and engine
`economy.observe`; no runtime capture/OCR/UI ingestion is wired).
Model-dependent runs stay local under gitignored `eval/vision/`; no OCR
models/capture deps were added to the default engine binary, and the reserved
`vision.observation` protocol remains additive/stub-only.

## OBS capture validation

OBS Studio is not bundled/downloaded. Target pin is OBS Studio **33.0.3** with
bundled **obs-websocket 5.7.6**; Linux managed mode isolates config via
`<dataDir>/obs/config`, Windows managed mode expects a writable portable OBS
root (`--portable`). Local unit/integration tests run end-to-end against the in-process mock
obs-websocket v5 server (`gegenschlag_capture::mock::MockObsServer`), and a
reproducible real-engine runnable smoke script is available at
[`scripts/obs-real-smoke.py`](scripts/obs-real-smoke.py). Real Linux X11 display
capture was validated with apt OBS **32.1.0** (obs-websocket 5.7.2) under the
1366x768 `DISPLAY=:0` desktop (Firefox fullscreen CS2 video): managed launch,
isolated config, xshm_input_v2 display source, timed/manual 1366x768 frames,
manifest/correlation/replay/status, clean WS close and OBS stop, and graceful
`OBS_VERSION_UNEXPECTED` warning. The official OBS 33.0.3 Ubuntu 26.04 `.deb`
binary still requires x86-64-v3 (AVX2) and cannot execute on the local Ivy
Bridge CPU; Windows/CS2/VAC runtime validation remains a documented checklist in
[`docs/obs-capture.md`](docs/obs-capture.md).

## License

MIT. Adapted `gegenschlag-gsi` retains MIT OR Apache-2.0 attribution; see
[`NOTICE`](NOTICE) and [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md).

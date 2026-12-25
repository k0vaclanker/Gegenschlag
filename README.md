# Gegenschlag

Clean-room live **Counter-Strike 2 economy companion sidecar** written in
Rust.

`gegenschlag-engine` is a local-only sidecar owned by DemoLab. It receives
Counter-Strike 2 Game State Integration (GSI) payloads on a loopback-only
HTTP listener, persists raw sessions under a local data directory, derives
transparent live economy state with explicit provenance/unknowns, and speaks
newline-delimited JSON over stdio (`protocol: 0`, unstable).

> Status: slice 2 economy depth (full versioned rules/prices + parity fixture
> and calibration overlay seam, per-round/player ledger/history, deterministic
> replay frames/events, actual-vs-affordability loadout metrics, real
> buy/force/drop suggestions and calibrated enemy priors, hardened `gsi.json`
> permissions). The protocol is intentionally malleable; there is no
> backwards-compatibility promise yet.

## Workspace

```text
crates/
  gegenschlag-gsi/     # adapted cs2-gsi model/listener/cfg/steam (MIT OR Apache-2.0 attribution)
  gegenschlag-core/    # pure versioned rules/prices/calibration/parity, ledger, loadout, overrides, suggestions, vision stubs
  gegenschlag-engine/  # binary `gegenschlag-engine`: CLI, session store, derivation/replay, NDJSON protocol
docs/
  protocol.md          # NDJSON stdio protocol v0 contract + snapshot/override/replay/calibration schemas
  rules.md             # versioned ruleset, prices, templates, parity fixture and calibration notes
fixtures/
  gsi/                 # synthetic GSI payloads/sequences (no real players/tokens)
  parity/              # anonymized compact demo-corpus parity fixture (no raw demos/player data)
  protocol/            # protocol fixture JSONL (slice1 checkpoint + slice2 transcript)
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
  simulation.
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
deterministic fixtures/golden outputs and 3 committed static CS2 HUD reference
screenshots for quick OCR/vision smoke checks). It uses the clean-room `ocr-rs`
fork + published `mnn-runtime` 0.1.0 with the pinned prebuilt MNN 3.6.1 archive
(build-time only; runtime local/offline). Model binaries stay in the
`k0vaclanker/ocr-rs` fork/Hugging Face source repos and are not committed here.
Run `scripts/ocr/validate-ocr.sh --quick --with-screenshots` for the quick
baseline + reference-screenshot smoke check.

## License

MIT. Adapted `gegenschlag-gsi` retains MIT OR Apache-2.0 attribution; see
[`NOTICE`](NOTICE) and [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md).

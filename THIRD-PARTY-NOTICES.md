# Third-party notices

See [`NOTICE`](NOTICE) for full provenance and attribution.

| Component | Source | License | Usage |
| --- | --- | --- | --- |
| `gegenschlag-gsi` | adapted from `ccc007ccc/cs2-gsi` / `k0vaclanker/cs2-gsi` @ `e8dc5b3` | MIT OR Apache-2.0 | GSI model, listener, cfg writer, Steam discovery |
| OBS Studio 33.0.3 + obs-websocket 5.7.6 | `obsproject/obs-studio` (external program, not bundled/linked) | GPL-2.0 | local display-capture service over obs-websocket v5; user-installed |
| Rust crates | crates.io, exact pins in `Cargo.lock` | per-crate | see `Cargo.lock` (adds `base64 =0.22.1`, `sha1 =0.10.7`, `sha2 =0.10.9` for local WebSocket/auth) |

Upstream license texts for `gegenschlag-gsi` are kept alongside the crate:
`crates/gegenschlag-gsi/LICENSE-MIT` and
`crates/gegenschlag-gsi/LICENSE-APACHE`.

## OCR validation tooling (validation-only; not bundled in the engine binary)

- `k0vaclanker/ocr-rs` (fork of `zibo-chen/ocr-rs`, Apache-2.0) — pinned for OCR validation probe/runbook; model artifacts included in that external repo.
- `mnn-runtime` / `mnn-runtime-sys` 0.1.0 and MNN 3.6.1 prebuilt (`zibo-chen/mnn-native-prebuilds`, Apache-2.0) — downloaded/linked only when building the optional OCR validation probe; MNN bundles additional third-party license files in its prebuilt archive.
- PaddlePaddle PP-OCRv6 small/medium models (Apache-2.0) — validated from Hugging Face repos; model files stay outside this repository and are not bundled by the engine build.

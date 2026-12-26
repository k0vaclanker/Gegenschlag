# PP-OCRv6 OCR validation runbook (Linux x86_64 CPU/MNN)

Status: **self-contained, reproducible baseline** (validated 2026-12-25). Scope is
local OCR inference validation only; no sidecar/UI/vision integration code. The
preferred and only supported baseline in this runbook is the `k0vaclanker/ocr-rs`
fork at exact commit `664a945953e46186b37203fa4902a20d60a32809` plus published
`mnn-runtime`/`mnn-runtime-sys` `0.1.0` with the pinned **prebuilt MNN 3.6.1**
archive. The old crates.io `ocr-rs =2.4.1`/`bindgen`/unpinned `dev` prebuilt path
was evaluated and rejected; it is intentionally not part of this runbook.

## TL;DR

- **Published `mnn-runtime` prebuilt MNN 3.6.1 is sufficient and good.** No MNN
  source build, `cmake` build, `bindgen`, or `libclang` is needed. The crate
  downloads and SHA-256-verifies the pinned native archive **at build time**,
  statically links `libMNN.a`, and runs **local-only/offline at runtime**.
- **One-command validation** (works from a fresh Gegenschlag clone):
  `scripts/ocr/validate-ocr.sh --quick` (or full without `--quick`).
  It auto-fetches the pinned sparse `ocr-rs` fork into gitignored
  `prior-art/ocr-rs`, verifies commit/origin/file/model/charset SHA-256s, builds
  the probe with the committed `Cargo.lock`, runs deterministic fixtures, and
  compares golden OCR results. Success ends with `validation assertions passed`.
- **Two options, one contract:** small is the default (~15.7 MB models); medium
  is optional/accuracy-first (~69.5 MB). Both use the same `OcrEngine` pipeline,
  preprocessing config and byte-identical charset; only weights differ.
- **Pinned manifest:** `scripts/ocr/MODEL_PINS.json` is the machine-readable
  source of truth for the fork commit, crate checksums, MNN prebuilt archive,
  model/charset hashes, HF repo revisions/file hashes, licenses, and baseline
  fixtures.
- **Repo hygiene:** model binaries come from the fork/HF and stay out of Gegenschlag
  git; generated checkouts/build/results live under gitignored `prior-art/` and
  `eval/`. Committed OCR artifacts are small deterministic fixtures, golden JSON,
  scripts and pin metadata only.

## Prerequisites

| Requirement | Notes / install |
|---|---|
| Ubuntu 24.04+ with **glibc >= 2.39** | Required by the pinned MNN 3.6.1 Linux x86_64 prebuilt (built on Ubuntu 24.04). Check `getconf GNU_LIBC_VERSION`. `validate-ocr.sh` fails clearly on older glibc. |
| `git`, `curl`, `python3` | `sudo apt-get update && sudo apt-get install -y git curl python3` |
| C/C++ toolchain (`cc`, `c++`) | Needed to compile the small `mnn-runtime-sys` bridge: `sudo apt-get install -y build-essential` |
| Rust/cargo **1.100.1** | Validated version; e.g. `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- --default-toolchain 1.100.1`, then `source "$HOME/.cargo/env"`. Script warns if another version is active. |
| Optional: `uv` + `.venv` | Needed only for the optional HF CLI inspection and Pillow fixture regeneration. Install uv from its official installer, then see below. |
| Network | First run only: sparse clone of the fork (~27 s / ~134 MB in validation), crates.io crates, and the ~4.5 MB MNN prebuilt archive. Validation/inference itself has **no runtime network**. |

Optional Python tooling (exact pins committed):

```bash
# Run from the Gegenschlag repo root (paths relative).
uv venv --python 3.12 .venv
uv pip install --python .venv/bin/python -r scripts/ocr/requirements.lock
# Direct deps: huggingface_hub==2.8.0 (hf CLI 2.8.0), pillow==12.1.1.
# Fallback without uv: python3 -m venv .venv && .venv/bin/pip install -r scripts/ocr/requirements.lock
```

`validate-ocr.sh` itself needs only Python 3 stdlib, Rust/cargo, git, curl and
`cc`/`c++`; it uses the committed fixtures/goldens and does not require Pillow or
the HF CLI.

## Fresh-clone quickstart

Paths below are relative to the repository root.

```bash
# 1. Get this repository (use the branch/PR carrying this runbook until merged).
git clone https://github.com/k0vaclanker/Gegenschlag.git
cd Gegenschlag
# main branch

# 2. Quick validation (auto-clones ocr-rs, builds probe, golden checks; ~1-7 min first build).
scripts/ocr/validate-ocr.sh --quick

# 3. Full validation (adds small 720p HUD + medium two-line labels golden cases).
scripts/ocr/validate-ocr.sh

# 3b. Optional quick smoke on committed reference CS2 HUD screenshots (small model).
scripts/ocr/validate-ocr.sh --quick --with-screenshots

# Optional: verify downloaded/inspected HF provenance files (needs .venv above).
scripts/ocr/fetch-hf-models.sh            # downloads pinned HF repos to prior-art/hf-models/
SKIP_DOWNLOAD=1 scripts/ocr/fetch-hf-models.sh  # offline hash verification of existing files
```

Environment overrides (all optional; defaults work from a fresh clone):

- `OCR_RS=/path/to/ocr-rs`: use an existing checkout or let the script bootstrap
  that path. The default is `prior-art/ocr-rs`. HEAD must be the pinned commit and
  origin must normalize to `k0vaclanker/ocr-rs`; otherwise the script errors with
  recovery instructions. The generated probe manifest points at `$OCR_RS`, so
  temp-path overrides work even when `prior-art/ocr-rs` is absent.
- `MODEL_PINS`, `FIXTURES_DIR`, `GOLDEN_DIR`, `RESULTS_DIR`, `PROBE_DIR`,
  `PROBE_TARGET_DIR`, `MODELS_DIR`, `PYTHON_BIN`, `REGEN_FIXTURES=1`.
  Defaults: pins under `scripts/ocr/`, fixtures/goldens under
  `scripts/ocr/baselines/`, probe/raw results under gitignored `eval/ocr/`.

If the fork directory is missing, the script does a shallow sparse fetch of the
exact commit into `prior-art/ocr-rs` (gitignored), then verifies origin, HEAD,
14 pinned fork source files, all four `.mnn` files and both charsets against
`MODEL_PINS.json`. If a prerequisite is missing (git/curl/python3/cargo/rustc/
cc/c++/glibc/Pillow-for-regeneration) the script prints the install/setup command
and exits non-zero.

## What gets created / what is committed

Committed under `scripts/ocr/` (small, reviewable, reproducible baseline):

| Path | Purpose |
|---|---|
| `MODEL_PINS.json` | Machine-readable pins: ocr-rs repo/commit/source hashes, crate checksums, MNN prebuilt archive SHA/size/source, small/medium model+charset hashes, HF repo revisions/file hashes, licenses, fixture hashes. |
| `validate-ocr.sh` | Bootstrap clone + pin/hash verification + locked probe build + fixture runs + golden comparison. |
| `fetch-hf-models.sh` | Optional pinned HF repo download/offline verification; reads `MODEL_PINS.json`. |
| `make_fixtures.py` | Deterministic synthetic CS2-like fixture generator (Pillow; optional regeneration). |
| `requirements.txt`, `requirements.lock` | Exact Python direct deps + full locked env (`huggingface_hub==2.8.0`, `pillow==12.1.1`, transitives). |
| `probe/Cargo.toml`, `probe/Cargo.lock`, `probe/src/main.rs` | Validation CLI and exact transitive Rust lock; probe path is rewritten to `$OCR_RS` by the script. |
| `baselines/fixtures/*.png` | 7 deterministic synthetic fixtures (labels, killfeed, RGBA killfeed, scoreboard, 720p HUD, blank, tight line). |
| `baselines/golden/*.json` | Golden small/medium OCR outputs (texts exact, confidence/bbox with tolerance); no timings/paths. |
| `baselines/screenshots/*.jpg` | 3 user-provided static 1366×768 CS2 HUD reference screenshots + README/hashes for quick OCR/vision smoke checks until real Windows/CS2 captures exist; not golden assertions yet. |
| `baselines/screenshots/obs-firefox-cs2/` | 8 user-approved actual frames captured through the real sidecar OBS display-capture path (OBS 32.1.0/X11) from fullscreen Firefox CS2 video, sorted for killfeed rows (2–4 rows) with manifest (hashes/capture timestamps/GSI correlation metadata/OCR hints) for future killfeed OCR/vision fixtures. |
| `baselines/screenshots/cs2-video-scoreboards/` | 2 user-saved 1366×768 lossless PNG full in-game scoreboard screenshots from the same Firefox CS2 video (both rosters K/D/A/HS%/DMG, round history, HUD, killfeed) with manifest/hashes/OCR hints for scoreboard OCR/vision fixtures. |

Generated locally and gitignored (never commit): `prior-art/ocr-rs/`,
`prior-art/hf-models/`, `eval/ocr/probe/`, `eval/ocr/results/`.

Expected key output from full validation (timing lines are machine-specific and
printed only for information; golden JSON excludes timings):

```text
pins verified: 14 source files, 4 models, 2 charsets
golden baseline matched: medium_labels, small_blank, small_hud, small_killfeed_rgba, small_labels
timings below are machine-specific/indicative (golden files exclude timings):
  medium_labels: load=...ms cold=...ms warm_median=...ms rss=...kB results=2
  small_blank: ... results=0
  small_hud: ... results=16
  small_killfeed_rgba: ... results=2
  small_labels: ... results=2
validation assertions passed
```

Golden comparison asserts exact fixture SHA-256, exact `ocr-rs`/MNN versions,
result counts, exact recognized texts, confidence within `0.05` absolute, and
bbox x/y/w/h within `2` px. Timings/raw JSON go to `eval/ocr/results/*.json` for
inspection only.

**Fresh-clone verification evidence (2026-12-25):** a clean shallow clone of the
runbook branch (then in `demo_lab`, commit `aeedfef`; scripts/docs migrated
unchanged to Gegenschlag) was tested on this machine. `scripts/ocr/validate-ocr.sh --quick` auto-fetched
the sparse fork (`prior-art/ocr-rs`, 134 MB, pinned commit verified), downloaded
the verified MNN prebuilt and crates, compiled the probe from scratch in
~5m03s, matched golden cases and ended with `validation assertions passed`.
The full run also passed in the same fresh clone (`medium_labels`, `small_blank`,
`small_hud`, `small_killfeed_rgba`, `small_labels`). A fresh pinned HF download
via `fetch-hf-models.sh` plus `SKIP_DOWNLOAD=1` re-verification also passed for
all four repos; missing prerequisites/HF files produced clear error guidance.

## Pinned baseline and provenance

Authoritative machine-readable version: `scripts/ocr/MODEL_PINS.json`.

| Component | Pin | License |
|---|---|---|
| `ocr-rs` fork | `https://github.com/k0vaclanker/ocr-rs` @ `664a945953e46186b37203fa4902a20d60a32809` (Cargo version `2.4.1`, unpublished fork HEAD; models added in `de823d33a76eb2123038be27319da74168bdc069`) | Apache-2.0 |
| `mnn-runtime` | crates.io `0.1.0`, checksum `4f2710f326ac586e6e9ab7906c94c7ab36f85dcb9f66020d55ebb09843af1c7e`, features `prebuilt` + `mnn-threadpool` | Apache-2.0 |
| `mnn-runtime-sys` | crates.io `0.1.0`, checksum `d46c397d53097d9b9aef77a61a285be2099351e91a5d73b4ac2798029eef0038` | Apache-2.0 |
| MNN prebuilt | `zibo-chen/mnn-native-prebuilds` tag `mnn-3.6.1-d407447e-r1`, package `mnn-3.6.1-d407447e-r1-linux-x86_64`, archive `mnn-3.6.1-d407447e-r1-linux-x86_64.tar.gz`, 4,552,825 B, SHA-256 `f1cf3e509deb82769db038f55af7eb63aeab1c5ffd8d4ba80efbf9af38b17474`; MNN `3.6.1` source commit `d407447ed56c4121a11ccbd266dc184ca1ead0c2` | Apache-2.0 (+ bundled flatbuffers/protobuf/rapidjson/half notices) |
| MNN platform/link | Linux x86_64 GNU, `MNN_USE_SSE=ON`, static `libMNN.a` (no `libMNN.so` at runtime), minimum glibc **2.39**; CPU only | — |
| Models small | `PP-OCRv6_small_det.mnn` 4,965,224 B `2c6277ab…`; `PP-OCRv6_small_rec.mnn` 10,646,760 B `ed59cc29…`; `ppocr_keys_v6_small.txt` 74,947 B `b5f2bfe2…` | Apache-2.0 |
| Models medium | `PP-OCRv6_medium_det.mnn` 31,078,716 B `a174009e…`; `PP-OCRv6_medium_rec.mnn` 38,382,108 B `11bbedb5…`; `ppocr_keys_v6_medium.txt` 74,947 B `b5f2bfe2…` (byte-identical to small charset) | Apache-2.0 |

Full model hashes are in `MODEL_PINS.json` and verified by `validate-ocr.sh`.
The MNN archive's own manifest contains source-lock/patches and third-party
license files; if distributing a sidecar later, include MNN's `LICENSE-MNN.txt`
and bundled third-party notices. No Windows build is validated here; the crate
has future `windows-x86_64` MSVC prebuilt support requiring static CRT (and
falls back to source build for GNU targets). Keep Windows packaging deferred.

Hugging Face provenance repos (all `PaddlePaddle/*`, Apache-2.0, public) are
recorded in `MODEL_PINS.json` with exact revisions and file SHA-256s:

- `PP-OCRv6_small_det` @ `106c9759…` — **Paddle static only**
  (`inference.json` + `inference.pdiparams`, no safetensors/config).
- `PP-OCRv6_small_rec_safetensors` @ `fe049fb1…` — safetensors (250 F32 tensors),
  HF config/preprocessor, charset in `inference.yml`.
- `PP-OCRv6_medium_det_safetensors` @ `4236c2b6…` — safetensors (350 F32 tensors).
- `PP-OCRv6_medium_rec_safetensors` @ `024cad6a…` — safetensors (269 F32 tensors);
  upstream metadata has a copy-paste `pp_ocrv6_small_rec` type/tag quirk, but
  README/weights are medium (`hidden_size 192`, 76.7 MB).

Small/medium share identical preprocessing (`inference.yml` differs only in
model name; rec `preprocessor_config.json` byte-identical) and byte-identical
18,708-entry charsets (`inference.yml PostProcess.character_dict` == fork
`.txt`). HF `preprocessor_config.character_list` includes synthetic `"blank"`/
padding markers; do not feed it directly to `RecModel` — use the `.txt` file.
The public HF repos also have separate `_onnx`/`_safetensors` variants for some
models; they were noted but not used by this baseline.

### Model conversion / provenance status

- Fork MNN files are pre-converted artifacts committed in the fork (upstream
  commit `de823d33…`); their sizes are ~0.35-0.5x the F32 source weights,
  consistent with FP16 MNN conversion. Their runtime behavior, charsets and
  preprocessing match the HF sources and they load/run on MNN 3.6.1.
- The fork repo has no embedded per-model conversion manifest; the exact
  `mnnconvert` invocation/checksums were not independently reproduced here.
  Conversion is **offline/build-time only, never runtime**.
- Documented pipeline if provenance must be regenerated later: obtain Paddle
  inference or ONNX weights (Paddle static directly; HF safetensors via
  PaddleOCR/Transformers export, or official HF `_onnx` repos), run
  `paddle2onnx` where needed, then `mnnconvert -f ONNX --modelFile model.onnx
  --MNNModel model.mnn --bizCode mnn [--fp16]` (fork helper:
  `prior-art/ocr-rs/script/convert_paddle_to_mnn.py`; default FP16), and extract
  `PostProcess.character_dict` from `inference.yml`. These conversion tools and
  Paddle/Transformers are not installed by this runbook; before shipping, either
  pin the fork `.mnn` artifacts by SHA-256 (validated baseline here) or rerun
  offline conversion and record checksums in `MODEL_PINS.json`.
- Model binaries are not committed to Gegenschlag; they live in the pinned fork git
  repo (fetched into gitignored `prior-art/ocr-rs`) and upstream HF repos.

### Why not crates.io `ocr-rs =2.4.1`

The published crates.io crate is older code than the fork HEAD, pulls an
**unpinned mutable `MNN-Prebuilds/dev`** archive without checksum, and needs
`bindgen`/`libclang` plus a C++ wrapper. It was useful only as a historical
alternative; it is dropped from the runbook. The preferred path uses only the
published, checksum-carrying `mnn-runtime` crate plus the pinned fork source.

## Measured baseline (machine-specific, indicative)

Validated on Intel i5-3337U (2 physical cores/4 logical threads, old Ivy Bridge,
no AVX2), 5.6 GiB RAM, Ubuntu glibc 2.43, with unrelated desktop load (~1.6-4.8
load average). **Treat timings as order-of-magnitude only**; golden files exclude
them. CPU only, fixed threads=2 (best on this machine; default 4 was slower).

| Case | Tier | Warm/cold | Peak RSS | Notes |
|---|---|---:|---:|---|
| `cs2_labels_crop.png` 660×130 (2 lines) | small | ~0.58-0.64 s warm; ~0.66-0.80 s cold | ~167 MB | 2/2 texts exact; load ~47 ms |
| `killfeed_rgba.png` 480×96 | small | ~0.43-0.50 s | ~128 MB | 2/2 texts exact; RGBA input works |
| `blank_400x100.png` | small | ~0.07-0.09 s | ~59 MB | 0 results, no error |
| `cs2_hud_720p.png` 1280×720 | small | ~1.56-1.68 s | ~183-189 MB | 16 intended boxes; 8 OS threads via parallel rec |
| `cs2_labels_crop.png` 660×130 (2 lines) | medium | ~3.07-3.34 s | ~420 MB | same 2/2 texts exact; ~5x small |
| 1280×720 HUD | medium | ~12.2 s (earlier 4-thread run) | ~510 MB | accuracy-first option, not real-time here |

Known engine/model-loading constraints (documented for the next phase):

- MNN's CPU thread pool is process-global and initialized by the first model;
  initializing with 2 threads then requesting 4 later fails with
  `ThreadCountLimited` (wrapped as `ModelLoadFailed`). Load all models with one
  fixed budget (or largest first); keep a single OCR worker/queue.
- `bbox.score` is hard-coded `1.0` by this `ocr-rs` postprocessing path; use the
  recognition `confidence` (and `min_result_confidence`, default 0.5) for gating.
- Detector input `x [1,3,-1,-1]`, recognizer input `x [1,3,48,-1]`, output
  `fetch_name_0 [-1]`; small/medium pairs have identical interfaces. Blank input
  returns an empty result list; missing model paths return a load error.

## Two-option configuration (small default, medium optional)

Both tiers use the same contract: CPU backend, precision Normal, fixed thread
budget (2 on this 2C/4T machine; adapt to physical cores on modern Windows CPUs,
cap ~4), `OcrEngine::new(det, rec, charset, Some(config))`, no orientation model
required, engine kept alive and reused. Only load the selected tier.

| Option | Artifacts | Size | Role |
|---|---|---:|---|
| **small** (default) | small det + rec + `ppocr_keys_v6_small.txt` | ~15.7 MB | Default local CS2 crop/HUD OCR; fast enough for crop polling on this old CPU |
| **medium** (optional) | medium det + rec + `ppocr_keys_v6_medium.txt` | ~69.5 MB | Accuracy-first option / faster machines; same pipeline/config/charset |

Ship/pin pre-converted `.mnn` + charset files with the manifest hashes and
Apache-2.0 notices; no conversion or network at runtime. Decide bundling later
(e.g. small bundled, medium optional managed artifact; no automatic runtime
download).

## Feeding CS2 crops later

- Pass decoded RGB/RGBA `image::DynamicImage` crops to
  `OcrEngine::recognize(&image)`; results carry `text`, recognition
  `confidence`, and pixel `bbox` (rect x/y/w/h + optional 4-point corners) in the
  input crop coordinates. Keep the crop origin/scale to map back to screen ROIs.
- Prefer tight crop regions (killfeed row, scoreboard cells, HUD labels): they
  are much faster than full frames and avoid background false positives. Natural
  spacing can split one visual row into several boxes (`B SITE`, `BUY`, `[B]`;
  `5 / 2` → `5/2`), so group boxes by row/Y and filter with confidence/ROI
  geometry. Decorative vertical bars produced low-confidence spurious boxes; the
  default `min_result_confidence=0.5` filters some, so keep gating thresholds.
- CS2 names may contain scripts outside PP-OCRv6's official ~50
  Latin/Chinese/Japanese languages; the fork also contains PP-OCRv5 script
  models (e.g. Cyrillic/Korean) if later needed (not validated here). Real
  Windows/CS2 frame and ROI calibration validation remains deferred.

## Reference CS2 HUD screenshots (quick checks)

Three user-provided static CS2 gameplay screenshots (1366×768 RGB JPEGs,
committed with permission) live in `scripts/ocr/baselines/screenshots/` with
their own `README.md`, exact hashes and visible-HUD notes:

- `csscreen1.jpg` — Dust II tunnel/stairs HUD: top economy/equipment bar,
  `$2150`, AK-47, killfeed rows, 1:27 / 1-3.
- `1080p-2kills-cs2-screen.jpg` — Lower Tunnel / Butterfly Knife, `$150`,
  1:42 / 7-5, killfeed rows.
- `3kills-1080p-screen.jpg` — Bombsite B / M4A1-S, `$550`, 8-5, killfeed rows.

They give real-looking CS2 HUD text for quick OCR/vision smoke checks and ROI
framing while Windows/CS2 capture is deferred. They are **not golden accuracy
assertions** (filenames say `1080p` but frames are 1366×768; no ROI/UI-scale
calibration yet). Run `scripts/ocr/validate-ocr.sh --quick --with-screenshots`
to verify hashes and check the small model finds HUD text (>=5 results each;
sample texts printed; raw JSON under gitignored `eval/ocr/results/`). Hashes are
recorded in `MODEL_PINS.json` (`reference_screenshots`).

## PP-OCRv6 small vs medium comparison (2026-12-26)

Reproducible local comparison on the committed OCR/vision fixtures (8 captured
killfeed frames, 2 scoreboard PNGs, 7 deterministic synthetic fixtures, 3
reference HUD screenshots) using the same probe, preprocessing, charsets and
extraction pipeline as above. Script:

```bash
cargo build --locked --release -p gegenschlag-vision
python3 scripts/ocr/compare-ocr-tiers.py \
  --probe-bin eval/ocr/probe/target/release/ocr-probe \
  --models-dir prior-art/ocr-rs/models \
  --cli-bin target/release/gegenschlag-vision \
  --out-dir eval/ocr/tier-comparison \
  --summary-out fixtures/vision/validation/tier-comparison.json
# add --reuse-ocr to reuse already generated raw probe JSON under eval/
```

Raw probe JSON/logs stay gitignored under `eval/`; the committed
`fixtures/vision/validation/tier-comparison.json` stores compact metrics,
failures, text diffs and thread-benchmark results only. Machine: Intel
i5-3337U (2 physical/4 logical threads, no AVX2), 5.6 GiB RAM, Ubuntu
glibc 2.43, CPU-only MNN 3.6.1; all timings are **machine-specific and noisy**
(other desktop load/CPU frequency variance produced ~2x run-to-run spreads).

### Footprint

| Tier | det + rec + charset (bytes) | MiB | Ratio |
|---|---:|---:|---:|
| small | 4,965,224 + 10,646,760 + 74,947 = 15,686,931 | 14.96 | 1.00× |
| medium | 31,078,716 + 38,382,108 + 74,947 = 69,535,771 | 66.31 | **4.43×** |

### Extraction accuracy / field differences (small vs medium)

Same committed ground truth and profiling as
[`vision-extraction-validation.md`](vision-extraction-validation.md) §7:

| Variant | Killfeed strict small / medium | Killfeed row count small / medium | Scoreboard failures small / medium |
|---|---:|---:|---:|
| base 1366×768 | 21/23 / **22/23** | 8/8 / 8/8 | **1** / 2 |
| upscaled 1920×1080 | 22/23 / 22/23 | 8/8 / 8/8 | 3 / 3 |
| upscaled 2560×1440 | **22/23** / 20/23 | **8/8** / 7/8 | 2 / 2 |
| total | **65/69** / 64/69 | 24/24 / 23/24 | **6** / 7 |

What medium actually changes/fixes (and what it does not):

- **Medium fixes one base overlay failure:** on `s2_15` row 1 (red death
  overlay) medium reads the victim `certa1n` (strict +1 on base); small keeps
  the victim explicit `null` with the assist preserved (no fabrication).
- **HS% 70 is not fixed:** small reads `78` on base and misses the cell in
  upscaled variants (`None`); medium reads `76` in every variant. Neither
  matches the human-transcribed `70` — medium changes the misread, not the
  accuracy.
- **Faded `s1_19` row is not fixed:** both tiers still lose the faded killer
  `certa1n`/assist structure; medium additionally mangles the victim text
  (`aobpeok Shten1k`/`Lopeok Shten1k`/`Laobpeiok Shten1k`, unresolved) whereas
  small preserves raw text/unresolved identities more cleanly on base.
- **Upscaled 1080p ties strict rows (22/23)** after the attached-tag-noise
  roster-split fix in small; but medium misreads complete half-wins as
  `[1, 1]` and therefore derives team score `2` instead of `8` (small keeps
  the incomplete `[7, None]` and explicit no-derivation/conflict handling).
- **Upscaled 1440p medium is worse for killfeed:** 20/23 strict, 7/8 exact row
  counts (`s2_17` missing row + extra row, misassigned roles) vs small 22/23,
  8/8. For scoreboard medium recovers the 8-6 half-wins but fails row-0
  identity (`2|donk666` unresolved) and still misreads HS% `76`; small has
  2 failures too (missing second half-win digit, missing HS%).
- Base scoreboard medium also drops row-0 assists (`None` vs small correct
  `4`), so base scoreboard failures are 2 (medium) vs 1 (small).

Validation ROI probe costs (`--roi` crop, 2 threads, warmup=0/runs=1, mean
cold recognize): killfeed small ~1.5–2.4 s vs medium ~8.9–12.4 s (~5–6×);
scoreboard small ~6.6–8.9 s vs medium ~32.9–69.5 s (~5–8×). Peak RSS:
small ~158–191 MB vs medium ~437–526 MB. Details per variant/frame are in
`fixtures/vision/validation/tier-comparison.json` (`ocrPerformance`).

### Synthetic fixtures (7 deterministic PNGs)

Run with each fixture's golden `min_conf` where a golden exists (`0.0`
labels/HUD, `0.5` blank/RGBA killfeed), else `0.15`; threads=2, warmup=0,
runs=1. Golden text-exact comparison: **small 4/4, medium 3/4**.

| Fixture | small results | medium results | Notes / diff |
|---|---:|---:|---|
| `blank_400x100.png` | 0 | 0 | both return empty, no error |
| `cs2_labels_crop.png` | 2 | 2 | identical texts both match golden |
| `killfeed_crop.png` | 2 | 2 | identical texts |
| `killfeed_rgba.png` | 2 | 2 | RGBA input works; identical texts match golden |
| `tight_line_604x52.png` | 1 | 1 | identical texts |
| `scoreboard_crop.png` | 28 | 24 | medium drops 4 small tokens (`1`,`1`,`I`,`I`) |
| `cs2_hud_720p.png` | 16 | 14 | golden fail for medium: misses `5/2`,`B SITE`,`BUY`,`[B]`; emits merged `5 / 2`, `B SITE BUY [B]` |

Synthetic cold-run scale: small ~0.08–1.8 s, medium ~0.44–8.75 s; peak RSS
small ~58–183 MB, medium ~232–494 MB (blank/labels/RGBA/RGBA/HUD).

### Reference HUD screenshots (3 committed 1366×768 JPEGs, non-golden)

Full-frame `--min-conf 0.5`, threads=2, warmup=0, runs=1. Both tiers find
**11/11** visible quick-check anchors (`$2150`, `AK-47`, `1:27`,
`Tunnel Stairs`; `$150`, `1:42`, `Lower Tunnel`, `Butterfly Knife`; `$550`,
`Bombsite B`, `M4A1-S`). Raw token output differs without a clear accuracy
winner (small 84 total tokens vs medium 85): e.g. medium reads more
`3kills` skin/player fragments (25 vs 18 tokens) and recovers fuller
`AK-47 | Inheritance` on `csscreen1`, but emits fewer tokens on
`1080p-2kills` (31 vs 37) and different CJK/player fragments. These
screenshots remain smoke checks, not golden accuracy assertions.

Cold latency/RSS: small ~3.0–4.5 s / ~175–178 MB; medium ~17.4–23.9 s /
~486–495 MB (~5–6× slower, ~2.8× RSS).

### Thread / warm-cold timing behavior (probe `--mode engine`)

Warm median ms (cold first-run ms) on this 2C/4T CPU; each cell fresh process
with warmup=1 and 2–3 timed runs. MNN thread work scales only to the old 2
physical cores and higher thread counts add CPU/sys overhead rather than
speedup:

| Fixture | Tier | threads=1 | threads=2 | threads=4 |
|---|---|---:|---:|---:|
| `cs2_labels_crop.png` | small | 1279 (1395) | **853 (1019)** | 980 (1195) |
| | medium | 5392 (5334) | **4222 (6672)** | 5380 (5076) |
| `killfeed_rgba.png` | small | 1320 (1062) | **640 (1095)** | 945 (830) |
| | medium | 4117 (3779) | **2818 (2889)** | 3493 (3695) |
| `cs2_hud_720p.png` | small | 3105 (3083) | **2281 (2038)** | 3042 (3523) |
| | medium | 38160 (15721) | **20891 (31557)** | 36329 (22798) |

- Model load time: small ~48–67 ms; medium ~197–668 ms (includes MNN weight
  initialization).
- Peak RSS: small ~127–190 MB depending on crop size; medium ~344–515 MB
  (~2.7–2.9×).
- Observed OS threads rise with requested threads (`threads+2` or more; MNN
  worker pool + runtime threads). MNN's CPU thread pool is process-global and
  initialized by the first model: keep one fixed budget (2 here, adapt to
  physical cores, cap ~4) and load only the selected tier in a long-lived
  worker; do not switch thread counts across loaded models in-process.
- CPU time scales ~4–6× for medium (e.g. labels threads=2 user CPU ~6.6 s
  small vs ~33.6 s medium for the same four recognize calls; threads=4 raises
  user+sys CPU further to ~56+12 s medium while wall time does not improve).
- Medium timing on the 720p HUD is noisy/high-variance on this throttled old
  CPU (~16–38 s/run), so treat latency ratios as order-of-magnitude (~5–9×,
  mean warm-median ratio reported in the JSON **7.4×** at threads=2; RSS ratio
  **2.67×**).

### Recommendation / tradeoff

**Keep small as the default/bundled tier; medium stays optional
accuracy-first for faster machines.** On this corpus medium costs **4.43×
disk, ~2.7× RSS and ~5–9× latency/CPU**, does not fix the known HS%/faded-row
failures, loses a killfeed row at 1440p, and introduces a wrong derived team
score on 1080p; its only clear win is one base overlay victim recovery and
some extra screenshot fragments. Re-evaluate medium only with real 1080p/1440p
captures or targeted crop/threshold changes. `gegenschlag-vision` extraction
tier differences are recorded per frame/variant in
deterministic `fixtures/vision/validation/tier-comparison.json`.

## Known limitations / remaining work

1. Real Windows/CS2 frames, capture integration and ROI calibration are not
   validated here (static/synthetic and upstream fixtures only).
2. Resolve model-weight conversion provenance before sidecar release (pin fork
   `.mnn` by SHA and notices, or reproduce offline conversion and record it).
3. Keep the fork git commit + published `mnn-runtime 0.1.0` exact pins with
   committed `Cargo.lock`; no `mnn` source build/bindgen/libclang path needed.
4. Linux prebuilt requires glibc >= 2.39; Windows MSVC static-CRT packaging is
   future work and unvalidated.
5. Real-time budgets on very old CPUs: medium is ~4.4× disk, ~2.7× RSS,
   ~5–9× latency small (see the comparison section); prefer small default.

## Canonical home

This is the canonical OCR validation baseline for the Gegenschlag Rust sidecar
(`k0vaclanker/Gegenschlag`). Everything needed to reproduce it is committed in
this repository (`docs/ocr-inference-validation.md`, `scripts/ocr/`,
`scripts/ocr/MODEL_PINS.json`, `scripts/ocr/baselines/`); generated checkouts,
HF downloads, builds and raw results stay gitignored under `prior-art/ocr-rs/`,
`prior-art/hf-models/` and `eval/ocr/`. Gegenschlag's `docs/ocr-inference-validation.md`
is a pointer only. Keep this repository as the single canonical copy of
`MODEL_PINS.json` and update it on any fork/crate/model bump.

## Vision extraction pipeline follow-up (local/model-dependent)

The probe now additionally accepts `--roi X,Y,W,H` (source-frame crop; output
bboxes are translated back to full target-frame pixels) and `--resize W,H`
(scales the working crop to a target frame size, e.g. `1920,1080` /
`2560,1440`, preserving the full-frame coordinate mapping). Default invocation
behavior and golden comparisons are unchanged.

The model-free extraction/segmentation layer is the workspace binary
`gegenschlag-vision` (`crates/gegenschlag-vision-cli`, pure core, no OCR/image
deps in default CI) plus `scripts/ocr/vision-validation.py`. Together they run
PP-OCRv6 small (optionally medium) over the committed killfeed/scoreboard
fixtures, emit per-frame structured killfeed/scoreboard extraction JSON with
warnings/identity resolution, compare against human-transcribed expected
annotations and exercise upscaled geometry variants. Current validation
results, failure modes, weapon-icon extraction blocker, and resolution
calibration caveats are documented in
[`vision-extraction-validation.md`](vision-extraction-validation.md). Model
runs remain local/gitignored (`eval/vision/`); raw OCR outputs and models are
never required by default workspace tests/CI.

# Vision/OCR extraction validation: killfeed + scoreboard segmentation

Status: **pure/core + headless extraction blocks validated against committed
CS2 video-derived fixtures, with fixture-robustness/OCR-normalization follow-up
and a headless vision→economy observation bridge (2026-12-25/26)**. This is an
offline/local validation pipeline and model-free Rust library/CLI only — the
engine provider remains the `DisabledVisionProvider` stub (`vision.status`
`available:false, provider:"stub"`), no runtime capture/OCR/provider is wired
into `gegenschlag-engine`, and no images/models are added to the default
workspace binary. The standalone PP-OCRv6 MNN probe and model files remain
external/pinned/gitignored as documented in
[`ocr-inference-validation.md`](ocr-inference-validation.md) (which also
carries the small-vs-medium comparison).

Related: [`protocol.md`](protocol.md) §8 (reserved `vision.observation` event
and additive shapes), [`obs-capture.md`](obs-capture.md), `fixtures/vision/`
and `scripts/ocr/`.

## 1. Architecture (pure core + model-free CLI + optional external OCR probe)

| Path | Purpose |
|---|---|
| `crates/gegenschlag-core/src/vision/layout.rs` | `NormalizedRect`/`PixelRect`, versioned `RoiProfile` (`cs2-16x9-normalized-v1`) in viewport fractions with validation/scale helpers |
| `crates/gegenschlag-core/src/vision/ocr.rs` | OCR token/bbox geometry, invisible/odd-whitespace normalization, confidence/length filters, resolution-independent row grouping (`group_rows`), gap/bounds helpers |
| `crates/gegenschlag-core/src/vision/killfeed.rs` | Killfeed ROI row segmentation + entity recognition (killer/assists/victim colour hints, punctuation-tolerant weapon/marker aliases, confidence gating, roster mention splitting tolerant of attached OCR tag noise, observations conversion) |
| `crates/gegenschlag-core/src/vision/scoreboard.rs` | Scoreboard detection, header/mode/map/timer, team blocks/scores/alive/sides, half-win/round-history parsing, roster rows with money/KDA/HS%/DMG and optional Equip column, OCR numeric normalization/range guards, identity resolution, observations |
| `crates/gegenschlag-core/src/identity.rs` | SteamID-first conservative identity resolver (aliases, OCR-confusables, homoglyphs, side gating, review-only fuzzy tier, bounded roster mention scanner `find_mentions`) |
| `crates/gegenschlag-core/src/evidence.rs` | Pure per-round evidence buffer/auditor: dedup, malformed/low-confidence/dead-killer/ghost/side rejection, GSI local-anchor inviolability, scoreboard death-delta caps, killfeed↔scoreboard cross-validation |
| `crates/gegenschlag-core/src/vision/timing.rs` | Pure `TabHoldDetector` debounce/re-arm state machine, bounded `CaptureBurstScheduler`, capped exponential `CaptureBackoff` (no hooks/timers/OS capture) |
| `crates/gegenschlag-core/src/vision/icon.rs` | Pure weapon-icon template scorer/seam: grayscale resampling, alpha-masked contrast-normalized ZNCC, scale/aspect search, confidence gates, manifest validation + `IconTemplateProvider` |
| `crates/gegenschlag-core/src/provenance.rs` | Additive vision merge helpers (`merge_with_vision`, `tracked_vision`, `vision_confidence_from_score`): GSI > manual > vision > unknown; vision confidence capped at Medium; conflicts surfaced |
| `crates/gegenschlag-vision-cli/` (`gegenschlag-vision`) | Model-free workspace CLI: OCR JSON → structured killfeed/scoreboard/identity/ROI/icon-manifest output plus `bridge` → validated `ObservationBatch` + `economy.observe`-compatible payload (no image/model/network deps) |
| `scripts/ocr/probe/src/main.rs` | External pinned OCR probe extended additively with `--roi X,Y,W,H` and `--resize W,H`; default behavior/goldens preserved |
| `scripts/ocr/vision-validation.py` | Local orchestrator: probe → CLI → expected comparison → scale variants → per-frame JSON + summary (`--reuse-ocr` skips model reruns when raw probe JSON exists) |
| `scripts/ocr/compare-ocr-tiers.py` | Local small-vs-medium comparison over validation fixtures, synthetic fixtures, reference HUD screenshots and thread/RSS/latency benchmarks → compact `fixtures/vision/validation/tier-comparison.json` |
| `scripts/vision/probe-weapon-icons.py` | Local-only weapon-icon extraction prerequisite probe (never downloads/reads old GGSC assets) |

Default `cargo test --locked`, `cargo clippy --locked --all-targets -- -D
warnings`, and `cargo fmt --check` run entirely without OCR models or images:
all parsing/segmentation/identity/evidence/icon tests use pure synthetic
tokens/patterns/fixtures (`fixtures/vision/`). Model-dependent validation is
explicitly local and gitignored under `eval/vision/`.

## 2. Resolution-independent geometry and calibration hooks

ROIs are normalized viewport fractions, not hardcoded 1366×768 pixels:

- `killfeed`: `x=930/1366≈0.6442, y=40/768≈0.0521, w=436/1366≈0.3192,
  h=195/768≈0.2539` (widened from the imported manifest hint `1000,30,366,200`
  because real captured rows extend left of x=1000 when killer+assist text is
  long, e.g. `s2_09`/`s2_17`; the top HUD/economy area is excluded).
- `scoreboard`: `x=220/1366, y=185/768, w=930/1366, h=390/768` (centered panel;
  header/team labels/roster/columns fit).

Pixel rects are derived for any frame size via `RoiProfile::*::to_pixels`
(1366×768 → `930,40,436,195` / `220,185,930,390`; 1920×1080 →
`1307,56,613,274` / `309,260,1307,548`; 2560×1440 →
`1743,75,817,366` / `412,347,1743,731`). All row grouping, thresholds and
matching use token-relative geometry/adaptive tolerance (fraction of median
token height with pixel clamps), so scaled frames produce equivalent rows.

Calibration/extension hooks:

- `gegenschlag-vision --layout <profile.json>` loads a validated custom
  normalized `RoiProfile` (other aspect ratios / UI scales / future OBS
  profiles) instead of the built-in 16:9 profile. `gegenschlag-vision roi
  --width W --height H [--layout ...]` prints pixel rectangles for the
  validation script.
- Probe `--roi` crops to source-frame pixels and reports bbox coordinates in
  full target-frame pixels; `--resize W,H` resizes the ROI crop to a target
  full-frame size (e.g. `1920,1080`/`2560,1440`) for scale-variance testing.
- `--min-token-conf` / `--min-row-conf` (CLI) and `KillfeedConfig` /
  `ScoreboardConfig` fields are tunable/gates; `KillfeedConfig::default()`
  uses `min_token_confidence=0.50` to reject tiny OCR artifacts/HUD noise.
- Pure color-hint helpers (`classify_team_color_rgb/pixels`) are available for
  future pixel sampling; they are not wired into the pure OCR-token CLI yet
  (side hints are currently passed via roster identity resolution / future
  provider).
- Scoreboard side convention is an explicit assumption (`top=CT`, `bottom=T`,
  enabled by `infer_sides_from_layout`) returned in
  `scoreboard.assumptions`; real captures with different layouts can disable
  or override it.
- **Important:** the committed fixtures are 1366×768 16:9 video-derived
  frames. The validation "upscaled" variants resize those same fixtures; they
  exercise geometry/scale handling but are **not** real 1920×1080/2560×1440
  OBS/CS2 captures or UI-scale validation. Real OBS capture calibration
  (UI scale, HUD offsets, non-16:9 monitors) remains deferred and should add a
  pinned profile/calibration fixture per layout.

## 3. Headless OCR / extraction usage (local, model-dependent)

```bash
# 1) Pinned OCR probe/models (once; model files stay in prior-art/ocr-rs/models)
scripts/ocr/validate-ocr.sh --quick --with-screenshots
# 2) Model-free workspace CLI
cargo build --locked --release -p gegenschlag-vision
# 3) Full extraction validation (writes raw OCR under eval/vision/ocr,
#    structural outputs/comparison summary to fixtures/vision/validation/)
scripts/ocr/vision-validation.py \
  --probe-bin eval/ocr/probe/target/release/ocr-probe \
  --models-dir prior-art/ocr-rs/models \
  --cli-bin target/release/gegenschlag-vision \
  --roster fixtures/vision/validation/roster.json \
  --out-dir eval/vision \
  --frames-dir fixtures/vision/validation/frames \
  --summary-out fixtures/vision/validation/summary.json
```

Individual commands:

```bash
# Probe on a full frame ROI (PP-OCRv6 small; optional medium tier)
eval/ocr/probe/target/release/ocr-probe \
  prior-art/ocr-rs/models/PP-OCRv6_small_det.mnn \
  prior-art/ocr-rs/models/PP-OCRv6_small_rec.mnn \
  prior-art/ocr-rs/models/ppocr_keys_v6_small.txt \
  scripts/ocr/baselines/screenshots/obs-firefox-cs2/obs_capture_s1_05_death_red_overlay_killfeed4.jpg \
  --threads 2 --min-conf 0.15 --roi 930,40,436,195 \
  --json-out eval/vision/s1_05_ocr.json

target/release/gegenschlag-vision segment --kind killfeed \
  --ocr eval/vision/s1_05_ocr.json --width 1366 --height 768 \
  --roster fixtures/vision/validation/roster.json

target/release/gegenschlag-vision segment --kind scoreboard \
  --ocr <raw-ocr.json> --width 1366 --height 768 \
  --roster fixtures/vision/validation/roster.json

target/release/gegenschlag-vision identity \
  --roster fixtures/vision/tokens/roster.json --text 'a1pha_0ne' --side CT
target/release/gegenschlag-vision roi --width 1920 --height 1080
target/release/gegenschlag-vision icon-check \
  --manifest fixtures/vision/icons/synthetic/manifest.json
```

`segment` accepts probe output (`results:[{text,confidence,bbox:{x,y,w,h}}]`),
or raw token arrays/`{tokens:[...]}`, with `--ocr-offset X,Y` for pre-translated
crop JSON; it emits structured rows/teams + additive `observations`
(`VisionObservation` camelCase wire shape) + warnings/assumptions. `--kind
auto` runs both; `--no-roi-filter` disables the killfeed ROI token filter.

### Vision→economy observation bridge (headless, model-free)

The `bridge` command runs the same pure extraction and wraps the resulting
`VisionObservation` list into a validated `vision::ObservationBatch` (frame,
source/seq/timestamp/confidence metadata) and, when `--round` is given, an
`economy.observe`-compatible `visionBatches` request payload:

```bash
target/release/gegenschlag-vision bridge --kind killfeed \
  --ocr fixtures/vision/tokens/killfeed_tokens.json \
  --roster fixtures/vision/tokens/roster.json \
  --seq 7 --observed-at-ms 1766658000000 --source local-ocr \
  --frame-id 42 --captured-at-ms 1766657999990 \
  --round 5 --moment freeze_end --model-version synthetic-fixture --compact
```

Output shape: `{kind:"vision-observation-bridge", schemaVersion:1, batch:
ObservationBatch, metadata:{layoutProfile, frame size, observation counts,
confidence min/mean/max, warnings, assumptions, validation bounds, economy
batch/adaptation summary, optional modelVersion}, economyObserve?:{visionBatches:
[{round, moment?, batch}]}}`. The command validates the batch with
`ObservationBatch::validate` and adapts it through
`economy_estimation::adapt_vision_batch`; no engine, image, model or network
call is made. Committed deterministic payloads live under
`fixtures/vision/bridge/` and are covered by CLI/core tests plus an engine
integration test that sends them through `economy.observe` (accepted killfeed
kills/scoreboard rows). This is an offline headless handoff path only — the
engine's `vision.status` remains the disabled stub and no runtime UI ingestion
is claimed.

## 4. Killfeed segmentation + entity recognition

- **ROI/rows:** usable tokens are filtered by confidence/length after
  normalizing invisible characters/odd Unicode spaces, then grouped into
  top-to-bottom rows via adaptive center-distance clustering (tolerance
  `0.38 × median token height`, clamped 2–40 px). Overlap-only merging is
  intentionally disabled so tall score/HUD boxes cannot bridge adjacent rows.
- **Noise gates:** single-character OCR junk, currency/numeric HUD tokens
  (`$3550`, `78`, `000`), standalone punctuation, and marker/weapon tokens are
  filtered before name parsing.
- **Row parsing:** clears punctuation-tolerant weapon-text aliases (`AK-47`,
  `M4A1-S`, `USP-S`, `Desert Eagle`, `P2000`, `CZ75-Auto`, knife variants,
  etc.) and marker variants (`HS!`, `PEN.`, `Wall-bang`, `Blinded!`), then:
  1. if a roster resolver is supplied and roster mentions explain all name-like
     OCR content, split conservatively by known player mentions (first=killer,
     middle=assists, last=victim; a `+` with only two mentions means assist
     present and victim unread, leaving victim explicit `None`). Attached
     bracket/pipe tag noise adjacent to a covered mention (e.g.
     `Ex3rciceopNok]`) is tolerated, but independent unknown name tokens still
     block the mention split so they are surfaced rather than dropped;
  2. otherwise fall back to `+`/weapon-gap/unit heuristics preserving raw OCR
     text and warnings (`rawText` retained for audit);
  3. low-confidence rows (<0.35) are dropped with a warning.
- **Identity resolution:** raw/cleaned names resolve via `IdentityResolver`
  (SteamID-first profiles, aliases, OCR-confusable weighted edits,
  homoglyphs/optional clan-tag fallback, side-hint gating, review-only fuzzy
  tier rejected as ambiguous). Known unresolved/ambiguous identities stay
  `null`/candidate lists rather than guessing.
- **Visual hints seam:** `RowVisualHints` accepts killer/victim colour hints
  and weapon-icon guesses/confidence; killfeed weapon icons/headshot icons are
  not recognized from pixels in this OCR-only stage (weapon text markers are
  recognized; icon template matching is a separate seam, see §6).

## 5. Scoreboard segmentation + capture parsing

- **Detection:** keyword/evidence score (`Competitive`, `Money/Kills/Deaths/
  Assists/HS%/DMG` with OCR variants `OMG`/`KIIs`, `Loss Bonus`, `Alive`) plus
  money-row evidence; normal HUD killfeed fixtures are not detected as a
  scoreboard.
- **Header:** mode/map/timer (`Competitive`, `Dust II`, `13:04`), loss bonus
  label, observed column headers, and round-history half labels (`1st`/`lst`/
  `Ist`, `2nd`, ...). Per-half win numbers above/below the labels are parsed
  into `header.halfWins` (`top`/`bottom` arrays, `None` per unreadable cell).
- **Team blocks:** roster rows are split into top/bottom bands using team
  labels or the largest vertical row gap; team name, big score digit, and
  `Alive: x/5` are assigned per band. Side is inferred as `CT`/`T` by the
  explicit layout convention assumption. A complete half-wins sum recovers a
  missing big score (`score derived from round-history half wins` warning) and
  overrides a conflicting OCR digit with a conflict warning (multiple tokens
  are more reliable than one stylized digit); incomplete half-wins leave the
  score explicit `None`.
- **Column discovery:** header anchors are discovered from column-header
  tokens (aliases handled) and checked monotonic; fallback normalized columns
  apply if an anchor is missing/out-of-order.
- **Roster rows:** 10-row 5v5 parsing with fields money, kills, deaths,
  assists, HS%, DMG, plus an optional explicit `Equip`/`Equipment` column when
  that header/anchor is present (else `equipmentValue` stays `null`). Range
  checks and conservative OCR numeric normalization apply (`S2,500`/`$2,5OO`,
  `1O`, `6O%`, `8S8`, `l2`, bare equipment values); a bare money token without
  `$`/`S` is only accepted near the money anchor when at least two stat cells
  corroborate the row, preventing half-win/aux rows becoming bogus players.
  Missing/malformed/out-of-range fields stay explicit `None` with per-row
  warnings and are never fabricated; fields found/confidence are reported per
  row. Name tokens left of the money/name boundary become `nameText`; names
  resolve through the same roster identity seam (side hint omitted to survive
  halftime swaps).
- **Cross-validation seam:** `ScoreboardDeathDeltas` + `RoundEvidenceBuffer`
  reconciler compare killfeed counts against scoreboard kill/death deltas and
  cap kills per victim; `TabHoldDetector` + `CaptureBurstScheduler` +
  `CaptureBackoff` model TAB-hold debounce/once-per-gesture burst capture and
  failure backoff purely (no game hooks/injection).

## 6. Weapon killfeed icon prep (blocked extraction; pure seam ready)

Local investigation (2026-12-25/26, `scripts/vision/probe-weapon-icons.py`):

- Local partial Steam download
  `/home/k0valik/.steam/debian-installation/steamapps/downloading/730/game/`
  contains 42 map VPK files (including vanity/workshop) and **383 `csgo/pak01_0xx.vpk`
  chunk files**, but `csgo/pak01_dir.vpk` (the directory index required to
  locate CS2 HUD/killfeed icon resources) is **missing**. Only the small
  `core/pak01_dir.vpk` shader index exists. No `dotnet`/`Source2Viewer-CLI` is
  installed locally, and VRF code/binaries are not vendored.
- Therefore no real Valve weapon-icon templates were extracted and no
  icon-accuracy claims are made. Old `prior-art/GGSC_MVP/assets/weapon_icons`
  (SVG-derived) are reference-only and were **not** copied.
- Ready work: `vision/icon.rs` pure scorer/seam (grayscale/alpha, contrast-
  normalized masked ZNCC, multi-scale/aspect search, flat-patch rejection,
  confidence/margin gates, manifest validation + `IconTemplateProvider`),
  synthetic tests, and placeholder manifest validation
  (`fixtures/vision/icons/synthetic/`, clearly marked non-Valve).
- When a complete install/VRF CLI exists: extract from local VPK to pinned
  gitignored `eval/vision/icons/`, generate a manifest with SHA-256/weapon
  names, run `gegenschlag-vision icon-check`, then calibrate thresholds on
  fixture killfeed icon crops. Real extracted Valve assets stay local unless
  explicitly approved for commit.

## 7. Validation results

Method: PP-OCRv6 **small** (`PP-OCRv6_small_det/rec.mnn`, pinned fork +
MNN 3.6.1 prebuilt via `scripts/ocr/validate-ocr.sh`), 2 threads, probe
`--min-conf 0.15`, ROI from the default profile; `gegenschlag-vision` with the
synthetic-ID validation roster. Ground truth is human-transcribed visible
content from the committed fixtures (`expected_killfeed.json`,
`expected_scoreboard.json`). Metrics compare strict resolved canonical
identities (or exact numeric fields); raw OCR text variation is reported via
`killer_loose_text`/`victim_loose_text`/`assists_loose_text` and failure notes.

### 7.1 Base 1366×768 fixtures (8 killfeed frames, 2 scoreboard PNGs)

Killfeed (23 expected rows across 8 frames):

| Metric | Result |
|---|---|
| Row count exact frames | 8/8 (23/23 rows emitted) |
| Strict fully-correct rows (killer + victim + assists) | **21/23 (91.3%)** |
| Killer strict / loose raw text | 22/23 / 18/23 |
| Victim strict / loose raw text | 22/23 / 21/23 |
| Assists strict / loose raw text | 22/23 / 20/23 |

Failures:
- `s1_19` row 2 (smoke/faded left text): expected `certa1n + [MBAPPEEEK]
  Ex3rcice -> [добрячок] Shten1k`; OCR only captured `Ex3rcice` + victim,
  resolving killer as `Ex3rcice` and losing the assist.
- `s2_15` row 1 (red death overlay): OCR lost victim `certa1n`; extraction
  correctly keeps assist `[butOC] Magnojezzz` and reports victim `null` with
  `"assist marker present but victim name unread in OCR"` instead of
  misassigning the assist as victim.

Scoreboard (2 images × 10 roster rows):

| Check | Result |
|---|---|
| Mode / map / timer / loss bonus / halfWins / sides / team names | 2/2 each |
| Team scores / alive counts | 4/4 / 4/4 |
| Roster identity resolution (20 rows) | **20/20** |
| Row order / row count | 2/2 |
| Money / kills / deaths / assists / damage | 20/20 each |
| HS% | 19/20 |

Failure: `scoreboard_8-6` team `-R3ZLOO` row `n1neteenn` HS% OCR misread
`70` as `78` (visual transcription is 70). Big score digits are stylized and
were missed by OCR in both fixtures (5-3 bottom 5, 8-6 top 8); both were
recovered correctly from round-history half wins (`[5,0]` and `[7,1]`), proving
the cross-check/recovery path. Other columns/team headers parse cleanly.

### 7.2 Resolution variance (upscaled same fixtures — synthetic geometry check)

The same 8+2 fixtures were resized through the probe to 1920×1080 and
2560×1440 (source ROI mapped + scaled crop) and re-extracted. These are
upscaled video frames, **not** real 1080p/1440p OBS captures; OCR text variance
reflects the small model/upscaling and is documented rather than hidden.

| Variant | Killfeed strict rows | Killfeed row count exact | Scoreboard keys/columns failures |
|---|---|---|---|
| base 1366×768 | 21/23 | 8/8 | 1 (HS% 70→78) |
| upscaled 1920×1080 | 22/23 | 8/8 | 3 (halfWins top second digit missing; damage 563→568; HS% missing) |
| upscaled 2560×1440 | 22/23 | 8/8 | 2 (halfWins top second digit missing; HS% missing) |

All variants keep 8/8 exact row counts, 20/20 resolved roster identities, team
names/scores/sides/alive/money/kills/deaths/assists checks and geometry
alignment. The 1920×1080 killfeed strict score improved from 20/23 to 22/23
in the robustness follow-up: attached bracket/pipe OCR tag noise next to
covered roster mentions (e.g. `Ex3rciceopNok]`, `Kazior1+donk666`) now still
uses conservative roster-mention splitting instead of falling back to a
heuristic split that left the assist unresolved; the remaining killfeed
failure in every variant is the `s1_19` faded/occluded row whose killer
`certa1n` is absent from OCR (no fabrication). Upscaled scoreboard failures
are OCR content errors (merged/stylized half-win digit `7B`, misread
`563→568`, dropped HS% cell), not ROI/scale breakage; the scoreboard parser
keeps missing values explicit `null` with warnings. Full per-frame/per-variant
details are in `fixtures/vision/validation/summary.json`; base per-frame
extraction+comparison JSON is in
`fixtures/vision/validation/frames/base_1366x768/`.

### 7.3 Fixture robustness additions (pure-core + CLI tests, no OCR models)

- **OCR token normalization:** invisible/BOM/zero-width characters are dropped
  and odd Unicode spaces normalized without touching non-Latin player names.
- **Weapon/marker parsing:** punctuation/case-tolerant markers (`HS!`, `PEN.`,
  `Wall-bang`, `Blinded!`) and additional weapon aliases (`Desert Eagle`,
  `P2000`, `CZ75-Auto`, `Dual Berettas`, `R8 Revolver`, knife variants) are
  scored; unknown weapon/marker text is not forced into a name.
- **Resolution / layout fixtures:** `killfeed_1080p_tokens.json` and
  `scoreboard_1440p_equip_tokens.json` exercise scaled geometry (and optional
  Equip/OCR numeric variants) through the CLI; `killfeed_4x3_ui_tokens.json`
  plus `layout_1024x768_4x3.json` exercise a synthetic 4:3 / 75% UI-scale
  profile and verify the default 16:9 profile does not silently claim the
  same rows.
- **Scoreboard rows:** optional `Equipment` column parsing →
  `equipmentValue` (observations included), OCR numeric normalization (`S2,500`,
  `6O%`, `8S8`, `l2`), bare-money acceptance guarded by corroborating stat
  cells, malformed/out-of-range fields stay `None` with warnings; unknown names
  stay unresolved and are never invented.
- **Killfeed entities:** independent unknown names remain unresolved with raw
  text kept and null identity keys; attached tag noise is tolerated only for
  covered roster mentions; confidence gates/warnings unchanged.

### 7.4 PP-OCRv6 small vs medium (committed fixtures, local machine-specific)

Reproduce with `scripts/ocr/compare-ocr-tiers.py` (raw probe outputs stay in
gitignored `eval/`; compact metrics are committed in
`fixtures/vision/validation/tier-comparison.json`). The comparison covers the
extraction validation variants above, the 7 synthetic fixtures (golden/text
diffs), the 3 reference HUD screenshots (non-golden anchors), and threads
1/2/4 warm/cold latency/RSS/CPU benchmarks. Headline result: **medium costs
about 4.5× disk and ~4× RSS/latency on this old CPU without fixing the known
failures (`HS% 70→78/76`, faded `s1_19`, missing scoreboard cells); small
remains the default.** Full tables and per-case diffs are in
[`ocr-inference-validation.md`](ocr-inference-validation.md#pp-ocrv6-small-vs-medium-comparison-2026-12-26)
and `fixtures/vision/validation/tier-comparison.json`.

## 8. Failure modes and guardrails

- **Occlusion/overlays:** smoke/faded rows (`s1_19`) and red death overlays
  (`s2_15`) lose characters or whole names; confidence/side/roster gating
  avoids guessing but can shift roles (documented above). Row confidence
  gating drops low-confidence OCR; dark/red/black backgrounds are otherwise
  handled cleanly by the committed frames.
- **Merged OCR rows:** OCR can emit one token per whole row (including bracket
  tags glued/truncated). Roster mention splitting requires every independent
  name-like token to be explained by known profiles; unknown names fall back
  to heuristic split with explicit warnings/`rawText`. Attached bracket/pipe
  tag noise next to a covered mention is tolerated, but corrupted tags can
  still lower resolver confidence/looseness (e.g. medium model `aobpeok
  Shten1k` stays unresolved rather than guessed).
- **Weapon icons vs weapon text:** OCR tokens only contain names/numbers; CS2
  killfeed weapon icons/headshot/penetration icons are images, not text.
  `weaponText`/markers are only populated when OCR reads them; icon matching
  is prepared via `vision/icon.rs` but blocked on missing game assets and not
  scored in this validation.
- **Scoreboard digits:** stylized big team score digits are frequently missed
  or misread (5-3 bottom 5, 8-6 top 8); complete half-win numbers recover them,
  otherwise score is explicit `null`. HS% can be misread by OCR (`70`→`78`
  small, `76` medium) or dropped; row/team warnings are surfaced and missing
  fields stay `null`; no fields are fabricated. Numeric OCR confusables are
  normalized only in numeric-column context and range-checked.
- **HUD noise/ROI:** a too-wide killfeed ROI admits HUD/economy tokens; the
  profile ROI excludes them and parser noise gates drop currency/numeric/
  single-character junk. Very wide assist names still require a calibrated
  wider profile on other resolutions/aspect ratios.
- **Ground truth limits:** committed frames are third-party Firefox/YouTube
  video at 1366×768 from a partial local video session, not live local CS2 or
  Windows capture; expected annotations are human-transcribed visible content.
  No claim is made for real 1080p/1440p OBS capture until captured and pinned.

## 9. Recommended next steps

1. Complete standard CS2 install (`csgo/pak01_dir.vpk`) and a pinned local
   VRF/Source2Viewer CLI; extract weapon icon templates to gitignored
   `eval/vision/icons/`, generate manifest hashes and calibrate per-weapon icon
   thresholds against fixture killfeed crops. Weapon-icon extraction/accuracy
   remains blocked and unscored.
2. Capture real OBS display-capture 1920×1080 and 2560×1440 frames (and any
   non-16:9/UI-scale layout) and add pinned `RoiProfile` calibrations +
   validation fixtures; wire pixel colour sampling for side hints using
   `classify_team_color_rgb/pixels`. Real Windows/CS2 capture and 1080p/1440p
   calibration remain deferred.
3. Small-vs-medium comparison is complete (medium does not fix the known OCR
   failures on this corpus and costs ~4.5× disk/~4× latency/RSS); revisit only
   with new captures or if a targeted crop/ROI/threshold change makes medium
   worthwhile.
4. The headless `gegenschlag-vision bridge` → `ObservationBatch`/`economy.observe`
   payload path is validated against core adaptation/engine ingestion fixtures
   without OCR. Wire a future optional local runtime provider (with provenance,
   layout profile/model version/capabilities/warnings) and persist normalized
   observations/evidence through the reserved `vision.observation` path; keep
   GSI > manual > vision > inferred precedence and explicit unknowns; do not
   claim runtime UI ingestion yet.
5. Use the pure `TabHoldDetector`/`CaptureBurstScheduler`/`CaptureBackoff`
   contracts when integrating scoreboard capture later; keep no game hooks or
   injection.

# Reference CS2 HUD screenshots (OCR/vision quick checks)

User-provided static CS2 gameplay screenshots (saved in the global Pictures
folder, committed with permission 2026-12-25 alongside the OCR validation
baseline). They provide real-looking HUD/UI text (top team economy/equipment
bar, round timer/score, minimap location, killfeed, money/health/ammo/weapon
labels, bottom player card) for quick OCR/vision smoke checks and ROI framing
until real local Windows/CS2 capture screenshots are available.

They are intentionally **static reference fixtures, not golden OCR assertions**
until ROI/scale calibration and real game captures are validated. They are
1366×768 RGB JPEGs (the `1080p` filenames are original user filenames; the
frame dimensions are 1366×768). Player names/SteamIDs are whatever was visible
in the user-provided screenshot; keep them out of any derived public data
beyond these reference images.

| File | Dimensions | Bytes | SHA-256 | Visible HUD/context |
|---|---|---:|---|---|
| `csscreen1.jpg` | 1366×768 | 87,980 | `0a6d1f64b560aaf97f607704e3fe7a69b5812c19a8d42ea7bda5b4c86ea7680c` | Dust II tunnel/stairs, top economy bar, `$2150`, AK-47, 2 killfeed rows, 1:27 / 1-3 |
| `1080p-2kills-cs2-screen.jpg` | 1366×768 | 120,731 | `daff57d1f211b0ea20635322352505f388b12453048b781e6f4cd723d6536729` | Lower Tunnel, Butterfly Knife, `$150`, 1:42 / 7-5, 2 killfeed rows |
| `3kills-1080p-screen.jpg` | 1366×768 | 144,336 | `76c80fd93db6472410361bfb7954c41005cbd7500d03371d33177f5753c3e78f` | Bombsite B / M4A1-S, `$550`, 8-5, 3 killfeed rows |

## Using them

After building the probe with `scripts/ocr/validate-ocr.sh --quick`, run the
small model against one screenshot (raw JSON goes to gitignored `eval/ocr/results/`):

```bash
BIN=eval/ocr/probe/target/release/ocr-probe
M=prior-art/ocr-rs/models
$BIN "$M/PP-OCRv6_small_det.mnn" "$M/PP-OCRv6_small_rec.mnn" \
     "$M/ppocr_keys_v6_small.txt" \
     scripts/ocr/baselines/screenshots/csscreen1.jpg \
     --threads 2 --min-conf 0.5 --warmup 0 --runs 1 \
     --json-out eval/ocr/results/screenshot_csscreen1.json
```

Or run all three via the validation script's optional flag:

```bash
scripts/ocr/validate-ocr.sh --quick --with-screenshots
```

Hashes/dimensions are also recorded in `scripts/ocr/MODEL_PINS.json`
(`reference_screenshots`) and verified by the validation script.


## Captured gameplay killfeed fixtures

[`obs-firefox-cs2/`](obs-firefox-cs2/README.md) contains 8 user-approved
actually-captured frames (from the real sidecar OBS display-capture path while
a Firefox CS2 video was fullscreen) selected for killfeed rows (2–4 rows) with
`manifest.json` metadata/hashes/OCR hints. These complement the 3 static
reference screenshots above.


## Video-derived in-game scoreboard screenshots

[`cs2-video-scoreboards/`](cs2-video-scoreboards/README.md) contains 2
user-saved 1366×768 PNG screenshots from the same fullscreen Firefox CS2 video
session showing the full in-game scoreboard overlay (both team rosters with
Money/Kills/Deaths/Assists/HS%/DMG, round history, top HUD/economy bar and
killfeed rows), with manifest/hashes/OCR hints.

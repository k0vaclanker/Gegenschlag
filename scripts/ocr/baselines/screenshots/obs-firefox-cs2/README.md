# Captured CS2 gameplay killfeed fixtures (OBS display capture → Firefox video)

User-approved actual frames captured on 2026-12-25 through the real
`gegenschlag-engine` OBS display-capture subsystem (OBS Studio
**32.1.0-0ubuntu3**, bundled obs-websocket **5.7.2**, X11 `xshm_input_v2`,
display `eDP-1` 1366×768 @ `0,0`, `DISPLAY=:0`). The display showed a Firefox
fullscreen YouTube CS2 video (user playing for ~5 minutes); the capture path
was clean display capture only (no game capture/injection/HLAE).

Two capture runs were recorded (~1 fps timed) and sorted by OCR on the CS2
killfeed ROI (`x=1000,y=30,w=366,h=200`) using PP-OCRv6 small:

- run 1/session `20261225T173558957Z-4a419d`: 36 timed frames
  18:35:58–18:36:33 UTC; 9 frames had killfeed text.
- run 2/session `20261225T173731952Z-dd1bab`: 47 timed frames
  18:37:31–18:38:18 UTC; 9 frames had killfeed text.
- **8 representative killfeed frames committed** (different scenes: live
  firefight, smoke, red death overlay, dark round view, black scoreboard/replay):
  `obs_capture_s1_05`, `s1_19`, `s1_21`, `s1_24`, `s2_01`, `s2_09`,
  `s2_15`, `s2_17` — all contain 2–4 killfeed rows plus top HUD/economy bar
  and/or center kill card. Frames with no killfeed text were screened out.

The original OBS captures were lossless 1366×768 PNG (~4.2 MB each); fixtures
are re-encoded to JPEG quality 95 (~0.1–0.26 MB each) for repo size. The source
PNG SHA-256, committed JPEG SHA-256, capture timestamps/triggers/request
latencies, source kind/display, GSI correlation metadata, and the PP-OCRv6
small killfeed-ROI OCR hint texts are in [`manifest.json`](manifest.json).

Important caveats:
- This is **third-party YouTube/FACEIT video content** captured for local
  fixture/OCR/vision testing with user permission; it is not local CS2 gameplay,
  not VAC/Windows validation, and not ground-truth player data.
- GSI correlation metadata comes from the synthetic `live_player.json` GSI
  fixture posted before capture; deltas are ~2–25 s (`withinTolerance:false`)
  and demonstrate manifest/alignment plumbing only, not real GSI sync.
- `ocr_killfeed_roi_hint` texts are PP-OCRv6 small outputs (names/weapons have
  expected OCR errors) and are hints/sorting metadata, not golden assertions.
- These are kept alongside the OCR baseline reference screenshots; future
  OCR/vision killfeed tests can use the committed frames + ROI coordinates.

Suggested probe command (after `scripts/ocr/validate-ocr.sh --quick` builds it):

```bash
BIN=eval/ocr/probe/target/release/ocr-probe
M=prior-art/ocr-rs/models
# use a cropped 366x200 top-right killfeed ROI from any fixture JPEG
$BIN "$M/PP-OCRv6_small_det.mnn" "$M/PP-OCRv6_small_rec.mnn" \
     "$M/ppocr_keys_v6_small.txt" /path/to/killfeed_roi.png \
     --threads 2 --min-conf 0.45 --warmup 0 --runs 1
```

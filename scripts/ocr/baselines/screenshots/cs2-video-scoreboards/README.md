# CS2 in-game scoreboard screenshots (video-derived OCR/vision fixtures)

Two full in-game scoreboard screenshots saved by the user from the same
fullscreen Firefox CS2 YouTube video session as `../obs-firefox-cs2/`
(1366×768 RGB, lossless PNG, 2026-12-25; original Pictures filenames
`scoreboard.png` / `scoreboard2.png`, renamed here).

- `scoreboard_5-3_team_magnojezzz_dust2.png` — Competitive Dust II,
  `team_R3ZLOO` 3 – 5 `team_Magnojezzz`, 13:04, round 3–5 history; both team
  rosters with Money / Kills / Deaths / Assists / HS% / DMG, round-history &
  loss-bonus bars, top HUD/team economy bar, killfeed row, bottom HUD/weapon.
- `scoreboard_8-6_team_magnojezzz_dust2.png` — Competitive Dust II,
  `team_Magnojezzz` 8 – 6 `team_R3ZLOO`, 21:34, round 8–6; same full
  scoreboard/HUD fields with multiple killfeed rows.

Unlike `../obs-firefox-cs2/` timed OBS captures, these are user screenshots of
the paused video, so there is no OBS capture timestamp/GSI correlation metadata.
`manifest.json` records the original/renamed filenames, dimensions, PNG SHA-256,
descriptions and PP-OCRv6 small scoreboard-crop OCR hints (column headers,
scores/names/numbers; hints are not golden assertions).

Use for OCR/vision scoreboard parsing, table/column segmentation, roster/name
matching and HUD/scoreboard overlay tests. Third-party video content captured
with user permission for local fixture/testing use only; not local CS2/VAC
validation or ground-truth player data.
